//! Bounded immutable history snapshots, shared by all views of one session.
//!
//! Sixteen records retain roughly eight neighbouring commits and their selected
//! file patches. The combined 8 MiB encoded-payload budget also bounds unusually
//! large commit messages/patches. This is a logical wire-byte budget, not RSS:
//! serde's tree and active view roots have their own allocations. Closing a
//! preview does not invalidate an immutable snapshot needed by a sibling view.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::Arc;

use proteus_extension::{Value, ValueExt};

const ENTRIES: usize = 16;
const BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Commit,
    Summary,
    Diff(String),
}

/// File and aggregate history replies retain separate metadata and LRU entries.
pub(crate) struct HistorySnapshot {
    pub(crate) fields: Value,
    text: Option<Arc<String>>,
}

impl HistorySnapshot {
    pub(crate) fn patch(&self) -> &str {
        self.text.as_deref().map_or("", String::as_str)
    }
}

// Share only the immutable names. A file diff must outlive an evicted commit
// without pinning its metadata or patch.
type Aliases = [Box<str>];

struct Entry {
    kind: Kind,
    /// One canonical record, regardless of which full/short alias read it.
    aliases: Rc<Aliases>,
    value: Arc<HistorySnapshot>,
}

impl Entry {
    fn has_alias(&self, hash: &str) -> bool {
        self.aliases.iter().any(|alias| alias.as_ref() == hash)
    }
}

struct Weighted<E> {
    entry: E,
    bytes: usize,
}

/// One owner of promotion, eviction order and byte accounting, instantiated
/// independently for mutable worktree snapshots and immutable history.
struct Retention<E> {
    entries: VecDeque<Weighted<E>>,
    bytes: usize,
    entry_limit: usize,
    byte_limit: usize,
}

