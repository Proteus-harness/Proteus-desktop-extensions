//! Bounded immutable history snapshots, shared by all views of one session.
//!
//! Sixteen records retain roughly eight neighbouring commits and their selected
//! file patches. The combined 8 MiB encoded-payload budget also bounds unusually
//! large commit messages/patches. This is a logical wire-byte budget, not RSS:
//! serde's tree and active view roots have their own allocations. Closing a
//! preview does not invalidate an immutable snapshot needed by a sibling view.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::Arc;

use proteus_extension::{Value, ValueExt};

const ENTRIES: usize = 16;
const BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Commit,
    Diff(String),
}

struct Entry {
    kind: Kind,
    /// One canonical record, regardless of which full/short alias read it.
    aliases: Vec<String>,
    value: Arc<Value>,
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

pub(crate) fn encoded_text_bytes(value: &str, limit: usize) -> Option<usize> {
    // UTF-8 bytes cannot shrink when JSON-escaped; surrounding quotes add two.
    if value.len().checked_add(2)? > limit {
        return None;
    }
    let mut counter = Counter(limit);
    serde_json::to_writer(&mut counter, value).ok()?;
    Some(limit - counter.0)
}

struct WorkingEntry {
    path: String,
    value: Rc<Value>,
    patch_bytes: Cell<Option<usize>>,
}

/// Mutable worktree snapshots have their own shared per-session retention
/// budget; immutable commit records cannot crowd them out (or vice versa).
#[derive(Default)]
pub(crate) struct WorkingCache {
    retention: Retention<WorkingEntry>,
}

impl WorkingCache {
    pub(crate) fn entry_limit(&self) -> usize {
        self.retention.entry_limit
    }

    pub(crate) fn get(&mut self, path: &str) -> Option<Rc<Value>> {
        self.retention
            .access(|entry| entry.path == path)
            .map(|entry| Rc::clone(&entry.value))
    }

    pub(crate) fn insert(&mut self, path: String, value: Rc<Value>) {
        // A refreshed worktree diff invalidates its previous value even when
        // the replacement is too large to keep.
        self.remove(&path);
        let Some(available) = self.retention.byte_limit.checked_sub(path.len()) else {
            return;
        };
        let Some(bytes) = encoded_bytes(&value, available) else {
            return;
        };
        let cost = path.len() + bytes;
        self.retention.insert(
            WorkingEntry {
                path,
                value,
                patch_bytes: Cell::new(None),
            },
            cost,
            None,
        );
    }

    pub(crate) fn encoded_patch_bytes(&self, diff: &Rc<Value>, limit: usize) -> Option<usize> {
        // A lookup or admission just made the response the newest entry. An
        // unretained response still uses the same bounded exact measurement.
        let saved = self.retention.entries.back().and_then(|record| {
            Rc::ptr_eq(&record.entry.value, diff).then_some(&record.entry.patch_bytes)
        });
        if let Some(bytes) = saved.and_then(Cell::get) {
            return (bytes <= limit).then_some(bytes);
        }
        let bytes = encoded_text_bytes(diff.str("patch"), limit)?;
        // A failed measurement could fit a different remaining budget later.
        if let Some(saved) = saved {
            saved.set(Some(bytes));
        }
        Some(bytes)
    }

    pub(crate) fn remove(&mut self, path: &str) {
        self.retention.retain(|entry| entry.path != path);
    }

