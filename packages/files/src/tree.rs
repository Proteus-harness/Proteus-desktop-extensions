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

#[derive(Debug)]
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

impl Listing {
    pub fn parse(root: &Value) -> Self {
        let workspace_path = root
            .opt_str("workspace_path")
            .filter(|path| !path.is_empty())
            .map(|path| Box::<str>::from(path).into_string());
        let entries = root.list("entries");
        let mut visible = Vec::with_capacity(entries.len());
        for entry in entries {
            let name = entry.str("name");
            if EXCLUDED.contains(&name) {
                continue;
            }
            let kind = match entry.str("kind") {
                "directory" => Kind::Directory,
                "file" => Kind::File,
                "symlink" => Kind::Symlink,
                _ => Kind::Other,
            };
            let path = entry.str("path").trim_start_matches("./").into();
            visible.push(Entry::new(Cow::Borrowed(name), path, kind));
        }
        Self {
            entries: visible.into_boxed_slice(),
            workspace_path,
            truncated: root.bool("truncated"),
        }
    }

    fn folders(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == Kind::Directory)
            .map(|entry| entry.path.as_ref())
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

pub type Loader<'a> = dyn FnMut(&str) -> Result<Listing> + 'a;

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
        for (path, cached) in &mut self.listings {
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
                *cached = Parked;
            }
        }
    }

    /// A partial refresh rechecks expanded folders. Cached rows remain usable
    /// until the request settles. Expire failed readings so they can retry.
    pub fn invalidate(&mut self, full: bool) {
        self.listings.retain(|path, state| match state {
            Failed => false,
            Parked => !full && !self.expanded.contains_key(path),
            Fresh(body) if full || path.is_empty() || self.expanded.contains_key(path) => {
                *state = Stale(Rc::clone(body));
                true
            }
            _ => true,
        });
    }

    /// A completed local write knows the previous listing may be wrong.
    pub(super) fn clear_listings(&mut self) {
        self.listings.clear();
    }

    fn settled(&self, path: &str) -> bool {
        matches!(self.listings.get(path), Some(Fresh(_) | Failed))
    }

    // The flag reports a pending read, even when an old listing remains visible.
    fn listing(&mut self, path: &str, load: &mut Loader) -> (Option<Rc<Listing>>, bool) {
        match self.listings.get(path) {
            Some(Fresh(listing)) => (Some(Rc::clone(listing)), false),
            Some(Failed) => (None, false),
            _ => {
                let (body, pending) = self.read_listing(path, load);
                (body.ok(), pending)
            }
        }
    }

    fn read_listing(&mut self, path: &str, load: &mut Loader) -> (Result<Rc<Listing>>, bool) {
        match load(path) {
            Ok(listing) => {
                if !listing.truncated
                    && let Some(previous) = self.cached(path).cloned()
                {
                    self.remove_vanished(&previous, &listing);
                }
                let listing = Rc::new(listing);
                self.listings
                    .insert(path.to_owned(), Fresh(Rc::clone(&listing)));
                (Ok(listing), false)
            }
            Err(error) if error.is::<proteus_extension::HttpPending>() => {
                (self.cached(path).cloned().ok_or(error), true)
            }
            Err(error) => {
                self.forget_listings_below(path);
                self.listings.insert(path.to_owned(), Failed);
                (Err(error), false)
            }
        }
    }

    fn remove_vanished(&mut self, previous: &Listing, current: &Listing) {
        if previous.folders().eq(current.folders()) {
            return;
        }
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
        self.listings.retain(|path, _| !removed(path));
        if self.expanding_subtree.as_deref().is_some_and(|target| {
            removed(target) || vanished.iter().any(|folder| paths::within(folder, target))
        }) {
            self.expanding_subtree = None;
        }
        self.clear_expanded_where(removed);
    }

    fn forget_listings_below(&mut self, path: &str) {
        self.listings
            .retain(|cached, _| !paths::within(cached, path));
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
        load: &mut Loader,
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
            let pending = std::cell::RefCell::new(HashSet::new());
            let mut load = |path: &str| {
                if pending.borrow().contains(path) {
                    return Err(proteus_extension::HttpPending.into());
                }
                let result = load(path);
                if result
                    .as_ref()
                    .is_err_and(|error| error.is::<proteus_extension::HttpPending>())
                {
                    pending.borrow_mut().insert(path.to_owned());
                }
                result
            };
            if self
                .expanded
                .iter()
                .any(|(path, remaining)| remaining.is_some() || !self.settled(path))
            {
                self.read_open_children(&root, &mut load);
            }
            let mut budget = if pending.borrow().is_empty() {
                LOOKAHEAD
            } else {
                0
            };
            self.visit(&root, 1, &mut load, &mut budget, &mut emit)
        } else {
            false
        };
        self.prune();
        Ok(truncated)
    }

    fn read_open_children(&mut self, listing: &Listing, load: &mut Loader) {
        for path in listing.folders() {
            if !self.expanded.contains_key(path) {
                continue;
            }
            let (child, pending) = self.listing(path, load);
            if !pending
                && let Some(remaining) = self.expanded.get_mut(path).and_then(Option::take)
                && remaining > 0
                && let Some(target) = child.as_ref().and_then(|child| child.single_folder())
            {
                self.expanded
                    .insert(target.path.to_string(), Some(remaining - 1));
            }
            if let Some(child) = child {
                self.read_open_children(&child, load);
            }
        }
    }

    #[cfg(test)]
    pub fn lines(&mut self, root_label: &str, load: &mut Loader) -> Result<Vec<Line>> {
        let mut lines = Vec::new();
        self.visit_lines(|_| root_label.to_owned(), load, |line| lines.push(line))?;
        Ok(lines)
    }

    fn visit(
        &mut self,
        listing: &Listing,
        depth: usize,
        load: &mut Loader,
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
        load: &mut Loader,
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
                self.expanded.entry(ancestor.to_owned()).or_default();
                depth += 1;
            }
        }
        depth
    }

    /// Expands the already displayed chain, finishing an incomplete tail as
    /// its listings arrive. The row will continue to use the head's identity.
    pub fn expand(&mut self, path: &str, load: &mut Loader) {
        // The session folder row never folds, like Zed's worktree root.
        if path.is_empty() {
            self.mark_open(String::new());
            return;
        }
        let depth = self.open_folded_ancestors(path);
        let mut path = path.to_owned();
        // fold can follow CHAIN edges, so the row can contain CHAIN + 1 folders.
        for depth in depth..=CHAIN {
            self.mark_open(path.clone());
            // A folder that failed to list before gets another try.
            self.forget_failed_read(&path);
            if depth == CHAIN {
                break; // Mark the last folder open without listing one extra level.
            }
            let (listing, pending) = self.listing(&path, load);
            if pending {
                let remaining = u8::try_from(CHAIN - depth).expect("fold limit fits in u8");
                self.expanded.insert(path, Some(remaining));
                break;
            }
            match listing.as_deref().and_then(Listing::single_folder) {
                Some(child) => path = child.path.to_string(),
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
    pub fn expand_all(&mut self, path: &str, load: &mut Loader) {
        // A new click may recheck its target, like ordinary expansion.
        // Continuations must not retry failed children on every redraw.
        self.forget_failed_read(path);
        self.expanding_subtree = Some(path.to_owned());
        self.continue_expansion(load);
    }

    pub fn continue_expansion(&mut self, load: &mut Loader) {
        let Some(path) = self.expanding_subtree.take() else {
            return;
        };
        let mut pending = false;
        // Folded ancestors don't spend the descendant traversal budget.
        self.open_folded_ancestors(&path);
        let mut queue = VecDeque::from([(path.clone(), 0)]);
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
                        .folders()
                        .take(remaining)
                        .map(|path| (path.to_owned(), depth + 1)),
                );
            }
            self.mark_open(folder);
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
        self.clear_expanded_where(|open| paths::within(open, path));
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
        let mut moved = Vec::new();
        self.expanded.retain(|open, remaining| {
            if let Some(destination) = paths::moved(open, from, to) {
                moved.push(destination);
                return false;
            }
            if from.is_empty() {
                *remaining = None;
            }
            true
        });
        for destination in moved {
            self.mark_open(destination);
        }
    }

    /// Drops open folders that vanished from a complete listing of their parent.
    fn prune(&mut self) {
        let complete = |path: &str| {
            let (parent, state) = self.listings.get_key_value(path)?;
            Some((parent.as_str(), state.complete()?))
        };
        // On wide, expanded sibling sets, scanning the same complete listing
        // for every open folder becomes quadratic. Only index those parents,
        // and keep borrowed paths for open directories, never the full listing.
        const MANY: usize = 16;
        let mut shared = HashMap::new();
        if self.expanded.len() >= MANY {
            for open in self.expanded.keys().filter(|open| !open.is_empty()) {
                if let Some((parent, listing)) = complete(paths::parent(open))
                    && listing.entries.len() >= MANY
                {
                    shared.entry(parent).or_insert((listing, 0usize)).1 += 1;
                }
            }
            shared.retain(|_, (_, count)| *count >= MANY);
        }
        let mut listed = HashSet::new();
        for (&parent, &(listing, count)) in &shared {
            let mut remaining = count;
            for path in listing.folders() {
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
                    complete(parent)
                        .is_none_or(|(_, listing)| listing.folders().any(|path| path == open))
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