impl<E> Retention<E> {
    fn with_limits(entry_limit: usize, byte_limit: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
            entry_limit,
            byte_limit,
        }
    }

    fn access(&mut self, mut matches: impl FnMut(&E) -> bool) -> Option<&E> {
        let newest = self.entries.len().checked_sub(1)?;
        // Redrawing the same diff or commit already has the right LRU order.
        // Each worktree path / (history kind, alias) identifies at most one entry.
        if !matches(&self.entries[newest].entry) {
            let index = self
                .entries
                .range(..newest)
                .position(|e| matches(&e.entry))?;
            let entry = self.entries.remove(index)?;
            self.entries.push_back(entry);
        }
        self.entries.back().map(|entry| &entry.entry)
    }

    fn insert(&mut self, entry: E, bytes: usize, replaces: Option<fn(&E, &E) -> bool>) {
        if self.entry_limit == 0 || bytes > self.byte_limit {
            return;
        }
        if let Some(replaces) = replaces {
            self.retain(|old| !replaces(old, &entry));
        }
        while self.entries.len() >= self.entry_limit || bytes > self.byte_limit - self.bytes {
            self.bytes -= self.entries.pop_front().expect("occupied retention").bytes;
        }
        self.bytes += bytes;
        self.entries.push_back(Weighted { entry, bytes });
    }

    fn retain(&mut self, mut keep: impl FnMut(&E) -> bool) {
        self.entries.retain(|entry| {
            let keep = keep(&entry.entry);
            if !keep {
                self.bytes -= entry.bytes;
            }
            keep
        });
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

impl<E> Default for Retention<E> {
    fn default() -> Self {
        Self::with_limits(ENTRIES, BYTES)
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum CommitView {
    Full,
    Inspector,
}

#[derive(Default)]
pub(crate) struct HistoryCache {
    retention: Retention<Entry>,
}

/// Count exactly serde_json's UTF-8 encoding, without a second payload string.
struct Counter(usize);
impl Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| io::Error::other("JSON size limit exceeded"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn encoded_bytes(value: &Value, limit: usize) -> Option<usize> {
    let mut counter = Counter(limit);
    serde_json::to_writer(&mut counter, value).ok()?;
    Some(limit - counter.0)
}

fn encoded_text_bytes(value: &str, limit: usize) -> Option<usize> {
    // UTF-8 bytes cannot shrink when JSON-escaped; surrounding quotes add two.
    if value.len().checked_add(2)? > limit {
        return None;
    }
    let mut counter = Counter(limit);
    serde_json::to_writer(&mut counter, value).ok()?;
    Some(limit - counter.0)
}

/// Share the immutable SDK response and measure its escaped patch size once.
pub(super) struct WorkingDiff {
    value: Arc<Value>,
    patch_bytes: Cell<Option<usize>>,
}

impl WorkingDiff {
    pub(super) fn shared(value: impl Into<Arc<Value>>) -> Rc<Self> {
        Rc::new(Self {
            value: value.into(),
            patch_bytes: Cell::new(None),
        })
    }

    pub(super) fn data(&self) -> &Value {
        &self.value
    }

    pub(super) fn encoded_patch_bytes(&self, limit: usize) -> Option<usize> {
        if let Some(bytes) = self.patch_bytes.get() {
            return (bytes <= limit).then_some(bytes);
        }
        // A failed measurement may fit a different remaining budget later.
        let bytes = encoded_text_bytes(self.value.str("patch"), limit)?;
        self.patch_bytes.set(Some(bytes));
        Some(bytes)
    }
}

struct WorkingEntry {
    path: String,
    diff: Rc<WorkingDiff>,
}

/// Mutable worktree snapshots have their own shared per-session retention
/// budget; immutable commit records cannot crowd them out (or vice versa).
#[derive(Default)]
pub(crate) struct WorkingCache {
    retention: Retention<WorkingEntry>,
    readers: HashSet<String>,
}

impl WorkingCache {
    /// Every worktree document of this session can reuse the bounded cache.
    /// A badge, panel or immutable commit viewer never reads a working diff.
    pub(crate) fn read_from(&mut self, view: &str) {
        if !self.readers.contains(view) {
            self.readers.insert(view.to_owned());
        }
    }

    pub(crate) fn release_reader(&mut self, view: &str) {
        if self.readers.remove(view) && self.readers.is_empty() {
            self.clear();
        }
    }

    pub(super) fn read_patch(
        &mut self,
        host: &proteus_extension::Host,
        path: &str,
        expected: Option<&str>,
    ) -> proteus_extension::Result<Rc<WorkingDiff>> {
        if let Some(diff) = self.get(path)
            && expected.is_none_or(|revision| diff.data().opt_str("revision") == Some(revision))
        {
            return Ok(diff);
        }
        let diff = WorkingDiff::shared(host.deferred_shared_api_for_revision(
            "/workspace/diff",
            &[("path", path)],
            expected,
        )?);
        // A null token means the source changed during the read, or the
        // filesystem cannot provide a usable revision. Show it once only.
        if diff
            .data()
            .opt_str("revision")
            .is_some_and(|actual| expected.is_none_or(|revision| actual == revision))
        {
            self.insert(path.to_owned(), Rc::clone(&diff));
        }
        Ok(diff)
    }

    pub(crate) fn get(&mut self, path: &str) -> Option<Rc<WorkingDiff>> {
        self.retention
            .access(|entry| entry.path == path)
            .map(|entry| Rc::clone(&entry.diff))
    }

    pub(crate) fn insert(&mut self, path: String, diff: Rc<WorkingDiff>) {
        // A refreshed worktree diff invalidates its previous value even when
        // the replacement is too large to keep.
        self.remove(&path);
        let Some(available) = self.retention.byte_limit.checked_sub(path.len()) else {
            return;
        };
        let Some(bytes) = encoded_bytes(diff.data(), available) else {
            return;
        };
        let cost = path.len() + bytes;
        self.retention
            .insert(WorkingEntry { path, diff }, cost, None);
    }

    pub(crate) fn remove(&mut self, path: &str) {
        self.retention.retain(|entry| entry.path != path);
    }

    pub(crate) fn retain_revisions<'a>(&mut self, entries: impl IntoIterator<Item = &'a Value>) {
        if self.retention.entries.is_empty() {
            return;
        }
        let mut keep;
        {
            // Index only cached diffs, borrowing their keys and revision tokens.
            // No index proportional to the size of the incoming Git snapshot.
            let mut revisions_with_cache_indices = self
                .retention
                .entries
                .iter()
                .enumerate()
                .filter_map(|(index, cached)| {
                    let entry = &cached.entry;
                    Some((
                        (entry.path.as_str(), entry.diff.data().opt_str("revision")?),
                        index,
                    ))
                });
            if self.retention.entries.len() == 1 {
                // A single cached diff needs no hash table or decision buffer.
                let matched =
                    revisions_with_cache_indices
                        .next()
                        .is_some_and(|((path, revision), _)| {
                            entries.into_iter().any(|row| {
                                row.opt_str("revision") == Some(revision) && row.str("path") == path
                            })
                        });
                if !matched {
                    self.clear();
                }
                return;
            }
            keep = vec![false; self.retention.entries.len()];
            let mut pending: HashMap<_, _> = revisions_with_cache_indices.collect();
            if !pending.is_empty() {
                for entry in entries {
                    if let Some(revision) = entry.opt_str("revision")
                        && let Some(index) = pending.remove(&(entry.str("path"), revision))
                    {
                        keep[index] = true;
                        if pending.is_empty() {
                            break;
                        }
                    }
                }
            }
        }
        let mut keep = keep.into_iter();
        // Retention owns byte accounting and preserves LRU order.
        self.retention
            .retain(|_| keep.next().expect("one decision per cached diff"));
    }

    pub(crate) fn clear(&mut self) {
        self.retention.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.retention.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn contains_key(&self, path: &str) -> bool {
        self.retention
            .entries
            .iter()
            .any(|entry| entry.entry.path == path)
    }
}

impl HistoryCache {
    #[cfg(test)]
    fn with_limits(entry_limit: usize, byte_limit: usize) -> Self {
        Self {
            retention: Retention::with_limits(entry_limit, byte_limit),
        }
    }

    fn get(
        &mut self,
        hash: &str,
        matches_kind: impl Fn(&Kind) -> bool,
    ) -> Option<Arc<HistorySnapshot>> {
        self.retention
            .access(|entry| matches_kind(&entry.kind) && entry.has_alias(hash))
            .map(|entry| Arc::clone(&entry.value))
    }

    pub(crate) fn projected_commit(
        &mut self,
        hash: &str,
    ) -> Option<(CommitView, Arc<HistorySnapshot>)> {
        let entry = self
            .retention
            .access(|e| matches!(e.kind, Kind::Commit | Kind::Summary) && e.has_alias(hash))?;
        let kind = if entry.kind == Kind::Commit {
            CommitView::Full
        } else {
            CommitView::Inspector
        };
        Some((kind, Arc::clone(&entry.value)))
    }

    #[cfg(test)]
    fn commit(&mut self, hash: &str) -> Option<Arc<HistorySnapshot>> {
        self.projected_commit(hash).map(|(_, value)| value)
    }

    pub(crate) fn diff(&mut self, hash: &str, path: &str) -> Option<Arc<HistorySnapshot>> {
        self.get(
            hash,
            |kind| matches!(kind, Kind::Diff(stored) if stored == path),
        )
    }

    fn weight(&self, kind: &Kind, aliases: &Aliases, raw: &Value) -> Option<usize> {
        if aliases.is_empty() {
            return None;
        }
        let limit = self.retention.byte_limit;
        let path = match kind {
            Kind::Commit | Kind::Summary => 0,
            Kind::Diff(path) => path.len(),
        };
        let available = aliases
            .iter()
            .try_fold(limit.checked_sub(path)?, |left, alias| {
                left.checked_sub(alias.len())
            })?;
        Some(limit - available + encoded_bytes(raw, available)?)
    }

    fn shared_text(&self, kind: &Kind, aliases: &Aliases, text: &str) -> Option<Arc<String>> {
        // Peeking does not promote either record. Checking bytes, not just the
        // file count, matters: path-specific diffs differ on e.g. renames.
        self.retention.entries.iter().find_map(|saved| {
            let entry = &saved.entry;
            if std::mem::discriminant(kind) == std::mem::discriminant(&entry.kind)
                || !aliases.iter().any(|a| entry.aliases.contains(a))
            {
                return None;
            }
            entry
                .value
                .text
                .as_ref()
                .filter(|t| t.as_str() == text)
                .cloned()
        })
    }

    fn insert(&mut self, kind: Kind, aliases: Rc<Aliases>, mut raw: Value) -> Arc<HistorySnapshot> {
        // Each record is still charged its full original wire size, shared or not.
        let bytes = self.weight(&kind, &aliases, &raw);
        let text = match raw.get_mut("patch") {
            Some(Value::String(text)) if !text.is_empty() => {
                let own = std::mem::take(text);
                Some(
                    bytes
                        .and_then(|_| self.shared_text(&kind, &aliases, &own))
                        .unwrap_or_else(|| Arc::new(own)),
                )
            }
            _ => None,
        };
        let value = Arc::new(HistorySnapshot { fields: raw, text });
        let Some(bytes) = bytes else { return value };
        self.retention.insert(
            Entry {
                kind,
                aliases,
                value: Arc::clone(&value),
            },
            bytes,
            Some(|old, new| {
                (old.kind == new.kind
                    || matches!(
                        (&old.kind, &new.kind),
                        (Kind::Summary, Kind::Commit) | (Kind::Commit, Kind::Summary)
                    ))
                    && new.aliases.iter().any(|alias| old.aliases.contains(alias))
            }),
        );
        value
    }

    pub(crate) fn insert_commit(&mut self, requested: &str, value: Value) -> Arc<HistorySnapshot> {
        self.insert_projected(requested, value, CommitView::Full)
    }
    pub(crate) fn insert_projected(
        &mut self,
        requested: &str,
        value: Value,
        view: CommitView,
    ) -> Arc<HistorySnapshot> {
        // Deduplicate borrowed names in place before allocating the final slice.
        let mut names = [value.str("hash"), value.str("short"), requested];
        let mut count = 0;
        for hash in names {
            if !hash.is_empty() && !names[..count].contains(&hash) {
                names[count] = hash;
                count += 1;
            }
        }
        let aliases = names[..count]
            .iter()
            .copied()
            .map(Box::<str>::from)
            .collect();
        self.insert(
            match view {
                CommitView::Full => Kind::Commit,
                CommitView::Inspector => Kind::Summary,
            },
            aliases,
            value,
        )
    }

    pub(crate) fn insert_diff(
        &mut self,
        hash: &str,
        path: &str,
        value: Value,
    ) -> Arc<HistorySnapshot> {
        let aliases = self
            .retention
            .entries
            .iter()
            .map(|entry| &entry.entry)
            .find(|entry| {
                matches!(entry.kind, Kind::Commit | Kind::Summary) && entry.has_alias(hash)
            })
            .map(|entry| Rc::clone(&entry.aliases))
            .unwrap_or_else(|| Rc::from([Box::<str>::from(hash)]));
        self.insert(Kind::Diff(path.into()), aliases, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn validated_promotion_replaces_one_alias_record_and_respects_the_existing_lru() {
        let mut cache = HistoryCache::with_limits(2, 256);
        let record = |id: &str, short: &str| json!({"hash": id, "short": short});
        let meta = record("aaaaaaa1", "aaaaaaa");
        cache.insert_projected("aaaaaaa1", meta.clone(), CommitView::Inspector);
        cache.insert_commit("bbbbbbb2", record("bbbbbbb2", "bbbbbbb"));
        assert_eq!(
            cache.projected_commit("aaaaaaa").unwrap().0,
            CommitView::Inspector
        );
        let mut full = meta.clone();
        full["patch"] = json!("x".repeat(512));
        cache.insert_commit("aaaaaaa", full);
        assert_eq!(
            cache.projected_commit("aaaaaaa1").unwrap().0,
            CommitView::Inspector
        );
        let mut empty = meta;
        empty["patch"] = json!("");
        cache.insert_commit("aaaaaaa", empty);
        assert_eq!(cache.retention.entries.len(), 2);
        assert_eq!(
            cache.projected_commit("aaaaaaa1").unwrap().0,
            CommitView::Full
        );
        cache.insert_commit("ccccccc3", record("ccccccc3", "ccccccc"));
        assert!(cache.projected_commit("bbbbbbb").is_none());
        assert_eq!(
            cache.projected_commit("aaaaaaa").unwrap().0,
            CommitView::Full
        );
    }

    #[test]
    fn final_working_reader_drops_patches_but_siblings_and_unrelated_closes_do_not() {
        let mut cache = WorkingCache::default();
        let path = "main.rs";
        let payload = WorkingDiff::shared(json!({"patch":"+moved", "revision":"1"}));
        let weak = Rc::downgrade(&payload);
        cache.read_from("working tree");
        cache.read_from("diff");
        cache.read_from("diff");
        cache.insert(path.into(), payload);
        cache.release_reader("badge");
        cache.release_reader("working tree");
        assert!(weak.upgrade().is_some());
        cache.release_reader("diff");
        assert!(weak.upgrade().is_none());
        assert_eq!(cache.retention.bytes, 0);
        cache.release_reader("diff");
        cache.read_from("new");
        assert!(cache.get(path).is_none());
    }

    #[test]
    fn exact_json_cost_and_escaping_govern_both_admission_paths() {
        let text = "\u{0}\n\\\"Ж";
        let wire = serde_json::to_vec(text).unwrap().len();
        assert_eq!(encoded_text_bytes(text, wire), Some(wire));
        assert_eq!(encoded_text_bytes(text, wire - 1), None);
        let value = json!({"patch":text});
        let wire = serde_json::to_vec(&value).unwrap().len();
        assert_eq!(encoded_bytes(&value, wire), Some(wire));
        assert_eq!(encoded_bytes(&value, wire - 1), None);
        let mut working = WorkingCache {
            retention: Retention::with_limits(2, wire + 1),
            ..Default::default()
        };
        working.insert("a".into(), WorkingDiff::shared(value.clone()));
        assert!(working.contains_key("a"));
        working.insert("bb".into(), WorkingDiff::shared(value));
        assert!(!working.contains_key("bb"));
        assert!(working.contains_key("a"));
    }

    #[test]
    fn measured_patch_bytes_follow_the_retained_diff_not_an_earlier_budget_or_payload() {
        let mut cache = WorkingCache::default();
        let text = "+Ю\t\"\n";
        let size = serde_json::to_vec(text).unwrap().len();
        let original = WorkingDiff::shared(json!({"patch":text,"revision":"original"}));
        cache.insert("one".into(), Rc::clone(&original));

        assert_eq!(original.encoded_patch_bytes(size - 1), None);
        assert_eq!(original.patch_bytes.get(), None);
        assert_eq!(original.encoded_patch_bytes(size), Some(size));
        assert_eq!(original.patch_bytes.get(), Some(size));
        assert_eq!(original.encoded_patch_bytes(size - 1), None);

        cache.insert(
            "one".into(),
            WorkingDiff::shared(json!({"patch":"new","revision":"replacement"})),
        );
        let replacement = cache.get("one").unwrap();
        assert_eq!(original.encoded_patch_bytes(size), Some(size));
        assert_eq!(replacement.patch_bytes.get(), None);
        assert_eq!(replacement.encoded_patch_bytes(5), Some(5));
        assert_eq!(replacement.encoded_patch_bytes(4), None);
    }

    #[test]
    fn measuring_a_held_diff_does_not_depend_on_which_entry_was_touched_last() {
        let mut cache = WorkingCache::default();
        let first = WorkingDiff::shared(json!({"patch": "A"}));
        let second = WorkingDiff::shared(json!({"patch": "BBBB"}));
        cache.insert("first".into(), first.clone());
        cache.insert("second".into(), second.clone());

        assert_eq!(first.encoded_patch_bytes(3), Some(3));
        assert_eq!(first.patch_bytes.get(), Some(3));
        assert_eq!(second.patch_bytes.get(), None);
        cache.remove("first");
        assert_eq!(first.encoded_patch_bytes(2), None);
        assert_eq!(second.encoded_patch_bytes(6), Some(6));
    }

    #[test]
    fn working_diffs_have_an_independent_lru_byte_budget() {
        let mut cache = WorkingCache::default();
        for n in 0..100 {
            cache.insert(
                n.to_string(),
                WorkingDiff::shared(json!({"patch":"\n\\\"Ж".repeat(30_000), "revision":"r"})),
            );
            assert!(cache.retention.bytes <= BYTES);
            assert!(cache.len() <= ENTRIES);
        }
        assert!(cache.get("0").is_none());
        assert!(cache.get("99").is_some());
        // Touching an entry promotes it; byte-heavy insertion evicts older ones.
        cache.insert(
            "large".into(),
            WorkingDiff::shared(json!({"patch":"x".repeat(BYTES)})),
        );
        assert!(!cache.contains_key("large"));
        assert!(cache.contains_key("99"));
        cache.retain_revisions(&[]);
        assert_eq!(cache.retention.bytes, 0);
    }

    #[test]
    fn a_single_status_walk_preserves_matching_duplicates_and_expires_the_rest() {
        let mut cache = WorkingCache::default();
        for (path, revision) in [
            ("same", json!("v1")),
            ("different", json!("v2")),
            ("missing", json!("v3")),
            ("legacy", Value::Null),
            ("empty-token", json!("")),
        ] {
            cache.insert(
                path.into(),
                WorkingDiff::shared(json!({"revision": revision})),
            );
        }
        let mut rows = vec![json!({"path":"irrelevant","revision":"r"}); 4096];
        rows.extend([
            json!({"path":"same","revision":"not-v1"}),
            json!({"path":"different","revision":"not-v2"}),
            json!({"path":"same","revision":"v1"}),
            json!({"path":"same","revision":"not-v1"}),
            json!({"path":"legacy"}),
            json!({"path":"empty-token","revision":""}),
        ]);
        let mut old_visits = 0;
        let expected: Vec<_> = cache
            .retention
            .entries
            .iter()
            .filter_map(|item| {
                let entry = &item.entry;
                let path = &entry.path;
                let revision = entry.diff.data().opt_str("revision")?;
                rows.iter()
                    .inspect(|_| old_visits += 1)
                    .any(|row| row.str("path") == path && row.opt_str("revision") == Some(revision))
                    .then(|| path.clone())
            })
            .collect();
        let mut visits = 0;
        cache.retain_revisions(rows.iter().inspect(|_| visits += 1));
        assert_eq!(visits, rows.len());
        assert_eq!(old_visits, 16_405);
        assert_eq!(
            cache
                .retention
                .entries
                .iter()
                .map(|x| x.entry.path.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            cache.retention.bytes,
            cache
                .retention
                .entries
                .iter()
                .map(|x| x.bytes)
                .sum::<usize>()
        );
        let mut visits = 0;
        cache.retain_revisions(rows.iter().chain(&rows).inspect(|_| visits += 1));
        assert_eq!(visits, rows.len());

        // With only one remaining diff, a later exact match still wins.
        cache.remove("empty-token");
        let bytes = cache.retention.bytes;
        let mut visits = 0;
        cache.retain_revisions(rows.iter().inspect(|_| visits += 1));
        assert_eq!(visits, 4099);
        assert_eq!(cache.retention.bytes, bytes);
        assert!(cache.contains_key("same"));
        cache.retain_revisions([&json!({"path":"same","revision":"changed"})]);
        assert_eq!((cache.len(), cache.retention.bytes), (0, 0));
    }

    #[test]
    fn working_hits_share_the_sdk_value_and_discard_the_owner_on_invalidation() {
        let mut cache = WorkingCache::default();
        let response = Arc::new(json!({"patch":"кошка", "revision":"r"}));
        let value = WorkingDiff::shared(Arc::clone(&response));
        let weak = Rc::downgrade(&value);
        cache.insert("a".into(), value);
        let first = cache.get("a").unwrap();
        let second = cache.get("a").unwrap();
        assert!(Rc::ptr_eq(&first, &second));
        assert!(Arc::ptr_eq(&response, &first.value));
        assert_eq!(Rc::strong_count(&first), 3);
        cache.remove("a");
        assert!(cache.get("a").is_none());
        assert_eq!(Rc::strong_count(&first), 2);
        drop((first, second));
        assert!(weak.upgrade().is_none());
        assert_eq!(Arc::strong_count(&response), 1);
    }

    #[test]
    fn oversized_replacement_invalidates_worktree_but_preserves_history() {
        let mut working = WorkingCache {
            retention: Retention::with_limits(2, 120),
            ..Default::default()
        };
        let mut history = HistoryCache::with_limits(2, 120);
        working.insert(
            "file".into(),
            WorkingDiff::shared(json!({"patch": "small"})),
        );
        working.insert(
            "sibling".into(),
            WorkingDiff::shared(json!({"patch": "small"})),
        );
        history.insert_commit("short", commit("full", "short"));

        working.insert(
            "file".into(),
            WorkingDiff::shared(json!({"patch": "x".repeat(200)})),
        );
        history.insert_commit(
            "short",
            json!({"hash": "full", "short": "short", "patch": "x".repeat(200)}),
        );

        assert!(working.get("file").is_none());
        assert!(working.get("sibling").is_some());
        assert_eq!(history.commit("short").unwrap().patch(), "synthetic");
        assert!(history.commit("full").is_some());
    }

    fn commit(hash: &str, short: &str) -> Value {
        json!({"hash": hash, "short": short, "patch": "synthetic"})
    }

    #[test]
    fn aliases_share_identity_and_evict_together() {
        let mut cache = HistoryCache::with_limits(2, usize::MAX);
        let first = cache.insert_commit("first", commit("first-full", "first"));
        assert!(Arc::ptr_eq(&first, &cache.commit("first-full").unwrap()));
        assert!(Arc::ptr_eq(&first, &cache.commit("first").unwrap()));
        cache.insert_commit("second", commit("second-full", "second"));
        cache.commit("first"); // recent hit protects first.
        cache.insert_commit("third", commit("third-full", "third"));
        assert!(cache.commit("second").is_none());
        assert!(cache.commit("second-full").is_none());
        assert!(cache.commit("first").is_some());
        assert_eq!(cache.retention.entries.len(), 2);
    }

    #[test]
    fn commit_and_diff_share_entry_and_byte_budgets() {
        let mut cache = HistoryCache::with_limits(3, 200);
        for n in 0..100 {
            cache.insert_commit(
                &format!("{n}"),
                commit(&format!("full-{n}"), &format!("{n}")),
            );
            cache.insert_diff(
                &format!("full-{n}"),
                "file",
                json!({"patch":"synthetic\\\"\n☕"}),
            );
            assert!(cache.retention.entries.len() <= 3);
            assert!(cache.retention.bytes <= 200);
            assert_eq!(
                cache.retention.bytes,
                cache
                    .retention
                    .entries
                    .iter()
                    .map(|entry| entry.bytes)
                    .sum::<usize>()
            );
        }
    }

    #[test]
    fn byte_pressure_evicts_lru_even_below_the_entry_limit() {
        let first = commit("first-full", "first");
        let bytes = serde_json::to_vec(&first).unwrap().len() + "first-full".len() + "first".len();
        let mut cache = HistoryCache::with_limits(16, bytes + 1);
        cache.insert_commit("first", first);
        cache.insert_commit("other", commit("other-full", "other"));
        assert_eq!(cache.retention.entries.len(), 1);
        assert!(cache.commit("first").is_none());
        assert!(cache.commit("first-full").is_none());
        assert!(cache.commit("other").is_some());
        assert!(cache.retention.bytes <= bytes + 1);
    }

    #[test]
    fn equal_history_text_has_one_owner_without_linking_metadata_or_retention() {
        let mut cache = HistoryCache::with_limits(2, usize::MAX);
        let same = "same patch Ω".repeat(128);
        let a = cache.insert_commit(
            "short",
            json!({"hash":"full", "short":"short", "patch":same, "marker":"only commit"}),
        );
        let b = cache.insert_diff(
            "full",
            "different-path",
            json!({"patch":same, "marker":"only diff"}),
        );
        let original_text = Arc::downgrade(a.text.as_ref().unwrap());
        assert!(Arc::ptr_eq(
            a.text.as_ref().unwrap(),
            b.text.as_ref().unwrap()
        ));
        assert_eq!(a.fields["marker"], "only commit");
        assert_eq!(b.fields["marker"], "only diff");
        let a_meta = Arc::downgrade(&a);
        let b_meta = Arc::downgrade(&b);
        drop((a, b));
        cache.insert_commit("other", commit("other-full", "other"));
        assert!(a_meta.upgrade().is_none());
        assert_eq!(cache.diff("short", "different-path").unwrap().patch(), same);
        cache.insert_commit("third", commit("third-full", "third"));
        cache.insert_commit("fourth", commit("fourth-full", "fourth"));
        assert!(b_meta.upgrade().is_none());
        assert!(original_text.upgrade().is_none());
    }

    #[test]
    fn different_path_patches_stay_distinct_and_wire_accounting_is_unchanged() {
        let mut cache = HistoryCache::with_limits(16, usize::MAX);
        let all = json!({"hash":"full","short":"abc","patch":"rename from a\nrename to b"});
        let file = json!({"path":"b","patch":"+b\n","kind":"text"});
        let expected = serde_json::to_vec(&all).unwrap().len()
            + "fullabc".len()
            + serde_json::to_vec(&file).unwrap().len()
            + "fullabcb".len();
        let a = cache.insert_commit("abc", all);
        let b = cache.insert_diff("full", "b", file);
        assert_ne!(a.patch(), b.patch());
        assert_eq!(cache.retention.bytes, expected);
        let c = cache.insert_diff("not-related", "b2", json!({"patch":a.patch()}));
        assert!(!Arc::ptr_eq(
            a.text.as_ref().unwrap(),
            c.text.as_ref().unwrap()
        ));
    }

    #[test]
    fn diff_aliases_survive_commit_eviction() {
        let mut cache = HistoryCache::with_limits(2, usize::MAX);
        cache.insert_commit("first", commit("first-full", "first"));
        let diff = cache.insert_diff("first-full", "file", json!({"patch":"synthetic"}));
        cache.insert_commit("second", commit("second-full", "second"));
        assert!(cache.commit("first").is_none());
        assert!(Arc::ptr_eq(&diff, &cache.diff("first", "file").unwrap()));
        assert!(Arc::ptr_eq(
            &diff,
            &cache.diff("first-full", "file").unwrap()
        ));
    }

    #[test]
    fn counts_encoded_utf8_without_a_payload_clone_and_rejects_oversize() {
        let mut cache = HistoryCache::with_limits(2, 80);
        let value = cache.insert_commit("short", commit("full", "short"));
        assert_eq!(cache.retention.entries.len(), 1);
        let large = json!({"hash":"large", "short":"large", "patch":"x".repeat(100)});
        cache.insert_commit("large", large);
        assert!(cache.commit("large").is_none());
        assert!(Arc::ptr_eq(&value, &cache.commit("short").unwrap()));
        let mut counter = Counter(1);
        assert_eq!(counter.write(b"x").unwrap(), 1);
        assert!(counter.write(b"x").is_err());
    }
}
