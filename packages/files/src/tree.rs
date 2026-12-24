// Адаптировано из Zed: crates/project_panel/src/project_panel.rs
//! Lazily listed project tree with Zed's auto-folded directories: a folder
//! whose only child is a folder shows as one row `a/b/c`.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;

use proteus_extension::{Result, Value, ValueExt};

use crate::paths;

/// Entries Zed hides by default (`file_scan_exclusions`).
const EXCLUDED: &[&str] = &[
    ".git",
    ".svn",
    ".hg",
    ".jj",
    ".sl",
    ".repo",
    "CVS",
    ".DS_Store",
    "Thumbs.db",
    ".classpath",
    ".settings",
];
/// Longest folded chain and the deepest `Развернуть всё`.
const CHAIN: usize = 32;
/// Listings fetched only to fold collapsed folders, per render.
const LOOKAHEAD: usize = 64;
/// Folders that `Развернуть всё` lists at most.
const EXPAND_ALL: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Directory,
    File,
    Symlink,
    Other,
}

#[derive(Debug, PartialEq)]
#[cfg_attr(test, derive(Clone))]
struct Entry {
    name: EntryName,
    // Rows retain only their path, never the entire parent listing.
    path: Rc<str>,
    kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
enum EntryName {
    PathSuffix(usize),
    Override(Box<str>),
}

impl Entry {
    fn new(name: Cow<'_, str>, path: Rc<str>, kind: Kind) -> Self {
        let name = EntryName::new(name, &path);
        Self { name, path, kind }
    }

    fn name(&self) -> &str {
        self.name.text(&self.path)
    }
}

impl EntryName {
    fn new(name: Cow<'_, str>, path: &str) -> Self {
        // Reuse bytes only when the exact display name is already in the
        // immutable normalized path. An alias keeps its original label.
        match path.strip_suffix(name.as_ref()) {
            Some(prefix) if prefix.is_empty() || prefix.ends_with(['/', '\\']) => {
                EntryName::PathSuffix(prefix.len())
            }
            _ => EntryName::Override(name.into()),
        }
    }

    fn text<'a>(&'a self, path: &'a str) -> &'a str {
        match self {
            Self::PathSuffix(start) => &path[*start..],
            Self::Override(name) => name,
        }
    }
}

#[derive(Debug, Default)]
#[cfg_attr(test, derive(Clone))]
pub struct Listing {
    // Cached even for collapsed folders during lookahead. The list is
    // immutable after projection; retain only slots for visible entries.
    entries: Box<[Entry]>,
    pub workspace_path: Option<String>,
    pub truncated: bool,
}

fn workspace_path(root: &Value) -> Option<&str> {
    root.opt_str("workspace_path").filter(|path| !path.is_empty())
}

// One projection definition for both comparison and new retained entries.
fn visible_entries(entries: &[Value]) -> impl Iterator<Item = (&str, &str, Kind)> {
    entries.iter().filter_map(|entry| {
        let name = entry.str("name");
        if EXCLUDED.contains(&name) {
            return None;
        }
        let kind = match entry.str("kind") {
            "directory" => Kind::Directory,
            "file" => Kind::File,
            "symlink" => Kind::Symlink,
            _ => Kind::Other,
        };
        Some((name, entry.str("path").trim_start_matches("./"), kind))
    })
}

impl Listing {
    pub fn parse(root: &Value) -> Self {
        Self::parse_with_paths(root, &[])
    }

    fn parse_with_paths(root: &Value, previous: &[Entry]) -> Self {
        let entries = root.list("entries");
        let mut visible = Vec::with_capacity(entries.len());
        let mut next_previous = 0;
        for (name, path, kind) in visible_entries(entries) {
            #[cfg(test)]
            PROJECTED_ENTRIES.set(PROJECTED_ENTRIES.get() + 1);
            // Exact path equality is always required; label and kind are
            // built from the new reply, not the matched row.
            let matching = |index: usize| {
                previous
                    .get(index)
                    .filter(|entry| entry.path.as_ref() == path)
                    .map(|entry| (index, entry))
            };
            let index = visible.len();
            let old = matching(index).or_else(|| {
                if previous.is_empty() {
                    return None;
                }
                // Follow a stable run after a local insertion or deletion,
                // even when the overall length did not change. On a miss,
                // keep the cursor: the new row may be an insertion.
                let aligned = (next_previous != index)
                    .then(|| matching(next_previous))
                    .flatten()
                    .or_else(|| matching(next_previous + 1));
                aligned.or_else(|| {
                    // Larger shifts can still use the raw count difference
                    // as a hint; it can include excluded entries.
                    if previous.len() == entries.len() {
                        return None;
                    }
                    (previous.len() + index)
                        .checked_sub(entries.len())
                        .and_then(matching)
                })
            });
            let path = old.map_or_else(
                || Rc::from(path),
                |(index, entry)| {
                    next_previous = index + 1;
                    Rc::clone(&entry.path)
                },
            );
            visible.push(Entry::new(Cow::Borrowed(name), path, kind));
        }
        Self {
            entries: visible.into_boxed_slice(),
            workspace_path: workspace_path(root).map(str::to_owned),
            truncated: root.bool("truncated"),
        }
    }

    fn matches_reply(&self, root: &Value) -> bool {
        self.workspace_path.as_deref() == workspace_path(root)
            && self.truncated == root.bool("truncated")
            && self
                .entries
                .iter()
                .map(|entry| (entry.name(), entry.path.as_ref(), entry.kind))
                .eq(visible_entries(root.list("entries")))
    }

    fn folder_entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| entry.kind == Kind::Directory)
    }

    fn folders(&self) -> impl Iterator<Item = &str> {
        self.folder_entries().map(|entry| entry.path.as_ref())
    }

    /// The only child when it is a folder.
    fn single_folder(&self) -> Option<&Entry> {
        match self.entries.as_ref() {
            [entry] if entry.kind == Kind::Directory && !self.truncated => Some(entry),
            _ => None,
        }
    }
}

/// A visible row: `path` is the deepest folder of a folded chain.
#[derive(Debug, PartialEq)]
pub struct Line {
    path: Rc<str>,
    folded_from: Option<Rc<str>>,
    label: EntryName,
    pub depth: usize,
    pub kind: LineKind,
}

impl Line {
    // The root has its own display label, independent of the empty path.
    pub(super) fn labelled(path: String, label: String, depth: usize, kind: LineKind) -> Self {
        Self {
            path: path.into(),
            folded_from: None,
            label: EntryName::Override(label.into_boxed_str()),
            depth,
            kind,
        }
    }

    pub(super) fn path(&self) -> &str {
        &self.path
    }

    pub(super) fn id(&self) -> &str {
        self.folded_from.as_deref().unwrap_or(&self.path)
    }

    pub(super) fn label(&self) -> &str {
        self.label.text(&self.path)
    }
}

/// Unlike a raw listing, a visible folder knows whether it is open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineKind {
    Folder(bool),
    File,
    Symlink,
    Other,
}

impl LineKind {
    pub fn expanded(self) -> Option<bool> {
        match self {
            Self::Folder(open) => Some(open),
            _ => None,
        }
    }
}

pub trait Loader {
    /// Return the previous shared projection if only freshness changed.
    fn listing(&mut self, path: &str, previous: Option<&Rc<Listing>>) -> Result<Rc<Listing>>;
}

// Fixture readers describe already-decoded directories.
#[cfg(test)]
impl<F: FnMut(&str) -> Result<Listing>> Loader for F {
    fn listing(&mut self, path: &str, previous: Option<&Rc<Listing>>) -> Result<Rc<Listing>> {
        let listing = self(path)?;
        Ok(match previous {
            Some(previous)
                if previous.truncated == listing.truncated
                    && previous.workspace_path == listing.workspace_path
                    && previous.entries == listing.entries =>
            {
                Rc::clone(previous)
            }
            _ => Rc::new(listing),
        })
    }
}

impl Loader for &proteus_extension::Host {
    fn listing(&mut self, path: &str, previous: Option<&Rc<Listing>>) -> Result<Rc<Listing>> {
        let reply = self.deferred_shared_api("/workspace/list", &[("path", path)])?;
        Ok(project_reply(&reply, previous))
    }
}

