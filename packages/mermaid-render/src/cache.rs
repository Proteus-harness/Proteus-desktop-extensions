use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use anyhow::Result;
use serde_json::Value;

#[path = "../../../support/encoded_byte_budget.rs"]
mod encoded_byte_budget;

use encoded_byte_budget::EncodedByteBudget;

const MAX_ENTRIES: usize = 8;
const MAX_BYTES: usize = 4 * 1024 * 1024;

struct Entry {
    key: Box<str>,
    source_len: Option<usize>,
    root: Arc<Value>,
    bytes: usize,
    leases: Rc<()>,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: VecDeque<Entry>,
    // Only weak leases are mounted. Eviction releases the SVG and key without
    // moving any views; expired and empty mounts still keep the worker alive.
    mounts: HashMap<Box<str>, Weak<()>>,
}

impl Cache {
    pub(super) fn reuse_request(
        &mut self,
        view: &str,
        source_len: usize,
        matches: impl Fn(&str) -> bool,
    ) -> Option<Arc<Value>> {
        let lease = self.mounts.get(view).map(Weak::as_ptr);
        let preferred = if self.entries.len() == 1 {
            Some(0)
        } else {
            self.entries
                .iter()
                .position(|entry| Some(Rc::as_ptr(&entry.leases)) == lease)
        };
        let position = if let Some(position) = preferred
            && matches(&self.entries[position].key)
        {
            position
        } else {
            // A new pane can reuse another live diagram's exact request
            // without allocating it. Length is only a cheap candidate filter.
            // On ambiguous lengths keep the single owned serialization rather
            // than streaming the same long request into several comparisons.
            let mut candidates = self.entries.iter().enumerate().filter(|(position, entry)| {
                Some(*position) != preferred && entry.source_len == Some(source_len)
            });
            let (position, entry) = candidates.next()?;
            if candidates.next().is_some() || !matches(&entry.key) {
                return None;
            }
            position
        };
        self.mount(position, view)
    }

    fn mount(&mut self, position: usize, view: &str) -> Option<Arc<Value>> {
        let entry = self.entries.remove(position)?;
        if let Some(current) = self.mounts.get_mut(view) {
            if current.as_ptr() != Rc::as_ptr(&entry.leases) {
                *current = Rc::downgrade(&entry.leases);
                self.prune();
            }
        } else {
            self.mounts.insert(view.into(), Rc::downgrade(&entry.leases));
        }
        let root = Arc::clone(&entry.root);
        self.entries.push_back(entry);
        Some(root)
    }

    pub(super) fn resolve(
        &mut self,
        key: String,
        view: &str,
        source_len: Option<usize>,
        render: impl FnOnce(String) -> Result<(String, Arc<Value>)>,
    ) -> Result<Arc<Value>> {
        if let Some(position) = self
            .entries
            .iter()
            .position(|entry| entry.key.as_ref() == key)
            && let Some(root) = self.mount(position, view)
        {
            return Ok(root);
        }

        // Release the previous root before starting a fallible render.
        self.closed(view);
        let (key, root) = render(key)?;
        let Some(bytes) = entry_bytes(key.len(), root.as_ref()) else {
            self.mounts.insert(view.into(), Weak::new());
            return Ok(root);
        };
        let entry = Entry {
            key: key.into_boxed_str(),
            source_len,
            root: Arc::clone(&root),
            bytes,
            leases: Rc::new(()),
        };
        self.mounts
            .insert(view.into(), Rc::downgrade(&entry.leases));
        self.entries.push_back(entry);
        let mut retained_bytes = self.entries.iter().map(|entry| entry.bytes).sum::<usize>();
        while self.entries.len() > MAX_ENTRIES || retained_bytes > MAX_BYTES {
            let evicted = self
                .entries
                .pop_front()
                .expect("over-budget cache is nonempty");
            retained_bytes -= evicted.bytes;
        }
        Ok(root)
    }

    pub fn has_views(&self) -> bool {
        !self.mounts.is_empty()
    }

    pub fn closed(&mut self, view: &str) {
        if self.mounts.remove(view).is_some() {
            self.prune();
            let live = self.mounts.len();
            // One long-lived diagram should not pin the table from all
            // the adjacent panes a history window once mounted. Leave
            // space for ordinary churn and shrink only geometrically.
            // The renderer drops the whole cache when the last pane closes.
            if live > 0 && self.mounts.capacity() > live.saturating_mul(4).max(28) {
                self.mounts.shrink_to(live.saturating_mul(2).max(16));
            }
        }
    }

