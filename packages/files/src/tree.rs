// Адаптировано из Zed: crates/project_panel/src/project_panel.rs
//! Lazily listed project tree with Zed's auto-folded directories: a folder
//! whose only child is a folder shows as one row `a/b/c`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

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
    path: String,
    kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
enum EntryName {
    PathSuffix(usize),
    Override(Box<str>),
}

impl Entry {
    fn new(name: Cow<'_, str>, path: String, kind: Kind) -> Self {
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

fn take_text<'a>(value: &mut Cow<'a, Value>, key: &str) -> Option<Cow<'a, str>> {
    match value {
        Cow::Borrowed(row) => row.opt_str(key).map(Cow::Borrowed),
        Cow::Owned(row) => match row.get_mut(key).map(Value::take) {
            Some(Value::String(text)) => Some(Cow::Owned(text)),
            _ => None,
        },
    }
}

impl Listing {
    pub fn parse(reply: impl Into<Arc<Value>>) -> Self {
        // Borrow the SDK snapshot for this projection only. Standalone reads
        // can still move their original strings and drop each row as we go.
        match Arc::try_unwrap(reply.into()) {
            Err(root) => Self::from_rows(
                Cow::Borrowed(&root),
                root.list("entries").iter().map(Cow::Borrowed),
            ),
            Ok(mut root) => {
                let rows = match root.get_mut("entries").map(Value::take) {
                    Some(Value::Array(rows)) => rows,
                    _ => Vec::new(),
                };
                Self::from_rows(Cow::Owned(root), rows.into_iter().map(Cow::Owned))
            }
        }
    }

    fn from_rows<'a>(
        mut root: Cow<'a, Value>,
        entries: impl ExactSizeIterator<Item = Cow<'a, Value>>,
    ) -> Self {
        let workspace_path = take_text(&mut root, "workspace_path")
            .filter(|path| !path.is_empty())
            .map(|path| path.into_owned().into_boxed_str().into_string());
        let truncated = root.bool("truncated");
        drop(root);
        let mut visible = Vec::with_capacity(entries.len());
        for mut entry in entries {
            let name = take_text(&mut entry, "name").unwrap_or_default();
            if EXCLUDED.contains(&name.as_ref()) {
                continue;
            }
            let kind = match entry.str("kind") {
                "directory" => Kind::Directory,
                "file" => Kind::File,
                "symlink" => Kind::Symlink,
                _ => Kind::Other,
            };
            let path = match take_text(&mut entry, "path").unwrap_or_default() {
                Cow::Owned(path) if path.capacity() == path.len() && !path.starts_with("./") => {
                    path
                }
                path => path.trim_start_matches("./").to_owned(),
            };
            visible.push(Entry::new(name, path, kind));
        }
        Self {
            entries: visible.into_boxed_slice(),
            workspace_path,
            truncated,
        }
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
    path: String,
    folded_from: Option<String>,
    label: EntryName,
    pub depth: usize,
    pub kind: LineKind,
}

impl Line {
    // The root has its own display label, independent of the empty path.
    pub(super) fn labelled(path: String, label: String, depth: usize, kind: LineKind) -> Self {
        Self {
            path,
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

pub struct Project {
    /// Listings until refresh; `None` memoizes a failed attempt, not absence.
    listings: HashMap<String, Option<Rc<Listing>>>,
    /// Keep the displayed listing only while its replacement is pending.
    stale: HashSet<String>,
    /// A parked, collapsed directory known not to be a single-folder chain.
    /// Its children are only needed if the user actually expands it.
    folded_stops: HashSet<String>,
    pub expanded: HashSet<String>,
    // A delayed recursive expansion belongs to this tree and its target subtree.
    expanding_subtree: Option<String>,
    /// A click on an incompletely loaded chain opens its remaining folders.
    opening_chains: HashMap<String, usize>,
    /// First folder of each folded row by its deepest folder.
    heads: HashMap<String, String>,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            listings: HashMap::new(),
            stale: HashSet::new(),
            folded_stops: HashSet::new(),
            expanded: HashSet::from([String::new()]),
            expanding_subtree: None,
            opening_chains: HashMap::new(),
            heads: HashMap::new(),
        }
    }
}

impl Project {
    pub(super) fn release_idle_listings(&mut self, selected: Option<&str>) {
        if self.expanding_subtree.is_some() {
            return;
        }
        // Preserve complete listings used to validate selection/remembered
        // descendants. For a collapsed, file-only folder, folding needs only
        // the negative answer; reopening the panel alone need not fetch it.
        let selected_parent = selected.map(paths::parent);
        let parents: HashSet<_> = self.expanded.iter().map(|p| paths::parent(p)).collect();
        for (path, _) in self.listings.extract_if(|path, cached| {
            !path.is_empty()
                && !self.expanded.contains(path)
                && !parents.contains(path.as_str())
                && selected_parent != Some(path.as_str())
                && cached.as_ref().is_some_and(|listing| {
                    !listing.entries.is_empty()
                        && listing.entries.iter().all(|e| e.kind != Kind::Directory)
                })
        }) {
            self.stale.remove(&path);
            self.folded_stops.insert(path);
        }
    }