fn project_reply(reply: &Value, previous: Option<&Rc<Listing>>) -> Rc<Listing> {
    if let Some(previous) = previous.filter(|listing| listing.matches_reply(reply)) {
        return Rc::clone(previous);
    }
    Rc::new(match previous {
        Some(previous) => Listing::parse_with_paths(reply, &previous.entries),
        None => Listing::parse(reply),
    })
}

// An ordered refresh with one deletion needs no temporary membership set.
fn single_removed_folder<'a>(previous: &'a Listing, current: &Listing) -> Option<&'a str> {
    let mut old = previous.folders();
    let mut omitted = None;
    for path in current.folders() {
        let candidate = old.next()?;
        if candidate == path {
            continue;
        }
        if omitted.is_some() || old.next() != Some(path) {
            return None;
        }
        omitted = Some(candidate);
    }
    let omitted = match (omitted, old.next()) {
        (Some(path), None) => path,
        (None, Some(path)) if old.next().is_none() => path,
        _ => return None,
    };
    // Duplicate rows are tolerated. A path still present in the reply is
    // not a vanished directory merely because one occurrence was removed.
    (!current.folders().any(|path| path == omitted)).then_some(omitted)
}

struct PendingLoader<'a> {
    inner: &'a mut dyn Loader,
    pending: HashSet<String>,
}

impl Loader for PendingLoader<'_> {
    fn listing(&mut self, path: &str, previous: Option<&Rc<Listing>>) -> Result<Rc<Listing>> {
        if self.pending.contains(path) {
            return Err(proteus_extension::HttpPending.into());
        }
        let result = self.inner.listing(path, previous);
        if result
            .as_ref()
            .is_err_and(|error| error.is::<proteus_extension::HttpPending>())
        {
            self.pending.insert(path.to_owned());
        }
        result
    }
}

// Each directory has one cache slot. Only a fresh reply can prove absence.
enum ListingState {
    Fresh(Rc<Listing>),
    Stale(Rc<Listing>), // Visible until the refresh settles.
    Failed,             // Retry on invalidation or explicit expansion.
    Parked,             // Collapsed file-only folder: no rows, no need to fold.
}

use ListingState::{Failed, Fresh, Parked, Stale};

impl ListingState {
    // Only a complete, current listing can disprove a remembered path.
    fn complete(&self) -> Option<&Listing> {
        match self {
            Fresh(listing) if !listing.truncated => Some(listing),
            _ => None,
        }
    }

    fn body(&self) -> Option<&Rc<Listing>> {
        match self {
            Fresh(listing) | Stale(listing) => Some(listing),
            Failed | Parked => None,
        }
    }
}

pub struct Project {
    listings: HashMap<String, ListingState>,
    // An open folder owns the remaining edge budget for its pending fold.
    // Some(0) is still a pending final read; None is an ordinary open folder.
    expanded: BTreeMap<String, Option<u8>>,
    // A delayed recursive expansion belongs to this tree and its target subtree.
    expanding_subtree: Option<String>,
    /// Share the exact folded row ID with its click target, even after invalidation.
    heads: HashMap<Rc<str>, Rc<str>>,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            listings: HashMap::new(),
            expanded: BTreeMap::from([(String::new(), None)]),
            expanding_subtree: None,
            heads: HashMap::new(),
        }
    }
}

impl Project {
    pub(super) fn release_idle_listings(&mut self, selected: Option<&str>) {
        let expanding = self.expanding_subtree.as_deref();
        if expanding == Some("") {
            return; // A root expansion covers the entire workspace.
        }
        // Preserve complete listings used to validate selection/remembered
        // descendants. For a collapsed, file-only folder, folding needs only
        // the negative answer; reopening the panel alone need not fetch it.
        let selected_parent = selected.map(paths::parent);
        let parents: HashSet<_> = self.expanded.keys().map(|p| paths::parent(p)).collect();
        let before = self.listings.len();
        self.listings.retain(|path, cached| {
            if !path.is_empty()
                // A paused expansion owns its overlapping paths, not every
                // independent file-only listing cached by the panel.
                && !expanding.is_some_and(|target| {
                    paths::within(path, target) || paths::within(target, path)
                })
                && !self.expanded.contains_key(path)
                && !parents.contains(path.as_str())
                && selected_parent != Some(path.as_str())
                && cached.body().is_some_and(|listing| {
                    !listing.entries.is_empty() && listing.folders().next().is_none()
                })
            {
                // A pending refresh invalidated this answer. Release the old
                // file rows, but let reopening fetch the current fold shape.
                if matches!(cached, Stale(_)) {
                    return false;
                }
                *cached = Parked;
            }
            true
        });
        if self.listings.len() != before {
            self.compact_listing_table(0);
        }
    }

    /// A partial refresh rechecks expanded folders. Cached rows remain usable
    /// until the request settles. Expire failed readings so they can retry.
    pub fn invalidate(&mut self, full: bool) {
        let before = self.listings.len();
        self.listings.retain(|path, state| match state {
            Failed => false,
            Parked => !full && !self.expanded.contains_key(path),
            Fresh(body) if full || path.is_empty() || self.expanded.contains_key(path) => {
                *state = Stale(Rc::clone(body));
                true
            }
            _ => true,
        });
        if before != self.listings.len() {
            self.compact_listing_table(0);
        }
    }

    /// A completed local write knows the previous listing may be wrong.
    pub(super) fn clear_listings(&mut self) {
        self.listings.clear();
        // Keep room to refill genuinely open folders, not old speculative reads.
        self.compact_listing_table(self.expanded.len());
    }

    fn settled(&self, path: &str) -> bool {
        matches!(self.listings.get(path), Some(Fresh(_) | Failed))
    }

    // The flag reports a pending read, even when an old listing remains visible.
    fn listing(&mut self, path: &str, load: &mut dyn Loader) -> (Option<Rc<Listing>>, bool) {
        match self.listings.get(path) {
            Some(Fresh(listing)) => (Some(Rc::clone(listing)), false),
            Some(Failed) => (None, false),
            _ => {
                let (body, pending) = self.read_listing(path, load);
                (body.ok(), pending)
            }
        }
    }

    fn read_listing(&mut self, path: &str, load: &mut dyn Loader) -> (Result<Rc<Listing>>, bool) {
        match load.listing(path, self.cached(path)) {
            Ok(listing) => {
                if !listing.truncated
                    && let Some(previous) = self.cached(path).cloned()
                    && !Rc::ptr_eq(&previous, &listing)
                {
                    self.remove_vanished(&previous, &listing);
                }
                let fresh = Fresh(Rc::clone(&listing));
                if let Some(state) = self.listings.get_mut(path) {
                    *state = fresh;
                } else {
                    self.listings.insert(path.to_owned(), fresh);
                }
                (Ok(listing), false)
            }
            Err(error) if error.is::<proteus_extension::HttpPending>() => {
                (self.cached(path).cloned().ok_or(error), true)
            }
            Err(error) => {
                self.forget_listings_below(path);
                if path.is_empty() {
                    // A failed root emits no rows and removes every cached
                    // listing. The old fold aliases have no surviving owner.
                    self.heads = HashMap::new();
                }
                self.listings.insert(path.to_owned(), Failed);
                (Err(error), false)
            }
        }
    }

    fn remove_vanished(&mut self, previous: &Listing, current: &Listing) {
        let same_or_grown = if current.entries.len() > previous.entries.len() {
            // Inserting siblings into the usual ordered response keeps the
            // old relative order. Prove all old paths survived in one pass
            // without constructing a temporary set for a wide directory.
            let mut folders = current.folders();
            previous
                .folders()
                .all(|old| folders.by_ref().any(|new| old == new))
        } else {
            previous.folders().eq(current.folders())
        };
        if same_or_grown {
            return;
        }
        if let Some(folder) = single_removed_folder(previous, current) {
            self.evict_vanished(
                |path| paths::within(path, folder),
                |target| paths::within(folder, target),
            );
            return;
        }
        // Multiple removals, replacement or arbitrary ordering may need the
        // original set difference; a failed ordered proof is not absence.
        #[cfg(test)]
        VANISHED_INDEX_BUILDS.set(VANISHED_INDEX_BUILDS.get() + 1);
        let mut vanished: HashSet<_> = previous.folders().collect();
        for path in current.folders() {
            if vanished.is_empty() {
                return;
            }
            vanished.remove(path);
        }
        let sole = match vanished.len() {
            0 => return,
            1 => vanished.iter().next().copied(),
            _ => None,
        };

        // A single refresh may remove many siblings. Walk the cached and open
        // paths once, testing only their own slash-delimited ancestors.
        let clear_root = vanished.contains("");
        let removed = |path: &str| {
            if let Some(folder) = sole {
                return paths::within(path, folder);
            }
            clear_root
                || vanished.contains(path)
                || path
                    .rmatch_indices('/')
                    .any(|(end, _)| vanished.contains(&path[..end]))
        };
        self.evict_vanished(removed, |target| {
            vanished.iter().any(|folder| paths::within(folder, target))
        });
    }