    fn prune(&mut self) {
        // Only mounts may keep weak handles between operations.
        self.entries
            .retain(|entry| Rc::weak_count(&entry.leases) != 0);
    }
}

fn entry_bytes(key_len: usize, root: &impl serde::Serialize) -> Option<usize> {
    // Stop the accounting walk once this rendered result cannot be retained.
    // The caller still delivers the result to the current view.
    let mut counter = EncodedByteBudget::new(0, MAX_BYTES, "render exceeds cache budget");
    counter.charge(key_len).ok()?;
    serde_json::to_writer(&mut counter, root).ok()?;
    Some(counter.bytes())
}

#[cfg(test)]
impl Cache {
    pub(super) fn insert(&mut self, key: String, view: &str, root: Arc<Value>) {
        self.resolve(key, view, None, |key| Ok((key, root))).unwrap();
    }

    pub(super) fn get(&mut self, key: &str, view: &str) -> Option<Arc<Value>> {
        self.resolve(key.to_owned(), view, None, |_| anyhow::bail!("test cache miss"))
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write as _;

    #[test]
    fn cache_accounting_stops_before_the_tail_of_a_large_render() {
        use serde::ser::{Serialize, SerializeSeq, Serializer};
        use std::cell::Cell;

        struct Render<'a> {
            text: &'a str,
            tail_visits: Cell<usize>,
        }
        impl Serialize for Render<'_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut seq = serializer.serialize_seq(Some(5))?;
                seq.serialize_element(self.text)?;
                for _ in 0..4 {
                    self.tail_visits.set(self.tail_visits.get() + 1);
                    seq.serialize_element(&"tail")?;
                }
                seq.end()
            }
        }

        let text = "x".repeat(MAX_BYTES);
        let root = Render {
            text: &text,
            tail_visits: Cell::new(0),
        };
        assert_eq!(entry_bytes(1, &root), None);
        assert_eq!(root.tail_visits.get(), 0);
    }

    #[test]
    fn byte_accounting_matches_compact_json_for_escaped_and_utf8_values() {
        for root in [
            Value::Null,
            json!(true),
            json!(i64::MIN),
            json!(u64::MAX),
            json!(-0.125),
            json!(""),
            json!("Кириллица 😀 \"\\\n\r\t\u{0000}\u{001f}"),
            json!({"quote\"\\\n": ["😀", null, false, 1.5, {"nested": "\u{0008}"}]}),
        ] {
            let key = "ключ\n";
            let expected = key.len() + root.to_string().len();
            let mut cache = Cache::default();
            cache.insert(key.into(), "view", Arc::new(root.clone()));
            assert_eq!(cache.entries.len(), 1);
            assert_eq!(cache.entries[0].bytes, expected);
            assert_eq!(*cache.entries[0].root, root);
        }
    }

    #[test]
    fn byte_limit_accepts_exact_fit_and_rejects_one_extra_byte() {
        for payload_bytes in [MAX_BYTES - 4, MAX_BYTES - 3, MAX_BYTES - 2] {
            let mut cache = Cache::default();
            // One key byte and two JSON quote bytes count against the quota.
            cache.insert(
                "k".into(),
                "view",
                Arc::new(json!("x".repeat(payload_bytes))),
            );
            if payload_bytes + 3 <= MAX_BYTES {
                assert_eq!(cache.entries.len(), 1);
                assert_eq!(cache.entries[0].bytes, payload_bytes + 3);
            } else {
                assert!(cache.entries.is_empty());
            }
        }
    }

    #[test]
    fn eviction_counts_json_escape_bytes_not_unescaped_text() {
        let mut cache = Cache::default();
        cache.insert(
            "old".into(),
            "first",
            Arc::new(json!("x".repeat(MAX_BYTES / 2))),
        );
        let escaped = json!("\u{0000}".repeat(MAX_BYTES / 12));
        let expected = "new".len() + escaped.to_string().len();
        cache.insert("new".into(), "second", Arc::new(escaped));
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.entries[0].key.as_ref(), "new");
        assert_eq!(cache.entries[0].bytes, expected);
    }

    #[test]
    fn rejected_replacement_releases_only_the_replacing_owner() {
        let mut cache = Cache::default();
        cache.insert("old".into(), "first", Arc::new(json!("old")));
        assert!(cache.get("old", "second").is_some());
        cache.insert(
            "new".into(),
            "first",
            Arc::new(json!("x".repeat(MAX_BYTES))),
        );
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.entries[0].key.as_ref(), "old");
        assert_eq!(Rc::weak_count(&cache.entries[0].leases), 1);
        assert!(Weak::ptr_eq(
            &cache.mounts["second"],
            &Rc::downgrade(&cache.entries[0].leases)
        ));
        cache.closed("second");
        assert!(cache.entries.is_empty());
        assert!(cache.has_views(), "oversized root is still mounted");
        cache.closed("first");
        assert!(!cache.has_views());
    }

    #[test]
    fn counter_propagates_overflow_without_wrapping_or_partial_accounting() {
        let mut counter =
            EncodedByteBudget::new(usize::MAX - 1, usize::MAX, "cache byte count overflow");
        assert_eq!(counter.write(b"x").unwrap(), 1);
        assert_eq!(counter.bytes(), usize::MAX);
        assert_eq!(
            counter.write(b"x").unwrap_err().to_string(),
            "cache byte count overflow"
        );
        assert!(serde_json::to_writer(&mut counter, &Value::Null).is_err());
        assert_eq!(counter.bytes(), usize::MAX);
        assert_eq!(counter.write(b"").unwrap(), 0);
        assert!(counter.flush().is_ok());
    }

    #[test]
    fn shared_cache_releases_closed_views_and_stays_bounded() {
        let mut cache = Cache::default();
        let root = Arc::new(json!({"svg":"original"}));
        cache.insert("same".into(), "first", Arc::clone(&root));
        assert!(Arc::ptr_eq(&cache.get("same", "second").unwrap(), &root));
        cache.closed("first");
        assert!(cache.get("same", "second").is_some());
        cache.closed("second");
        assert!(cache.entries.is_empty());
        for index in 0..20 {
            cache.insert(
                index.to_string(),
                &format!("v{index}"),
                Arc::new(json!("x".repeat(700_000))),
            );
        }
        assert!(cache.entries.len() <= MAX_ENTRIES);
        assert!(cache.entries.iter().map(|entry| entry.bytes).sum::<usize>() <= MAX_BYTES);
        assert!(cache.get("0", "old").is_none());
        assert!(cache.get("19", "latest").is_some());
    }

    #[test]
    fn hit_promotes_the_root_and_releases_only_the_views_old_claim() {
        let mut cache = Cache::default();
        let shared = Arc::new(json!("shared"));
        cache.insert("shared".into(), "left", Arc::clone(&shared));
        cache.insert("old".into(), "moving", Arc::new(json!("old")));
        cache.insert("unrelated".into(), "right", Arc::new(json!("unrelated")));

        for _ in 0..2 {
            assert!(Arc::ptr_eq(
                &cache.get("shared", "moving").unwrap(),
                &shared
            ));
            assert_eq!(
                cache
                    .entries
                    .iter()
                    .map(|entry| entry.key.as_ref())
                    .collect::<Vec<_>>(),
                ["unrelated", "shared"]
            );
        }
        cache.closed("moving");
        assert!(Arc::ptr_eq(&cache.get("shared", "left").unwrap(), &shared));
        cache.closed("left");
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.entries[0].key.as_ref(), "unrelated");
    }

    #[test]
    fn closing_many_diagram_panes_reclaims_the_shared_lease_table() {
        let mut cache = Cache::default();
        let kept = Arc::new(json!({"svg":"still open"}));
        cache.insert("same".into(), "remaining", Arc::clone(&kept));
        for n in 0..4096 {
            let view = format!("diagram-{n}");
            let attached = cache.get("same", &view).unwrap();
            assert!(Arc::ptr_eq(&attached, &kept));
        }
        let high = cache.mounts.capacity();
        assert!(high >= 4096);
        for n in 0..4096 {
            cache.closed(&format!("diagram-{n}"));
        }
        assert_eq!(cache.mounts.len(), 1);
        let low = cache.mounts.capacity();
        assert!(low <= 28, "closed panes left capacity {low} after {high}");
        assert!(Arc::ptr_eq(&cache.get("same", "remaining").unwrap(), &kept));
        cache.closed("remaining");
        assert!(cache.entries.is_empty());
        assert!(cache.mounts.capacity() <= 28);
        eprintln!("Mermaid lease storage {high} -> {low} slots with one surviving view");
    }

    #[test]
    fn changed_source_or_theme_drops_the_previous_owner() {
        let mut cache = Cache::default();
        cache.insert("old-theme".into(), "view", Arc::new(json!("old")));
        assert!(cache.get("new-theme", "view").is_none());
        assert!(cache.entries.is_empty());
    }
}