    /// A partial refresh rechecks expanded folders. Cached rows remain usable
    /// until the request settles. Expire failed readings so they can retry.
    pub fn invalidate(&mut self, full: bool) {
        if full {
            self.folded_stops.clear();
        } else {
            let expanded = &self.expanded;
            self.folded_stops.retain(|path| !expanded.contains(path));
        }
        self.listings.retain(|path, listing| {
            if listing.is_none() {
                return false;
            }
            if full || path.is_empty() || self.expanded.contains(path) {
                self.stale.insert(path.clone());
            }
            true
        });
    }

    /// A completed local write knows the previous listing may be wrong.
    pub(super) fn clear_listings(&mut self) {
        self.listings.clear();
        self.folded_stops.clear();
        self.stale.clear();
    }

    fn listing(&mut self, path: &str, load: &mut Loader) -> Option<Rc<Listing>> {
        if let Some(cached) = self.listings.get(path)
            && !self.stale.contains(path)
        {
            return cached.clone();
        }
        self.read_listing(path, load).ok()
    }

    fn read_listing(&mut self, path: &str, load: &mut Loader) -> Result<Rc<Listing>> {
        match load(path) {
            Ok(listing) => {
                if !listing.truncated
                    && let Some(previous) = self.listings.get(path).and_then(Clone::clone)
                {
                    self.remove_vanished(&previous, &listing);
                }
                self.stale.remove(path);
                self.folded_stops.remove(path);
                let listing = Rc::new(listing);
                self.listings
                    .insert(path.to_owned(), Some(Rc::clone(&listing)));
                Ok(listing)
            }
            Err(error) if error.is::<proteus_extension::HttpPending>() => {
                self.listings.get(path).and_then(Clone::clone).ok_or(error)
            }
            Err(error) => {
                self.forget_listings_below(path);
                self.listings.insert(path.to_owned(), None);
                Err(error)
            }
        }
    }

    fn remove_vanished(&mut self, previous: &Listing, current: &Listing) {
        let previous = previous
            .entries
            .iter()
            .filter(|entry| entry.kind == Kind::Directory);
        let current = current
            .entries
            .iter()
            .filter(|entry| entry.kind == Kind::Directory);
        if previous
            .clone()
            .map(|entry| &entry.path)
            .eq(current.clone().map(|entry| &entry.path))
        {
            return;
        }
        let current: HashSet<_> = current.map(|entry| entry.path.as_str()).collect();
        for entry in previous.filter(|entry| !current.contains(entry.path.as_str())) {
            self.forget_listings_below(&entry.path);
            self.clear_expanded_subtree(&entry.path);
        }
    }

    fn forget_listings_below(&mut self, path: &str) {
        self.listings
            .retain(|cached, _| !paths::within(cached, path));
        self.folded_stops
            .retain(|cached| !paths::within(cached, path));
        self.stale.retain(|cached| !paths::within(cached, path));
    }

    fn cached(&self, path: &str) -> Option<&Listing> {
        self.listings.get(path).and_then(Option::as_deref)
    }

    /// Kind of a listed entry; the session folder is a directory.
    pub fn kind(&self, path: &str) -> Option<Kind> {
        if path.is_empty() {
            return Some(Kind::Directory);
        }
        self.cached(paths::parent(path))?
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .map(|entry| entry.kind)
    }

    pub(super) fn folder_for_row(&self, id: &str) -> Option<&str> {
        self.heads
            .iter()
            .find_map(|(path, head)| (head == id).then_some(path.as_str()))
    }