    fn evict_vanished(
        &mut self,
        removed: impl Fn(&str) -> bool,
        has_vanished_descendant: impl Fn(&str) -> bool,
    ) {
        self.retain_listing_paths(|path| !removed(path));
        if self.expanding_subtree.as_deref().is_some_and(|target| {
            removed(target) || has_vanished_descendant(target)
        }) {
            self.expanding_subtree = None;
        }
        self.clear_expanded_where(removed);
    }

    fn forget_listings_below(&mut self, path: &str) {
        self.retain_listing_paths(|cached| !paths::within(cached, path));
    }

    fn retain_listing_paths(&mut self, mut keep: impl FnMut(&str) -> bool) {
        let before = self.listings.len();
        self.listings.retain(|path, _| keep(path));
        if self.listings.len() != before {
            self.compact_listing_table(0);
        }
    }

    fn compact_listing_table(&mut self, warm: usize) {
        let remaining = self.listings.len().max(warm);
        // A refresh or subtree eviction can retire thousands of cached paths.
        // Keep a small warm table; do not reallocate for ordinary removals.
        if self.listings.capacity() >= 128 && remaining <= self.listings.capacity() / 4 {
            self.listings.shrink_to(remaining.saturating_mul(2).max(16));
        }
    }

    fn cached(&self, path: &str) -> Option<&Rc<Listing>> {
        self.listings.get(path)?.body()
    }

    /// Kind of a listed entry; the session folder is a directory.
    pub fn kind(&self, path: &str) -> Option<Kind> {
        if path.is_empty() {
            return Some(Kind::Directory);
        }
        self.cached(paths::parent(path))?
            .entries
            .iter()
            .find(|entry| entry.path.as_ref() == path)
            .map(|entry| entry.kind)
    }

    pub(super) fn folder_for_row(&self, id: &str) -> Option<&str> {
        self.heads
            .iter()
            .find_map(|(path, head)| (head.as_ref() == id).then_some(path.as_ref()))
    }

    /// Resolve the root label from the same listing that seeds traversal.
    /// Returns whether any displayed listing was truncated. A failed root emits no rows.
    pub fn visit_lines(
        &mut self,
        root_label: impl FnOnce(Option<&str>) -> String,
        load: &mut dyn Loader,
        mut emit: impl FnMut(Line),
    ) -> Result<bool> {
        let root = match self.listings.get("") {
            Some(Fresh(root)) => Rc::clone(root),
            _ => self.read_listing("", load).0?,
        };
        let label = root_label(root.workspace_path.as_deref());
        let open = self.expanded.contains_key("");
        emit(Line::labelled(
            String::new(),
            label,
            0,
            LineKind::Folder(open),
        ));
        self.heads.clear();
        let truncated = if open {
            // Open branches take the available read slots before speculative
            // folding. Pending reads are attempted only once in this pass.
            let mut load = PendingLoader {
                inner: load,
                pending: HashSet::new(),
            };
            if self
                .expanded
                .iter()
                .any(|(path, remaining)| remaining.is_some() || !self.settled(path))
            {
                self.read_open_children("", &root, &mut load);
            }
            let mut budget = if load.pending.is_empty() {
                LOOKAHEAD
            } else {
                0
            };
            self.visit(&root, 1, &mut load, &mut budget, &mut emit)
        } else {
            false
        };
        // This index holds mappings only for folded rows in the current
        // projection. A wide tree may leave its buckets behind when a branch
        // closes or the workspace switches, even though the rows are gone.
        // Keep ordinary adjacent redraws and reopening small branches warm.
        let visible = self.heads.len();
        if self.heads.capacity() >= 128 && visible <= self.heads.capacity() / 4 {
            self.heads.shrink_to(visible.saturating_mul(2).max(16));
        }
        self.prune();
        Ok(truncated)
    }

    fn read_open_children(&mut self, parent: &str, listing: &Listing, load: &mut dyn Loader) {
        // An expanded directory with no expanded descendants still renders
        // all its rows. It has nothing for this priority-read pass, though.
        // Use the ordered expansion keys only when the listing is wide.
        const WIDE: usize = 128;
        if listing.entries.len() >= WIDE && !parent.is_empty() {
            use std::ops::Bound::{Included, Unbounded};

            let prefix = format!("{parent}/");
            if !self.expanded
                .range::<str, _>((Included(prefix.as_str()), Unbounded))
                .next()
                .is_some_and(|(open, _)| open.starts_with(&prefix))
            {
                return;
            }
        }
        for path in listing.folders() {
            #[cfg(test)]
            PRELOAD_FOLDERS_VISITED.set(PRELOAD_FOLDERS_VISITED.get() + 1);
            if !self.expanded.contains_key(path) {
                continue;
            }
            let (child, pending) = self.listing(path, load);
            if !pending
                && let Some(remaining) = self.expanded.get_mut(path).and_then(Option::take)
                && remaining > 0
                && let Some(target) = child.as_ref().and_then(|child| child.single_folder())
            {
                self.defer_fold(&target.path, remaining - 1);
            }
            if let Some(child) = child {
                self.read_open_children(path, &child, load);
            }
        }
    }

    #[cfg(test)]
    pub fn lines(&mut self, root_label: &str, load: &mut dyn Loader) -> Result<Vec<Line>> {
        let mut lines = Vec::new();
        self.visit_lines(|_| root_label.to_owned(), load, |line| lines.push(line))?;
        Ok(lines)
    }

    fn visit(
        &mut self,
        listing: &Listing,
        depth: usize,
        load: &mut dyn Loader,
        budget: &mut usize,
        emit: &mut impl FnMut(Line),
    ) -> bool {
        let mut truncated = listing.truncated;
        for entry in &listing.entries {
            let leaf = match entry.kind {
                Kind::Directory => None,
                Kind::File => Some(LineKind::File),
                Kind::Symlink => Some(LineKind::Symlink),
                Kind::Other => Some(LineKind::Other),
            };
            if let Some(kind) = leaf {
                emit(Line {
                    path: entry.path.clone(),
                    folded_from: None,
                    // Copy the suffix offset, not a second copy of the file name.
                    // Neither this row nor a sibling panel keeps the listing alive.
                    label: entry.name.clone(),
                    depth,
                    kind,
                });
                continue;
            }
            let (path, label) = self.fold(entry, load, budget);
            let open = self.expanded.contains_key(path.as_ref());
            // Retain the child before moving the same path into its row.
            let child = if open {
                self.listing(&path, load).0
            } else {
                None
            };
            let folded_from = (path != entry.path).then(|| {
                let head = Rc::clone(&entry.path);
                self.heads.insert(path.clone(), Rc::clone(&head));
                head
            });
            emit(Line {
                folded_from,
                path,
                label,
                depth,
                kind: LineKind::Folder(open),
            });
            // Keep the immutable child listing alive across insertions during recursion.
            if let Some(child) = child {
                // Always visit siblings, even after finding an incomplete listing.
                truncated |= self.visit(&child, depth + 1, load, budget, emit);
            }
        }
        truncated
    }