    pub(crate) fn retain_revisions<'a>(&mut self, entries: impl IntoIterator<Item = &'a Value>) {
        if self.retention.entries.is_empty() {
            return;
        }
        let mut keep = vec![false; self.retention.entries.len()];
        {
            // Index only cached diffs, borrowing their keys and revision tokens.
            // No index proportional to the size of the incoming Git snapshot.
            let mut pending: HashMap<_, _> = self
                .retention
                .entries
                .iter()
                .enumerate()
                .filter_map(|(index, cached)| {
                    let entry = &cached.entry;
                    Some((
                        (entry.path.as_str(), entry.value.opt_str("revision")?),
                        index,
                    ))
                })
                .collect();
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

    fn get(&mut self, hash: &str, matches_kind: impl Fn(&Kind) -> bool) -> Option<Arc<Value>> {
        self.retention
            .access(|entry| {
                matches_kind(&entry.kind) && entry.aliases.iter().any(|alias| alias == hash)
            })
            .map(|entry| Arc::clone(&entry.value))
    }

    pub(crate) fn commit(&mut self, hash: &str) -> Option<Arc<Value>> {
        self.get(hash, |kind| matches!(kind, Kind::Commit))
    }

    pub(crate) fn diff(&mut self, hash: &str, path: &str) -> Option<Arc<Value>> {
        self.get(
            hash,
            |kind| matches!(kind, Kind::Diff(stored) if stored == path),
        )
    }

    fn insert(&mut self, kind: Kind, aliases: Vec<String>, value: Arc<Value>) {
        // Oversized values are still returned/rendered, but never cached or
        // allowed to evict useful small records.
        if aliases.is_empty() {
            return;
        }
        let path_cost = match &kind {
            Kind::Commit => 0,
            Kind::Diff(path) => path.len(),
        };
        let Some(available) = self
            .retention
            .byte_limit
            .checked_sub(path_cost)
            .and_then(|left| {
                aliases
                    .iter()
                    .try_fold(left, |left, alias| left.checked_sub(alias.len()))
            })
        else {
            return;
        };
        let Some(bytes) = encoded_bytes(value.as_ref(), available) else {
            return;
        };
        let bytes = self.retention.byte_limit - available + bytes;
        self.retention.insert(
            Entry {
                kind,
                aliases,
                value,
            },
            bytes,
            Some(|old, new| {
                old.kind == new.kind && new.aliases.iter().any(|alias| old.aliases.contains(alias))
            }),
        );
    }

    pub(crate) fn insert_commit(&mut self, requested: &str, value: Arc<Value>) {
        let mut aliases = Vec::new();
        for hash in [value.str("hash"), value.str("short"), requested] {
            if !hash.is_empty() && !aliases.iter().any(|alias| alias == hash) {
                aliases.push(hash.to_owned());
            }
        }
        self.insert(Kind::Commit, aliases, value);
    }

    pub(crate) fn insert_diff(&mut self, hash: &str, path: &str, value: Arc<Value>) {
        let aliases = self
            .retention
            .entries
            .iter()
            .map(|entry| &entry.entry)
            .find(|entry| {
                entry.kind == Kind::Commit && entry.aliases.iter().any(|alias| alias == hash)
            })
            .map(|entry| entry.aliases.clone())
            .unwrap_or_else(|| vec![hash.to_owned()]);
        self.insert(Kind::Diff(path.into()), aliases, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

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
        };
        working.insert("a".into(), Rc::new(value.clone()));
        assert!(working.contains_key("a"));
        working.insert("bb".into(), Rc::new(value));
        assert!(!working.contains_key("bb"));
        assert!(working.contains_key("a"));
    }

    #[test]
    fn measured_patch_bytes_follow_the_retained_diff_not_an_earlier_budget_or_payload() {
        let saved = |cache: &WorkingCache| cache.retention.entries.back()?.entry.patch_bytes.get();
        let mut cache = WorkingCache::default();
        let text = "+Ю\t\"\n";
        let size = serde_json::to_vec(text).unwrap().len();
        let original = Rc::new(json!({"patch":text,"revision":"original"}));
        cache.insert("one".into(), Rc::clone(&original));

        assert_eq!(cache.encoded_patch_bytes(&original, size - 1), None);
        assert_eq!(saved(&cache), None);
        assert_eq!(cache.encoded_patch_bytes(&original, size), Some(size));
        assert_eq!(saved(&cache), Some(size));
        assert_eq!(cache.encoded_patch_bytes(&original, size - 1), None);

        cache.insert(
            "one".into(),
            json!({"patch":"new","revision":"replacement"}).into(),
        );
        let replacement = cache.get("one").unwrap();
        assert_eq!(cache.encoded_patch_bytes(&original, size), Some(size));
        assert_eq!(saved(&cache), None);
        assert_eq!(cache.encoded_patch_bytes(&replacement, 5), Some(5));
        assert_eq!(cache.encoded_patch_bytes(&replacement, 4), None);
    }

    #[test]
    fn working_diffs_have_an_independent_lru_byte_budget() {
        let mut cache = WorkingCache::default();
        for n in 0..100 {
            cache.insert(
                n.to_string(),
                json!({"patch":"\n\\\"Ж".repeat(30_000), "revision":"r"}).into(),
            );
            assert!(cache.retention.bytes <= BYTES);
            assert!(cache.len() <= ENTRIES);
        }
        assert!(cache.get("0").is_none());
        assert!(cache.get("99").is_some());
        // Touching an entry promotes it; byte-heavy insertion evicts older ones.
        cache.insert("large".into(), json!({"patch":"x".repeat(BYTES)}).into());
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
            cache.insert(path.into(), json!({"revision": revision}).into());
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
                let revision = entry.value.opt_str("revision")?;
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
    }

    #[test]
    fn working_hits_share_the_value_and_discard_the_owner_on_invalidation() {
        let mut cache = WorkingCache::default();
        let value = Rc::new(json!({"patch":"кошка", "revision":"r"}));
        let weak = Rc::downgrade(&value);
        cache.insert("a".into(), value);
        let first = cache.get("a").unwrap();
        let second = cache.get("a").unwrap();
        assert!(Rc::ptr_eq(&first, &second));
        assert_eq!(Rc::strong_count(&first), 3);
        cache.remove("a");
        assert!(cache.get("a").is_none());
        assert_eq!(Rc::strong_count(&first), 2);
        drop((first, second));
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn oversized_replacement_invalidates_worktree_but_preserves_history() {
        let mut working = WorkingCache {
            retention: Retention::with_limits(2, 120),
        };
        let mut history = HistoryCache::with_limits(2, 120);
        working.insert("file".into(), json!({"patch": "small"}).into());
        working.insert("sibling".into(), json!({"patch": "small"}).into());
        history.insert_commit("short", commit("full", "short"));

        working.insert("file".into(), json!({"patch": "x".repeat(200)}).into());
        history.insert_commit(
            "short",
            json!({"hash": "full", "short": "short", "patch": "x".repeat(200)}).into(),
        );

        assert!(working.get("file").is_none());
        assert!(working.get("sibling").is_some());
        assert_eq!(history.commit("short").unwrap()["patch"], "synthetic");
        assert!(history.commit("full").is_some());
    }

    fn commit(hash: &str, short: &str) -> Arc<Value> {
        Arc::new(json!({"hash": hash, "short": short, "patch": "synthetic"}))
    }

    #[test]
    fn aliases_share_identity_and_evict_together() {
        let mut cache = HistoryCache::with_limits(2, usize::MAX);
        let first = commit("first-full", "first");
        cache.insert_commit("first", first.clone());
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
                Arc::new(json!({"patch":"synthetic\\\"\n☕"})),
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
        let bytes =
            serde_json::to_vec(first.as_ref()).unwrap().len() + "first-full".len() + "first".len();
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
    fn diff_aliases_survive_commit_eviction() {
        let mut cache = HistoryCache::with_limits(2, usize::MAX);
        cache.insert_commit("first", commit("first-full", "first"));
        let diff = Arc::new(json!({"patch":"synthetic"}));
        cache.insert_diff("first-full", "file", diff.clone());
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
        let value = commit("full", "short");
        let mut cache = HistoryCache::with_limits(2, 80);
        cache.insert_commit("short", value.clone());
        assert_eq!(cache.retention.entries.len(), 1);
        let large = Arc::new(json!({"hash":"large", "short":"large", "patch":"x".repeat(100)}));
        cache.insert_commit("large", large);
        assert!(cache.commit("large").is_none());
        assert!(Arc::ptr_eq(&value, &cache.commit("short").unwrap()));
        let mut counter = Counter(1);
        assert_eq!(counter.write(b"x").unwrap(), 1);
        assert!(counter.write(b"x").is_err());
    }
}