    /// Resolve the root label from the same listing that seeds traversal.
    /// Returns whether any displayed listing was truncated. A failed root emits no rows.
    pub fn visit_lines(
        &mut self,
        root_label: impl FnOnce(Option<&str>) -> String,
        load: &mut Loader,
        mut emit: impl FnMut(Line),
    ) -> Result<bool> {
        let root = match self.listings.get("").and_then(Option::as_ref) {
            Some(root) if !self.stale.contains("") => Rc::clone(root),
            _ => self.read_listing("", load)?,
        };
        let label = root_label(root.workspace_path.as_deref());
        let open = self.expanded.contains("");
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
            if !self.stale.is_empty()
                || !self.opening_chains.is_empty()
                || self
                    .expanded
                    .iter()
                    .any(|path| !self.listings.contains_key(path))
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
        for entry in &listing.entries {
            if entry.kind != Kind::Directory || !self.expanded.contains(&entry.path) {
                continue;
            }
            let path = &entry.path;
            let child = self.listing(path, load);
            if let Some(remaining) = self.opening_chains.get(path).copied()
                && !self.stale.contains(path)
                && self.listings.contains_key(path)
            {
                self.opening_chains.remove(path);
                if remaining > 0
                    && let Some(target) = child.as_ref().and_then(|child| child.single_folder())
                {
                    self.expanded.insert(target.path.clone());
                    self.opening_chains
                        .insert(target.path.clone(), remaining - 1);
                }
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
            let open = self.expanded.contains(&path);
            // Retain the child before moving the same path into its row.
            let child = if open {
                self.listing(&path, load)
            } else {
                None
            };
            emit(Line {
                folded_from: (path != entry.path).then(|| entry.path.clone()),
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
    ) -> (String, EntryName) {
        let mut path = entry.path.clone();
        // Most directories are not folded. Materialize a joined label only
        // for a chain, and retain it only if the final path cannot supply it.
        let mut label: Cow<'_, str> = Cow::Borrowed(entry.name());
        for _ in 0..CHAIN {
            if self.folded_stops.contains(&path) && !self.expanded.contains(&path) {
                break;
            }
            let listing = match self.listings.get(&path) {
                Some(cached) if !self.stale.contains(&path) => cached.clone(),
                cached => {
                    if !self.expanded.contains(&path) && *budget == 0 {
                        cached.cloned().flatten()
                    } else {
                        *budget = budget.saturating_sub(1);
                        self.listing(&path, load)
                    }
                }
            };
            let Some(child) = listing.as_deref().and_then(Listing::single_folder) else {
                break;
            };
            if self.expanded.contains(&path) && !self.expanded.contains(&child.path) {
                break;
            }
            let label = label.to_mut();
            label.push('/');
            label.push_str(child.name());
            path.clone_from(&child.path);
        }
        if path != entry.path {
            self.heads.insert(path.clone(), entry.path.clone());
        }
        let label = EntryName::new(label, &path);
        (path, label)
    }

    /// Expands the already displayed chain, finishing an incomplete tail as
    /// its listings arrive. The row will continue to use the head's identity.
    pub fn expand(&mut self, path: &str, load: &mut Loader) {
        // The session folder row never folds, like Zed's worktree root.
        if path.is_empty() {
            self.expanded.insert(String::new());
            return;
        }
        let mut depth = 0;
        if let Some(head) = self.heads.get(path) {
            for ancestor in
                paths::parents(path).take_while(|ancestor| paths::within(ancestor, head))
            {
                self.expanded.insert(ancestor.to_owned());
                depth += 1;
            }
        }
        let mut path = path.to_owned();
        // fold can follow CHAIN edges, so the row can contain CHAIN + 1 folders.
        for depth in depth..=CHAIN {
            self.expanded.insert(path.clone());
            // A folder that failed to list before gets another try.
            if self.listings.get(&path).is_some_and(Option::is_none) {
                self.listings.remove(&path);
            }
            if depth == CHAIN {
                break; // Mark the last folder open without listing one extra level.
            }
            let listing = self.listing(&path, load);
            if !self.listings.contains_key(&path) || self.stale.contains(&path) {
                self.opening_chains.insert(path, CHAIN - depth);
                break;
            }
            match listing.as_deref().and_then(Listing::single_folder) {
                Some(child) => path = child.path.clone(),
                None => break,
            }
        }
    }

    /// Collapses a row with the folders folded into it.
    pub fn collapse(&mut self, path: &str) {
        self.stop_overlapping_expansion(path);
        let head = self.heads.get(path).map_or(path, String::as_str);
        self.opening_chains
            .retain(|open, _| !paths::within(open, head));
        let mut open = path;
        // Only the path and its ancestors can be part of this folded row.
        while paths::within(open, head) {
            self.expanded.remove(open);
            if open == head {
                break;
            }
            open = paths::parent(open);
        }
    }

    pub fn is_expanded(&self, path: &str) -> bool {
        self.expanded.contains(path)
    }

    /// Opens every folder above `path`.
    pub fn reveal(&mut self, path: &str) {
        for folder in paths::parents(path) {
            if !self.expanded.contains(folder) {
                self.expanded.insert(folder.to_owned());
            }
        }
    }

    /// Zed's `Развернуть всё`: every folder below `path`, within limits.
    pub fn expand_all(&mut self, path: &str, load: &mut Loader) {
        self.expanding_subtree = Some(path.to_owned());
        self.continue_expansion(load);
    }

    pub fn continue_expansion(&mut self, load: &mut Loader) {
        let Some(path) = self.expanding_subtree.take() else {
            return;
        };
        let mut pending = false;
        self.expand_subtree(&path, &mut |folder| {
            let result = load(folder);
            pending |= result
                .as_ref()
                .is_err_and(|error| error.is::<proteus_extension::HttpPending>());
            result
        });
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

    fn expand_subtree(&mut self, path: &str, load: &mut Loader) {
        // The row's folded ancestors share its expansion/refresh intent.
        // Do not list them here or spend the descendant traversal budget.
        if let Some(head) = self.heads.get(path) {
            self.expanded.extend(
                paths::parents(path)
                    .take_while(|parent| paths::within(parent, head))
                    .map(str::to_owned),
            );
        }
        let mut queue = VecDeque::from([(path.to_owned(), 0)]);
        let mut listed = 0;
        while let Some((folder, depth)) = queue.pop_front() {
            listed += 1;
            if let Some(listing) = self.listing(&folder, load)
                && depth < CHAIN
            {
                // Already queued folders have priority over these children.
                let remaining = EXPAND_ALL - listed - queue.len();
                queue.extend(
                    listing
                        .entries
                        .iter()
                        .filter(|entry| entry.kind == Kind::Directory)
                        .take(remaining)
                        .map(|entry| (entry.path.clone(), depth + 1)),
                );
            }
            self.expanded.insert(folder);
        }
    }

    /// Forget this subtree's expanded state without closing the session root.
    pub fn clear_expanded_subtree(&mut self, path: &str) {
        self.stop_overlapping_expansion(path);
        self.expanded
            .retain(|open| open.is_empty() || !paths::within(open, path));
        self.opening_chains
            .retain(|open, _| !paths::within(open, path));
    }

    /// Keeps the open state of folders renamed from `from` to `to`.
    pub fn moved(&mut self, from: &str, to: &str) {
        self.stop_overlapping_expansion(from);
        self.opening_chains
            .retain(|open, _| !paths::within(open, from));
        let mut moved = Vec::new();
        self.expanded.retain(|open| {
            let Some(destination) = paths::moved(open, from, to) else {
                return true;
            };
            moved.push(destination);
            false
        });
        self.expanded.extend(moved);
    }

    /// Drops open folders that vanished from a complete listing of their parent.
    fn prune(&mut self) {
        let listings = &self.listings;
        // On wide, expanded sibling sets, scanning the same complete listing
        // for every open folder becomes quadratic. Only index those parents,
        // and keep borrowed paths for open directories, never the full listing.
        const MANY: usize = 16;
        let mut shared = HashMap::new();
        if self.expanded.len() >= MANY {
            for open in self.expanded.iter().filter(|open| !open.is_empty()) {
                if let Some((parent, Some(listing))) = listings.get_key_value(paths::parent(open))
                    && !listing.truncated
                    && !self.stale.contains(parent.as_str())
                    && listing.entries.len() >= MANY
                {
                    shared.entry(parent.as_str()).or_insert((listing, 0usize)).1 += 1;
                }
            }
            shared.retain(|_, (_, count)| *count >= MANY);
        }
        let mut listed = HashSet::new();
        for (&parent, &(listing, count)) in &shared {
            let mut remaining = count;
            for entry in &listing.entries {
                if entry.kind == Kind::Directory
                    && self.expanded.contains(&entry.path)
                    && paths::parent(&entry.path) == parent
                    && listed.insert(entry.path.as_str())
                {
                    remaining -= 1;
                    if remaining == 0 {
                        break;
                    }
                }
            }
        }
        self.expanded.retain(|open| {
            let parent = paths::parent(open);
            open.is_empty()
                || if shared.contains_key(parent) {
                    listed.contains(open.as_str())
                } else {
                    match listings.get(parent) {
                        Some(Some(listing))
                            if !listing.truncated && !self.stale.contains(parent) =>
                        {
                            listing
                                .entries
                                .iter()
                                .any(|entry| entry.kind == Kind::Directory && entry.path == *open)
                        }
                        _ => true,
                    }
                }
        });
        self.opening_chains
            .retain(|path, _| self.expanded.contains(path));
    }

    /// Whether `path` is still listed (or its parent is unknown).
    pub fn exists(&self, path: &str) -> bool {
        path.is_empty()
            || self.stale.contains(paths::parent(path))
            || match self.listings.get(paths::parent(path)) {
                Some(Some(listing)) if !listing.truncated => {
                    listing.entries.iter().any(|entry| entry.path == path)
                }
                _ => true,
            }
    }
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