    /// The deepest folder of the chain starting at `entry` and its `a/b/c` label.
    fn fold(
        &mut self,
        entry: &Entry,
        load: &mut dyn Loader,
        budget: &mut usize,
    ) -> (Rc<str>, EntryName) {
        let mut path = entry.path.clone();
        // Conventional child paths already contain the full folded label.
        // Materialize it only when an alias or a non-prefix path breaks that.
        let mut suffix = match entry.name {
            EntryName::PathSuffix(start) => Some(start),
            EntryName::Override(_) => None,
        };
        let mut label = Cow::Borrowed(entry.name());
        for _ in 0..CHAIN {
            let listing = match self.listings.get(path.as_ref()) {
                Some(Fresh(listing)) => Some(Rc::clone(listing)),
                Some(Failed) => break,
                Some(Parked) if !self.expanded.contains_key(path.as_ref()) => break,
                cached if *budget == 0 && !self.expanded.contains_key(path.as_ref()) => {
                    cached.and_then(ListingState::body).cloned()
                }
                _ => {
                    *budget = budget.saturating_sub(1);
                    self.read_listing(&path, load).0.ok()
                }
            };
            let Some(child) = listing.as_deref().and_then(Listing::single_folder) else {
                break;
            };
            if self.expanded.contains_key(path.as_ref())
                && !self.expanded.contains_key(child.path.as_ref())
            {
                break;
            }
            let name = child.name();
            if suffix.is_none()
                || child
                    .path
                    .strip_prefix(path.as_ref())
                    .and_then(|tail| tail.strip_prefix('/'))
                    != Some(name)
            {
                if let Some(start) = suffix.take() {
                    let prefix = &path[start..];
                    let mut joined = String::with_capacity(prefix.len() + 1 + name.len());
                    joined.push_str(prefix);
                    label = Cow::Owned(joined);
                }
                let label = label.to_mut();
                label.push('/');
                label.push_str(name);
            }
            path.clone_from(&child.path);
        }
        let label = suffix.map_or_else(|| EntryName::new(label, &path), EntryName::PathSuffix);
        (path, label)
    }

    // Count all folded edges, including ancestors that were already open.
    fn open_folded_ancestors(&mut self, path: &str) -> usize {
        let mut depth = 0;
        if let Some(head) = self.heads.get(path) {
            for ancestor in
                paths::parents(path).take_while(|ancestor| paths::within(ancestor, head))
            {
                // A deferred unfold walks this prefix again. Borrow keys
                // already open and do not replace their pending fold budget.
                if !self.expanded.contains_key(ancestor) {
                    #[cfg(test)]
                    FOLDED_OPEN_KEYS_BUILT.set(FOLDED_OPEN_KEYS_BUILT.get() + 1);
                    self.expanded.insert(ancestor.to_owned(), None);
                }
                depth += 1;
            }
        }
        depth
    }

    fn defer_fold(&mut self, path: &str, remaining: u8) {
        // An explicit expansion of a descendant can wait alongside its
        // ancestor. The ancestor's shorter continuation must not cancel
        // the extra edges already requested for the descendant.
        if let Some(pending) = self.expanded.get_mut(path) {
            *pending = Some(pending.map_or(remaining, |old| old.max(remaining)));
        } else {
            self.expanded.insert(path.to_owned(), Some(remaining));
        }
    }

    /// Expands the already displayed chain, finishing an incomplete tail as
    /// its listings arrive. The row will continue to use the head's identity.
    pub fn expand(&mut self, path: &str, load: &mut dyn Loader) {
        // The session folder row never folds, like Zed's worktree root.
        if path.is_empty() {
            self.mark_open(String::new());
            return;
        }
        let depth = self.open_folded_ancestors(path);
        let mut child_path: Option<Rc<str>> = None;
        // Only newly opened folders need owned expansion keys. Borrow the
        // clicked path and reuse each cached child's path while walking.
        // fold can follow CHAIN edges, so the row can contain CHAIN + 1 folders.
        for depth in depth..=CHAIN {
            let path = child_path.as_deref().unwrap_or(path);
            if !self.expanded.contains_key(path) {
                self.mark_open(path.to_owned());
            }
            // A folder that failed to list before gets another try.
            self.forget_failed_read(path);
            if depth == CHAIN {
                break; // Mark the last folder open without listing one extra level.
            }
            let (listing, pending) = self.listing(path, load);
            if pending {
                let remaining = u8::try_from(CHAIN - depth).expect("fold limit fits in u8");
                self.defer_fold(path, remaining);
                break;
            }
            match listing.as_deref().and_then(Listing::single_folder) {
                Some(child) => child_path = Some(Rc::clone(&child.path)),
                None => break,
            }
        }
    }

    /// Collapses a row with the folders folded into it.
    pub fn collapse(&mut self, path: &str) {
        self.stop_overlapping_expansion(path);
        let head = self.heads.get(path).map_or(path, AsRef::as_ref);
        Self::cancel_folds(&mut self.expanded, head);
        let mut open = path;
        while paths::within(open, head) {
            self.expanded.remove(open);
            if open == head {
                break;
            }
            open = paths::parent(open);
        }
    }

    pub(super) fn park_large_closed_listing(&mut self, path: &str) {
        // Keep small speculative listings warm. A complete wide leaf has
        // no fold or descendant metadata to preserve while it is closed.
        const LARGE_FILE_LISTING: usize = 256;
        if path.is_empty() || self.expanded.contains_key(path) {
            return;
        }
        if let Some(state) = self.listings.get_mut(path)
            && state.complete().is_some_and(|listing| {
                listing.entries.len() >= LARGE_FILE_LISTING && listing.folders().next().is_none()
            })
        {
            *state = Parked;
        }
    }

    // Only descendants of the head need cancellation. Keep their expanded
    // state and do not scan unrelated folders when closing one small branch.
    fn cancel_folds(expanded: &mut BTreeMap<String, Option<u8>>, head: &str) {
        use std::ops::Bound::{Included, Unbounded};
        if head.is_empty() {
            expanded
                .values_mut()
                .for_each(|remaining| *remaining = None);
            return;
        }
        if let Some(remaining) = expanded.get_mut(head) {
            *remaining = None;
        }
        let prefix = format!("{head}/");
        for (key, remaining) in expanded.range_mut::<str, _>((Included(prefix.as_str()), Unbounded))
        {
            if !key.starts_with(&prefix) {
                break;
            }
            *remaining = None;
        }
    }

    pub fn is_expanded(&self, path: &str) -> bool {
        self.expanded.contains_key(path)
    }

    fn mark_open(&mut self, path: String) {
        // Reopening or revealing must not overwrite a continuation in flight.
        self.expanded.entry(path).or_default();
    }

    #[cfg(test)]
    fn open_paths(&self) -> HashSet<String> {
        self.expanded.keys().cloned().collect()
    }

    /// Opens every folder above `path`.
    pub fn reveal(&mut self, path: &str) {
        for folder in paths::parents(path) {
            if !self.expanded.contains_key(folder) {
                self.mark_open(folder.to_owned());
            }
        }
    }

    fn forget_failed_read(&mut self, path: &str) {
        if matches!(self.listings.get(path), Some(Failed)) {
            self.listings.remove(path);
        }
    }

    /// Zed's `Развернуть всё`: every folder below `path`, within limits.
    pub fn expand_all(&mut self, path: &str, load: &mut dyn Loader) {
        // A new click may recheck its target, like ordinary expansion.
        // Continuations must not retry failed children on every redraw.
        self.forget_failed_read(path);
        self.expanding_subtree = Some(path.to_owned());
        self.continue_expansion(load);
    }

    pub fn continue_expansion(&mut self, load: &mut dyn Loader) {
        let Some(path) = self.expanding_subtree.take() else {
            return;
        };
        let mut pending = false;
        // Folded ancestors don't spend the descendant traversal budget.
        self.open_folded_ancestors(&path);
        let mut queue = VecDeque::from([(Rc::<str>::from(path.as_str()), 0)]);
        let mut listed = 0;
        while let Some((folder, depth)) = queue.pop_front() {
            listed += 1;
            let (listing, waiting) = self.listing(&folder, load);
            pending |= waiting;
            if let Some(listing) = listing
                && depth < CHAIN
            {
                // Already queued folders have priority over these children.
                let remaining = EXPAND_ALL - listed - queue.len();
                queue.extend(
                    listing
                        .folder_entries()
                        .take(remaining)
                        .map(|entry| (Rc::clone(&entry.path), depth + 1)),
                );
            }
            // A deferred continuation walks the same already open prefix.
            // Only a newly expanded folder needs an owned key.
            if !self.expanded.contains_key(folder.as_ref()) {
                self.mark_open(folder.to_string());
            }
        }
        if pending {
            self.expanding_subtree = Some(path);
        }
    }

    fn stop_overlapping_expansion(&mut self, path: &str) {
        if self
            .expanding_subtree
            .as_deref()
            .is_some_and(|target| paths::within(target, path) || paths::within(path, target))
        {
            self.expanding_subtree = None;
        }
    }

