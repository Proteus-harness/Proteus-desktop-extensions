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
    pub(super) fn reuse_mounted(
        &mut self,
        view: &str,
        matches: impl FnOnce(&str) -> bool,
    ) -> Option<Arc<Value>> {
        let lease = self.mounts.get(view)?.as_ptr();
        let position = self
            .entries
            .iter()
            .position(|entry| Rc::as_ptr(&entry.leases) == lease)?;
        if !matches(&self.entries[position].key) {
            return None;
        }
        // A regular hit promotes the same entry and leaves the lease intact.
        let entry = self.entries.remove(position)?;
        let root = Arc::clone(&entry.root);
        self.entries.push_back(entry);
        Some(root)
    }

    pub(super) fn resolve(
        &mut self,
        key: String,
        view: &str,
        render: impl FnOnce(String) -> Result<(String, Arc<Value>)>,
    ) -> Result<Arc<Value>> {
        let hit = self
            .entries
            .iter()
            .position(|entry| entry.key.as_ref() == key)
            .and_then(|position| self.entries.remove(position));
        if let Some(entry) = hit {
            let mount = Rc::downgrade(&entry.leases);
            if let Some(current) = self.mounts.get_mut(view) {
                if !Weak::ptr_eq(current, &mount) {
                    *current = mount;
                    self.prune();
                }
            } else {
                self.mounts.insert(view.into(), mount);
            }
            let root = Arc::clone(&entry.root);
            self.entries.push_back(entry);
            return Ok(root);
        }

        // Release the previous root before starting a fallible render.
        self.closed(view);
        let (key, root) = render(key)?;
        let mut counter =
            EncodedByteBudget::new(key.len(), usize::MAX, "cache byte count overflow");
        if serde_json::to_writer(&mut counter, root.as_ref()).is_err()
            || counter.bytes() > MAX_BYTES
        {
            self.mounts.insert(view.into(), Weak::new());
            return Ok(root);
        }
        let entry = Entry {
            key: key.into_boxed_str(),
            root: Arc::clone(&root),
            bytes: counter.bytes(),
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
        }
    }

    fn prune(&mut self) {
        // Only mounts may keep weak handles between operations.
        self.entries
            .retain(|entry| Rc::weak_count(&entry.leases) != 0);
    }
}

#[cfg(test)]
impl Cache {
    pub(super) fn insert(&mut self, key: String, view: &str, root: Arc<Value>) {
        self.resolve(key, view, |key| Ok((key, root))).unwrap();
    }

    pub(super) fn get(&mut self, key: &str, view: &str) -> Option<Arc<Value>> {
        self.resolve(key.to_owned(), view, |_| anyhow::bail!("test cache miss"))
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write as _;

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
    fn changed_source_or_theme_drops_the_previous_owner() {
        let mut cache = Cache::default();
        cache.insert("old-theme".into(), "view", Arc::new(json!("old")));
        assert!(cache.get("new-theme", "view").is_none());
        assert!(cache.entries.is_empty());
    }
}