    /// Forget this subtree's expanded state without closing the session root.
    pub fn clear_expanded_subtree(&mut self, path: &str) {
        self.stop_overlapping_expansion(path);
        if path.is_empty() {
            self.clear_expanded_where(|_| true);
            return;
        }
        let head = self.expanded.remove(path);
        #[cfg(test)]
        COLLAPSE_VISITS.set(usize::from(head.is_some()));
        let _ = head;
        self.expanded
            .extract_if(Self::descendant_range(path), |_, _| {
                #[cfg(test)]
                COLLAPSE_VISITS.set(COLLAPSE_VISITS.get() + 1);
                true
            })
            .for_each(drop);
    }

    fn descendant_range(path: &str) -> std::ops::Range<String> {
        // The slash and '0' are consecutive ASCII bytes. The exact
        // head is handled separately; lookalikes never enter the range.
        format!("{path}/")..format!("{path}0")
    }

    fn clear_expanded_where(&mut self, removed: impl Fn(&str) -> bool) {
        self.expanded.retain(|open, remaining| {
            if !removed(open) {
                return true;
            }
            // Collapse-all retains the root, not its pending continuation.
            *remaining = None;
            open.is_empty()
        });
    }

    /// Keeps the open state of folders renamed from `from` to `to`.
    pub fn moved(&mut self, from: &str, to: &str) {
        self.stop_overlapping_expansion(from);
        if from.is_empty() {
            self.expanded.values_mut().for_each(|remaining| *remaining = None);
            return;
        }
        let head = self.expanded.remove_entry(from);
        #[cfg(test)]
        MOVE_VISITS.set(usize::from(head.is_some()));
        // Finish extraction before inserting targets, including when a
        // target overlaps an existing remembered (destination) path.
        let moved: Vec<_> = head.into_iter().chain(self.expanded.extract_if(
            Self::descendant_range(from),
            |_, _| {
                #[cfg(test)]
                MOVE_VISITS.set(MOVE_VISITS.get() + 1);
                true
            },
        )).map(|(open, _)| format!("{to}{}", &open[from.len()..])).collect();
        for destination in moved {
            self.mark_open(destination);
        }
    }

    /// Drops open folders that vanished from a complete listing of their parent.
    fn prune(&mut self) {
        let examined = |_: &str| {
            #[cfg(test)]
            PRUNE_FOLDERS_EXAMINED.set(PRUNE_FOLDERS_EXAMINED.get() + 1);
        };
        let complete = |path: &str| {
            let (parent, state) = self.listings.get_key_value(path)?;
            Some((parent.as_str(), state.complete()?))
        };
        // On wide, expanded sibling sets, scanning the same complete listing
        // for every open folder becomes quadratic. Only index those parents,
        // and keep borrowed paths for open directories, never the full listing.
        const MANY: usize = 16;
        const SPARSE_WIDE_COUNT: usize = 4;
        const SPARSE_WIDE_ENTRIES: usize = 512;
        let minimum = |listing: &Listing| {
            if listing.entries.len() >= SPARSE_WIDE_ENTRIES {
                SPARSE_WIDE_COUNT
            } else {
                MANY
            }
        };
        let mut shared = HashMap::new();
        // A handful of remembered siblings can still cause thousands of
        // redundant comparisons in a wide directory. Group only when the
        // current listing is wide enough for its open sibling count.
        let open_count = self.expanded.len() - usize::from(self.expanded.contains_key(""));
        if open_count >= SPARSE_WIDE_COUNT {
            for open in self.expanded.keys().filter(|open| !open.is_empty()) {
                if let Some((parent, listing)) = complete(paths::parent(open))
                    && listing.entries.len() >= MANY
                    && open_count >= minimum(listing)
                {
                    shared.entry(parent).or_insert((listing, 0usize)).1 += 1;
                }
            }
            shared.retain(|_, (listing, count)| *count >= minimum(listing));
        }
        let mut listed = HashSet::new();
        for (&parent, &(listing, count)) in &shared {
            let mut remaining = count;
            for path in listing.folders().inspect(|path| examined(path)) {
                if self.expanded.contains_key(path)
                    && paths::parent(path) == parent
                    && listed.insert(path)
                {
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                }
            }
        }
        self.expanded.retain(|open, _| {
            let parent = paths::parent(open);
            open.is_empty()
                || if shared.contains_key(parent) {
                    listed.contains(open.as_str())
                } else {
                    complete(parent).is_none_or(|(_, listing)| {
                        listing
                            .folders()
                            .inspect(|path| examined(path))
                            .any(|path| path == open)
                    })
                }
        });
    }

    /// Whether `path` is still listed (or its parent is unknown).
    #[cfg(test)]
    pub fn exists(&self, path: &str) -> bool {
        path.is_empty()
            || self
                .listings
                .get(paths::parent(path))
                .and_then(ListingState::complete)
                .is_none_or(|listing| {
                    listing
                        .entries
                        .iter()
                        .any(|entry| entry.path.as_ref() == path)
                })
    }
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;


#[cfg(test)]
thread_local! {
    static PROJECTED_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn wire_directory_refresh_projects_only_changed_visible_listings() {
    use proteus_extension::json;
    let entries: Vec<_> = (0..1000)
        .map(|index| {
            let name = format!("generated-{index:04}-source.rs");
            json!({"name":name,"path":format!("./{name}"),"kind":"file"})
        })
        .collect();
    let reply = json!({"entries":entries, "workspace_path":"/fixture", "truncated":false});
    let prior = project_reply(&reply, None);
    let mut same = reply.clone();
    same["entries"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"name":".git","path":".git","kind":"directory"}));
    same["entries"][1]["path"] = json!("generated-0000-source.rs");
    PROJECTED_ENTRIES.set(0);
    let accepted = project_reply(&same, Some(&prior));
    eprintln!("equal wire reply: {} entry projections", PROJECTED_ENTRIES.get());
    assert_eq!(PROJECTED_ENTRIES.get(), 0);
    assert!(Rc::ptr_eq(&accepted, &prior));

    let mut changed = same;
    changed["entries"][1]["name"] = json!("new display name");
    let accepted = project_reply(&changed, Some(&prior));
    assert!(!Rc::ptr_eq(&accepted, &prior));
    assert_eq!(accepted.entries[0].name(), "new display name");
    assert_eq!(accepted.entries, Listing::parse(&changed).entries);
    changed["truncated"] = json!(true);
    assert!(project_reply(&changed, Some(&accepted)).truncated);
    changed["workspace_path"] = json!("/different");
    assert_eq!(
        project_reply(&changed, Some(&accepted)).workspace_path.as_deref(),
        Some("/different")
    );
}

#[cfg(test)]
#[test]
fn collapse_small_branch_does_not_walk_other_open_directories() {
    let mut project = Project::default();
    for n in 0..4096 {
        project.mark_open(format!("unrelated/{n:04}"));
    }
    for path in ["src", "src-", "src0", "src/nested", "src/nested/leaf", "src/вид"] {
        project.mark_open(path.into());
    }
    project.expanding_subtree = Some("src/nested".into());
    project.clear_expanded_subtree("src");
    assert!(project.expanding_subtree.is_none());
    for path in ["src", "src/nested", "src/nested/leaf", "src/вид"] {
        assert!(!project.is_expanded(path));
    }
    for path in ["", "src-", "src0", "unrelated/4095"] {
        assert!(project.is_expanded(path));
    }
    assert_eq!(project.expanded.len(), 4099);
    eprintln!("collapse-all scanned {} expansion keys", COLLAPSE_VISITS.get());
    assert_eq!(COLLAPSE_VISITS.get(), 4);
    project.clear_expanded_subtree("");
    assert_eq!(project.expanded, BTreeMap::from([(String::new(), None)]));
}

#[cfg(test)]
thread_local! {
    static COLLAPSE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn replacement_tree_retires_unused_folded_row_slots() {
    let mut project = Project::default();
    let listing = |names: Vec<String>| {
        Rc::new(Listing {
            entries: names
                .into_iter()
                .map(|name| {
                    let path = Rc::<str>::from(name.as_str());
                    let label = paths::name(&path).to_owned();
                    Entry::new(Cow::Owned(label), path, Kind::Directory)
                })
                .collect(),
            ..Listing::default()
        })
    };
    let mut roots = Vec::new();
    for i in 0..2048 {
        let folder = format!("run-{i}");
        let nested = format!("{folder}/folded");
        project
            .listings
            .insert(folder.clone(), Fresh(listing(vec![nested.clone()])));
        project.listings.insert(nested, Fresh(listing(vec![])));
        roots.push(folder);
    }
    project.listings.insert(String::new(), Fresh(listing(roots)));
    let mut no_request = |_: &str| panic!("fixture has preloaded folders");
    let rows = project.lines("fixture", &mut no_request).unwrap();
    assert_eq!(rows.len(), 2049);
    assert_eq!(project.heads.len(), 2048);
    let peak = project.heads.capacity();
    project
        .listings
        .insert(String::new(), Fresh(listing(vec!["run-2047".into()])));
    let rows = project.lines("fixture", &mut no_request).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(project.folder_for_row("run-2047"), Some("run-2047/folded"));
    assert_eq!(project.folder_for_row("run-2046"), None);
    let settled = project.heads.capacity();
    eprintln!("folded row index retained slots: {peak} -> {settled}");
    assert!(peak >= 2048 && settled <= 28);
}

#[cfg(test)]
thread_local! {
    static VANISHED_INDEX_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn directory_insertion_refresh_avoids_building_a_vanished_index() {
    let make = |insert: bool, retain_first: bool| {
        let mut paths = Vec::new();
        if insert {
            paths.push("new-folder".to_owned());
        }
        let start = if retain_first { 0 } else { 1 };
        paths.extend((start..2048).map(|n| format!("project-{n:04}")));
        let reply = proteus_extension::json!({"entries":paths.iter().map(
            |name| proteus_extension::json!({"name": name, "path": name, "kind": "directory"})
        ).collect::<Vec<_>>()});
        Listing::parse(&reply)
    };
    let mut project = Project::default();
    project
        .listings
        .insert(String::new(), Stale(Rc::new(make(false, true))));
    project.mark_open("project-0000".into());
    project.mark_open("project-2047".into());
    VANISHED_INDEX_BUILDS.set(0);
    let (reply, pending) = project.read_listing("", &mut |_: &str| Ok(make(true, true)));
    assert!(!pending);
    assert_eq!(reply.unwrap().entries.len(), 2049);
    assert!(project.is_expanded("project-0000") && project.is_expanded("project-2047"));
    let builds = VANISHED_INDEX_BUILDS.get();
    eprintln!("2048-directory insertion refresh temporary vanished indexes: {builds}");
    assert_eq!(builds, 0);

    project.invalidate(true);
    let (result, pending) = project.read_listing("", &mut |_: &str| Ok(make(true, false)));
    assert!(!pending && result.is_ok());
    assert!(!project.is_expanded("project-0000") && project.is_expanded("project-2047"));
    assert_eq!(VANISHED_INDEX_BUILDS.get(), 0);
}

#[cfg(test)]
#[test]
fn removing_a_wide_subtree_reclaims_listing_table_capacity() {
    let mut project = Project::default();
    let root = |keep_deleted: bool| Listing::parse(&proteus_extension::json!({"entries":
        if keep_deleted {
            vec![
                proteus_extension::json!({"name":"gone","path":"gone","kind":"directory"}),
                proteus_extension::json!({"name":"keep","path":"keep","kind":"directory"}),
            ]
        } else {
            vec![proteus_extension::json!({"name":"keep","path":"keep","kind":"directory"})]
        }
    }));
    project.listings.insert(String::new(), Stale(Rc::new(root(true))));
    for n in 0..4096 {
        project.listings.insert(format!("gone/{n}"), Parked);
    }
    let keep = Rc::new(Listing::default());
    project.listings.insert("keep".into(), Fresh(Rc::clone(&keep)));
    let peak = project.listings.capacity();
    let (response, waiting) = project.read_listing("", &mut |_: &str| Ok(root(false)));
    assert!(response.is_ok() && !waiting);
    assert_eq!(project.listings.len(), 2);
    assert!(Rc::ptr_eq(project.cached("keep").unwrap(), &keep));
    let idle = project.listings.capacity();
    eprintln!("listing slots after subtree removal: {peak} -> {idle}");
    assert!(peak >= 4096 && idle <= 28);
}

#[cfg(test)]
#[test]
fn refresh_and_local_write_release_obsolete_listing_buckets() {
    let mut project = Project::default();
    let keep = Rc::new(Listing::default());
    project.mark_open("keep".into());
    project.listings.insert(String::new(), Fresh(Rc::clone(&keep)));
    for n in 0..4096 {
        let state = if n % 2 == 0 { Failed } else { Parked };
        project.listings.insert(format!("old/{n}"), state);
    }
    let peak = project.listings.capacity();
    project.invalidate(true);
    let after_refresh = project.listings.capacity();
    assert!(peak >= 4096);
    assert_eq!(project.listings.len(), 1);
    assert!(Rc::ptr_eq(project.cached("").unwrap(), &keep));
    assert!(project.is_expanded("keep"));
    assert!(after_refresh <= 28, "refresh retained {after_refresh} slots");
    for n in 0..4096 {
        project.listings.insert(format!("current/{n}"), Fresh(Rc::clone(&keep)));
    }
    project.clear_listings();
    assert!(project.listings.is_empty());
    assert!(project.is_expanded("keep"));
    assert_eq!(Rc::strong_count(&keep), 1);
    let after_write = project.listings.capacity();
    eprintln!("listing table peak {peak}, refresh {after_refresh}, local write {after_write}");
    assert!(after_write <= 28, "local write retained {after_write} slots");
}

#[cfg(test)]
thread_local! {
    static MOVE_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn rename_only_walks_the_addressed_expanded_branch() {
    let mut project = Project::default();
    for i in 0..4096 {
        project.mark_open(format!("unrelated/{i:04}"));
    }
    for path in ["src", "src/child", "src/другой", "src-old", "other/fold"] {
        project.expanded.insert(path.to_owned(), Some(3));
    }
    project.expanding_subtree = Some("src/child".into());
    MOVE_VISITS.set(0);
    project.moved("src", "new");
    assert!(project.expanding_subtree.is_none());
    for (source, target) in [("src", "new"), ("src/child", "new/child"), ("src/другой", "new/другой")] {
        assert!(!project.is_expanded(source));
        assert_eq!(project.expanded.get(target), Some(&None));
    }
    assert_eq!(project.expanded.get("src-old"), Some(&Some(3)));
    assert_eq!(project.expanded.get("other/fold"), Some(&Some(3)));
    assert_eq!(project.expanded.len(), 4102);
    let visits = MOVE_VISITS.get();
    eprintln!("renaming a three-row branch visited {visits} expanded records");
    assert_eq!(visits, 3);
}

#[cfg(test)]
#[test]
fn changed_directory_projection_keeps_unchanged_sibling_paths() {
    let old = proteus_extension::json!({"entries": (0..3072).map(|index| {
        let name = format!("file-{index}.rs");
        proteus_extension::json!({"name":name,"path":name,"kind":"file"})
    }).collect::<Vec<_>>()});
    let first = project_reply(&old, None);
    let mut second_reply = old;
    second_reply["entries"][0]["name"] = proteus_extension::json!("Alias");
    second_reply["entries"][3071]["path"] = proteus_extension::json!("renamed.rs");
    let updated = project_reply(&second_reply, Some(&first));
    assert!(!Rc::ptr_eq(&first, &updated));
    assert_eq!(updated.entries[0].name(), "Alias");
    assert_eq!(updated.entries[3071].path.as_ref(), "renamed.rs");
    let reused = first.entries.iter().zip(&updated.entries)
        .filter(|(old, new)| Rc::ptr_eq(&old.path, &new.path)).count();
    eprintln!("3072-row changed directory: {reused} unchanged paths shared");
    assert_eq!(reused, 3071);
}

#[cfg(test)]
#[test]
fn inserting_into_a_wide_directory_keeps_shifted_path_allocations() {
    let reply = proteus_extension::json!({"entries": (0..4096).map(|index| {
        let name = format!("z-{index:04}.rs");
        proteus_extension::json!({"name":name,"path":name,"kind":"file"})
    }).collect::<Vec<_>>()});
    let first = project_reply(&reply, None);
    let mut added = reply.clone();
    added["entries"].as_array_mut().unwrap().insert(0,
        proteus_extension::json!({"name":"new.rs","path":"new.rs","kind":"file"}));
    let grown = project_reply(&added, Some(&first));
    assert_eq!(grown.entries[0].path.as_ref(), "new.rs");
    assert_eq!(grown.entries.len(), 4097);
    let retained = first.entries.iter().zip(&grown.entries[1..])
        .filter(|(old,new)| Rc::ptr_eq(&old.path,&new.path)).count();
    eprintln!("front insertion among 4096 siblings: {retained} paths still shared");
    assert_eq!(retained, 4096);
    let returned = project_reply(&reply, Some(&grown));
    assert_eq!(returned.entries.len(), 4096);
    assert!(returned.entries.iter().zip(&grown.entries[1..])
        .all(|(new,old)| Rc::ptr_eq(&old.path,&new.path)));
}

#[cfg(test)]
#[test]
fn deleting_one_directory_from_a_wide_listing_needs_no_index() {
    let make = |removed: Option<usize>| {
        let reply = proteus_extension::json!({"entries":
            (0..4096).filter(|index| Some(*index) != removed).map(|index| {
                let name = format!("folder-{index:04}");
                proteus_extension::json!({"name":name, "path":name, "kind":"directory"})
            }).collect::<Vec<_>>()
        });
        Listing::parse(&reply)
    };
    let mut project = Project::default();
    project.listings.insert(String::new(), Stale(Rc::new(make(None))));
    let deleted = "folder-1024";
    let nested = "folder-1024/nested";
    let sibling = "folder-1025";
    for open in [deleted, nested, sibling] {
        project.mark_open(open.into());
        project.listings.insert(open.to_owned(), Fresh(Rc::new(Listing::default())));
    }
    project.expanding_subtree = Some(nested.into());
    VANISHED_INDEX_BUILDS.set(0);

    let (reply, pending) = project.read_listing("", &mut |_: &str| Ok(make(Some(1024))));
    assert!(!pending);
    assert_eq!(reply.unwrap().entries.len(), 4095);
    for removed in [deleted, nested] {
        assert!(!project.is_expanded(removed) && project.cached(removed).is_none());
    }
    assert!(project.is_expanded(sibling) && project.cached(sibling).is_some());
    assert!(project.expanding_subtree.is_none());
    assert_eq!(VANISHED_INDEX_BUILDS.get(), 0);
}

#[cfg(test)]
#[test]
fn ordered_deletion_does_not_prove_absence_for_a_duplicate() {
    let make = |paths: &[&str]| Listing::parse(&proteus_extension::json!({"entries":
        paths.iter().map(|path| proteus_extension::json!({"name":path, "path":path, "kind":"directory"}))
            .collect::<Vec<_>>()
    }));
    assert_eq!(single_removed_folder(&make(&["a", "a", "b"]), &make(&["a", "b"])), None);
    assert_eq!(single_removed_folder(&make(&["a", "b", "c"]), &make(&["a", "b"])), Some("c"));
    let previous = make(&["a", "b", "c"]);
    let reordered = make(&["c", "a"]);
    assert_eq!(single_removed_folder(&previous, &reordered), None);
    let mut project = Project::default();
    for path in ["a", "b", "c"] {
        project.mark_open(path.into());
    }
    VANISHED_INDEX_BUILDS.set(0);
    project.remove_vanished(&previous, &reordered);
    assert_eq!(VANISHED_INDEX_BUILDS.get(), 1);
    assert!(project.is_expanded("a") && project.is_expanded("c"));
    assert!(!project.is_expanded("b"));
}

#[cfg(test)]
thread_local! {
    static FOLDED_OPEN_KEYS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn recursive_expand_resumes_through_the_open_fold_prefix_without_copying_ancestor_keys() {
    let head = "scope-".repeat(20);
    let tail = format!("{head}/{}", vec!["deep-folder"; CHAIN - 1].join("/"));
    let mut project = Project::default();
    project.heads.insert(tail.clone().into(), head.into());
    let mut turns = 0;
    let mut load = |path: &str| {
        assert_eq!(path, tail);
        turns += 1;
        Err(proteus_extension::HttpPending.into())
    };

    project.expand_all(&tail, &mut load);
    assert_eq!(project.expanding_subtree.as_deref(), Some(tail.as_str()));
    let opened = project.open_paths();
    assert_eq!(opened.len(), CHAIN + 1);
    FOLDED_OPEN_KEYS_BUILT.set(0);
    for _ in 0..8 {
        project.continue_expansion(&mut load);
    }

    assert_eq!(turns, 9);
    assert_eq!(project.open_paths(), opened);
    assert_eq!(project.expanding_subtree.as_deref(), Some(tail.as_str()));
    let copies = FOLDED_OPEN_KEYS_BUILT.get();
    eprintln!("Folded ancestor keys copied across deferred recursive expansion: {copies}");
    assert_eq!(copies, 0);
}

#[cfg(test)]
#[test]
fn balanced_file_refresh_shares_paths_across_independent_insertions_and_removals() {
    use proteus_extension::json;
    let entry = |name: &str| json!({"name":name, "path":format!("./{name}"), "kind":"file"});
    let entries: Vec<_> = (0..4096)
        .map(|index| entry(&format!("выход-{index:04}.rs")))
        .collect();
    let reply = json!({"entries":entries,"workspace_path":"/fixture"});
    let prior = project_reply(&reply, None);

    for insert_at_start in [true, false] {
        let mut refresh = reply.clone();
        let entries = refresh["entries"].as_array_mut().unwrap();
        if insert_at_start {
            entries.pop();
            entries.insert(0, entry("добавлен.rs"));
        } else {
            entries.remove(0);
            entries.push(entry("добавлен.rs"));
        }
        entries[2048]["name"] = json!("изменённая подпись");
        entries[2048]["kind"] = json!("symlink");
        let next = project_reply(&refresh, Some(&prior));
        assert_eq!(next.entries, Listing::parse(&refresh).entries);
        assert_eq!(next.entries[2048].name(), "изменённая подпись");
        assert_eq!(next.entries[2048].kind, Kind::Symlink);
        let (old, new) = if insert_at_start {
            (&prior.entries[..4095], &next.entries[1..])
        } else {
            (&prior.entries[1..], &next.entries[..4095])
        };
        let shared = old
            .iter()
            .zip(new)
            .filter(|(old, new)| Rc::ptr_eq(&old.path, &new.path))
            .count();
        eprintln!("balanced refresh, inserted first={insert_at_start}: {shared}/4095 paths shared");
        assert_eq!(shared, 4095);
    }
}

#[cfg(test)]
#[test]
fn closing_panel_during_full_refresh_does_not_park_stale_fold_shape() {
    use proteus_extension::json;
    let directory = |path: &str, name: &str| json!({"name":name,"path":path,"kind":"directory"});
    let listing = |entries: Vec<Value>| Listing::parse(&json!({"entries":entries}));
    let mut project = Project::default();
    let mut before = |path: &str| {
        Ok(match path {
            "" => listing(vec![directory("src", "src")]),
            "src" => listing(vec![json!({"name":"old.rs","path":"src/old.rs","kind":"file"})]),
            _ => panic!("unexpected initial listing {path}"),
        })
    };
    let rows = project.lines("fixture", &mut before).unwrap();
    assert_eq!(rows[1].label(), "src");
    let stale = Rc::downgrade(project.cached("src").unwrap());
    project.invalidate(true);
    project.release_idle_listings(None);
    assert!(stale.upgrade().is_none(), "closing must release obsolete file rows");

    let mut reads = Vec::new();
    let rows = project
        .lines("fixture", &mut |path: &str| {
            reads.push(path.to_owned());
            Ok(match path {
                "" => listing(vec![directory("src", "src")]),
                "src" => listing(vec![directory("src/new", "new")]),
                "src/new" => listing(vec![]),
                _ => panic!("unexpected reopened listing {path}"),
            })
        })
        .unwrap();
    eprintln!("reopened directory reads: {reads:?}; row: {}", rows[1].label());
    assert_eq!(reads, ["", "src", "src/new"]);
    assert_eq!(rows[1].label(), "src/new");
    assert_eq!(rows[1].path(), "src/new");
    assert_eq!(rows[1].id(), "src");
}

#[cfg(test)]
thread_local! {
    static PRELOAD_FOLDERS_VISITED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn large_open_leaf_directory_does_not_consume_the_priority_read_scan() {
    use proteus_extension::json;

    let listing = |paths: Vec<String>| Listing::parse(&json!({
        "entries": paths.iter().map(|path| json!({
            "name": paths::name(path), "path": path, "kind": "directory",
        })).collect::<Vec<_>>()
    }));
    let mut project = Project::default();
    for path in ["wide", "wide-sibling", "wide-sibling/open", "another"] {
        project.mark_open(path.into());
    }
    let root = listing(["wide", "wide-sibling", "another"].map(str::to_owned).to_vec());
    let wide = listing((0..1000).map(|n| format!("wide/child-{n}")).collect());
    let sibling = listing(vec!["wide-sibling/open".into()]);
    let mut reads = Vec::new();
    let mut load = |path: &str| {
        reads.push(path.to_owned());
        Ok(match path {
            "" => root.clone(),
            "wide" => wide.clone(),
            "wide-sibling" => sibling.clone(),
            _ => Listing::default(),
        })
    };

    PRELOAD_FOLDERS_VISITED.set(0);
    let rows = project.lines("root", &mut load).unwrap();
    let preloaded = PRELOAD_FOLDERS_VISITED.get();
    assert!(rows.iter().any(|row| row.path() == "wide/child-999"));
    assert!(rows.iter().any(|row| row.path() == "wide-sibling/open"));
    eprintln!("priority read visited {preloaded} directory rows for a wide open leaf");
    assert_eq!(preloaded, 4);

    project.mark_open("wide/child-999".into());
    project.lines("root", &mut load).unwrap();
    assert!(reads.iter().any(|path| path == "wide/child-999"));
}

#[cfg(test)]
#[test]
fn a_late_ancestor_listing_keeps_the_deeper_explicit_fold_request() {
    use proteus_extension::json;
    let phase = std::cell::Cell::new(0);
    let read_count = std::cell::Cell::new(0);
    let mut loader = |path: &str| {
        let phase = phase.get();
        if (phase == 1 && matches!(path, "a" | "a/child"))
            || (phase == 2 && path == "a/child")
        {
            return Err(proteus_extension::HttpPending.into());
        }
        read_count.set(read_count.get() + 1);
        let names = match path {
            "" => vec!["a"],
            "a" if phase == 0 => vec!["child", "other"],
            "a" => vec!["child"],
            "a/other" => vec![],
            _ if path.matches('/').count() <= CHAIN => vec!["child"],
            _ => vec![],
        };
        let entries: Vec<_> = names.into_iter().map(|name| {
            let child = if path.is_empty() { name.to_owned() } else { format!("{path}/{name}") };
            json!({"name":name,"path":child,"kind":"directory"})
        }).collect();
        Ok(Listing::parse(&json!({"entries": entries})))
    };
    let mut project = Project::default();
    project.expand("a", &mut loader);
    let initial = project.lines("p", &mut loader).unwrap();
    assert!(initial.iter().any(|row| row.path() == "a/other"));
    project.invalidate(true);
    phase.set(1);
    project.expand("a", &mut loader);
    project.expand("a/child", &mut loader);
    assert_eq!(project.expanded["a/child"], Some(CHAIN as u8));

    phase.set(2);
    project.lines("p", &mut loader).unwrap();
    assert_eq!(project.expanded["a/child"], Some(CHAIN as u8), "late ancestor shortened the child expansion");
    phase.set(3);
    project.lines("p", &mut loader).unwrap();
    assert!(project.is_expanded(&format!("a{}", "/child".repeat(CHAIN + 1))));
    assert!(read_count.get() > CHAIN);
}

#[cfg(test)]
#[test]
fn permanent_workspace_listing_failure_releases_old_folded_row_owners() {
    use proteus_extension::json;
    let listing = |path: &str| {
        Ok(Listing::parse(&json!({"entries": match path {
            "" => json!([{"name":"src","path":"src","kind":"directory"}]),
            "src" => json!([{"name":"deep","path":"src/deep","kind":"directory"}]),
            _ => json!([{"name":"main.rs","path":"src/deep/main.rs","kind":"file"}]),
        }})))
    };
    let mut project = Project::default();
    let rows = project.lines("p", &mut { listing }).unwrap();
    assert!(rows.iter().any(|line| line.path() == "src/deep" && line.id() == "src"));
    assert_eq!(project.folder_for_row("src"), Some("src/deep"));
    let stale_path = Rc::downgrade(project.heads.get_key_value("src/deep").unwrap().0);
    drop(rows);
    project.invalidate(true);

    let mut pending = |_: &str| Err(proteus_extension::HttpPending.into());
    project.lines("p", &mut pending).unwrap();
    assert_eq!(project.folder_for_row("src"), Some("src/deep"));
    let mut unavailable = |_: &str| Err(proteus_extension::anyhow!("workspace offline"));
    assert!(project.lines("p", &mut unavailable).is_err());
    assert_eq!(project.folder_for_row("src"), None, "retired mount still owns folded rows");
    assert!(stale_path.upgrade().is_none());
    assert_eq!(project.heads.capacity(), 0);

    project.invalidate(true);
    project.lines("p", &mut { listing }).unwrap();
    assert_eq!(project.folder_for_row("src"), Some("src/deep"));
}

#[cfg(test)]
mod explicit_expand_allocations {
    use super::*;
    use proteus_extension::json;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ALLOCS: Cell<Option<usize>> = const { Cell::new(None) };
    }

    struct Count;

    #[global_allocator]
    static ALLOCATOR: Count = Count;

    unsafe impl GlobalAlloc for Count {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = ALLOCS.try_with(|slot| {
                if let Some(count) = slot.get() {
                    slot.set(Some(count + 1));
                }
            });
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[test]
    fn explicitly_expanding_a_cached_fold_owns_only_new_expansion_keys() {
        let mut project = Project::default();
        let mut deepest = "a".to_owned();
        for _ in 0..CHAIN {
            let child = format!("{deepest}/a");
            let body = Listing::parse(&json!({"entries":[{"name":"a","path":child,"kind":"directory"}]}));
            project.listings.insert(deepest, Fresh(Rc::new(body)));
            deepest = child;
        }
        let mut no_load = |path: &str| -> Result<Listing> { panic!("unexpected load: {path}") };

        ALLOCS.set(Some(0));
        project.expand("a", &mut no_load);
        let first = ALLOCS.replace(None).unwrap();
        assert!(project.is_expanded(&deepest));
        assert_eq!(project.expanded.len(), CHAIN + 2);
        // One string per newly opened directory plus a few BTreeMap nodes.
        assert!(first <= CHAIN + 9, "first fold allocated {first} times");

        ALLOCS.set(Some(0));
        for _ in 0..128 {
            project.expand("a", &mut no_load);
        }
        let repeated = ALLOCS.replace(None).unwrap();
        eprintln!("cached expansion allocations: {first} first, {repeated} after reopen");
        assert_eq!(repeated, 0, "repeat folds allocated transient path copies");
    }
}


#[cfg(test)]
thread_local! {
    static PRUNE_FOLDERS_EXAMINED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn sparse_expansion_in_a_wide_directory_shares_the_prune_scan() {
    use proteus_extension::json;
    const WIDTH: usize = 8192;
    let parent = Listing::parse(&json!({"entries":(0..WIDTH).map(|i| {
        let path = format!("sibling-{i}");
        json!({"name":path, "path":path, "kind":"directory"})
    }).collect::<Vec<_>>()}));
    let mut project = Project::default();
    project.listings.insert(String::new(), Fresh(Rc::new(parent)));
    for i in WIDTH - 12..WIDTH {
        project.mark_open(format!("sibling-{i}"));
    }
    project.mark_open("missing".into());

    PRUNE_FOLDERS_EXAMINED.set(0);
    let rows = project
        .lines("fixture", &mut |_: &str| Ok(Listing::default()))
        .unwrap();
    assert_eq!(rows.len(), WIDTH + 1);
    assert!(!project.is_expanded("missing"));
    assert!(project.is_expanded("sibling-8191"));
    assert_eq!(project.expanded.len(), 13);
    let examined = PRUNE_FOLDERS_EXAMINED.get();
    eprintln!("wide listing: {examined} prune folder visits");
    assert_eq!(examined, WIDTH);
}
