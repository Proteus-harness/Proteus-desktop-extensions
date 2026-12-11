//! Decoded Git history pages and records, shared by state and presentation.

use proteus_extension::{Value, ValueExt};

/// Loaded pages of `/workspace/log`.
#[derive(Debug, Default)]
pub struct Log {
    pub entries: Vec<LogEntry>,
    pub more: bool,
    head: Option<String>,
    // An older or incomplete reply cannot prove that its offset still applies.
    unverified_branch_tail: bool,
}

/// The top-level log record has a fixed set of fields used by History and Graph.
#[derive(Debug)]
pub struct LogEntry {
    pub hash: Box<str>,
    pub short: Box<str>,
    pub author: Box<str>,
    pub email: Box<str>,
    summary: Box<str>,
    pub(super) parents: Parents,
    pub(super) refs: Vec<LogRef>,
    pub(super) time: Option<f64>,
}

/// Graph lanes read string IDs only. The HEAD check also needs to know
/// whether the raw list has any entries (including malformed entries).
#[derive(Debug)]
pub(super) enum Parents {
    Root,
    // Parent presence is sufficient for branch history and malformed graph rows.
    Present,
    Single(String),
    Merge(Vec<Value>),
}

impl Parents {
    fn from_values(mut values: Vec<Value>) -> Self {
        if values.is_empty() {
            return Self::Root;
        }
        values.retain(Value::is_string);
        match values.len() {
            0 => Self::Present,
            1 => {
                let Some(Value::String(name)) = values.pop() else {
                    unreachable!("retained only strings");
                };
                Self::Single(name)
            }
            _ => {
                // Reuse the array for wide merges. Only give up a mostly
                // empty allocation after filtering invalid entries.
                if values.len() < values.capacity() / 2 {
                    values.shrink_to_fit();
                }
                Self::Merge(values)
            }
        }
    }

    pub(super) fn has_any(&self) -> bool {
        !matches!(self, Self::Root)
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = &str> {
        let (single, merge) = match self {
            Self::Root | Self::Present => (None, &[][..]),
            Self::Single(name) => (Some(name.as_str()), &[][..]),
            Self::Merge(names) => (None, names.as_slice()),
        };
        single
            .into_iter()
            .chain(merge.iter().filter_map(Value::as_str))
    }
}

#[derive(Debug)]
pub(super) struct LogRef {
    pub(super) name: Box<str>,
    pub(super) kind: RefKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RefKind {
    Head,
    Branch,
    Tag,
    Other,
}

impl LogEntry {
    fn decode(mut entry: Value, graph: bool) -> Self {
        fn take(entry: &mut Value, key: &str) -> Value {
            entry.get_mut(key).map(Value::take).unwrap_or_default()
        }

        fn text(entry: &mut Value, key: &str) -> Box<str> {
            match take(entry, key) {
                Value::String(text) => text.into_boxed_str(),
                _ => Box::default(),
            }
        }

        fn list(entry: &mut Value, key: &str) -> Vec<Value> {
            match take(entry, key) {
                Value::Array(items) => items,
                _ => Vec::new(),
            }
        }

        Self {
            hash: text(&mut entry, "hash"),
            short: text(&mut entry, "short"),
            author: text(&mut entry, "author"),
            email: if graph {
                text(&mut entry, "email")
            } else {
                Box::default()
            },
            summary: text(&mut entry, "summary"),
            parents: if graph {
                Parents::from_values(list(&mut entry, "parents"))
            } else if entry.list("parents").is_empty() {
                Parents::Root
            } else {
                Parents::Present
            },
            refs: list(&mut entry, "refs")
                .into_iter()
                .filter(|chip| graph || chip.str("kind") == "tag")
                .map(|mut chip| LogRef {
                    kind: match chip.str("kind") {
                        "head" => RefKind::Head,
                        "branch" => RefKind::Branch,
                        "tag" => RefKind::Tag,
                        _ => RefKind::Other,
                    },
                    name: text(&mut chip, "name"),
                })
                .collect(),
            time: entry.f64("time"),
        }
    }
}

#[cfg(test)]
impl From<Value> for LogEntry {
    fn from(entry: Value) -> Self {
        Self::decode(entry, true)
    }
}

impl LogEntry {
    pub fn summary(&self) -> &str {
        summary_or_placeholder(&self.summary)
    }
}

impl Log {
    #[cfg(test)]
    pub(super) fn from_page(page: Value) -> Self {
        Self::decode_page(page, true)
    }

    // The branch panel preserves pages and offsets when closed, but never
    // draws lanes, searches email, or shows non-tag ref chips. The graph
    // loads its own all-refs pages, including their full identities.
    pub(super) fn decode_page(mut page: Value, graph: bool) -> Self {
        let more = page.bool("has_more");
        let head = match page.get_mut("head").map(Value::take) {
            Some(Value::String(oid))
                if matches!(oid.len(), 40 | 64)
                    && oid.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
            {
                Some(oid)
            }
            _ => None,
        };
        let entries = match page.get_mut("entries").map(Value::take) {
            Some(Value::Array(items)) => {
                let mut entries = Vec::with_capacity(items.len());
                entries.extend(items.into_iter().map(|row| LogEntry::decode(row, graph)));
                entries
            }
            _ => Vec::new(),
        };
        Self {
            entries,
            more,
            head,
            unverified_branch_tail: false,
        }
    }

    pub(super) fn can_page_branch(&self) -> bool {
        self.more && self.head.is_some() && !self.unverified_branch_tail
    }

    pub(super) fn append_page(&mut self, page: Self) {
        self.entries.extend(page.entries);
        self.more = page.more;
    }

    /// A page with a changed full HEAD belongs to a different offset space.
    /// Clear the ordinary log so its next render starts from page zero.
    pub(super) fn append_branch_page(slot: &mut Option<Self>, page: Self) {
        let log = slot.as_mut().expect("branch history was loaded");
        match (log.head.as_deref(), page.head.as_deref()) {
            (Some(current), Some(incoming)) if current == incoming => log.append_page(page),
            (Some(_), Some(_)) => *slot = None,
            _ => log.unverified_branch_tail = true,
        }
    }
}

/// Missing commit metadata is not a timestamp at the Unix epoch.
pub(super) fn commit_time(timestamp: Option<f64>) -> String {
    timestamp.map_or_else(|| "—".to_owned(), proteus_extension::local_time)
}

pub fn summary(entry: &Value) -> &str {
    summary_or_placeholder(entry.str("summary"))
}

fn summary_or_placeholder(summary: &str) -> &str {
    if summary.is_empty() {
        "(без описания)"
    } else {
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    fn page(head: Value, row: &str, more: bool) -> Log {
        Log::from_page(
            json!({"head":head, "entries":[{"hash":row,"summary":row}], "has_more":more}),
        )
    }

    #[test]
    fn branch_keeps_graph_independent_tag_order_and_raw_parent_presence() {
        for (parents, present) in [
            (json!([]), false),
            (json!(false), false),
            (json!([null]), true),
            (json!(["a", "b"]), true),
        ] {
            let row = json!({"hash":"abc","short":"a","author":"author","email":"find-in-graph",
                "summary":"original","time":9,"parents":parents,
                "refs":[{"kind":"head","name":"HEAD"},{"kind":"tag","name":"b"},{"kind":"tag","name":"a"},{"kind":"custom","name":"other"}]});
            let full = LogEntry::decode(row.clone(), true);
            let branch = LogEntry::decode(row, false);
            assert_eq!(&*full.email, "find-in-graph");
            assert_eq!(full.refs.len(), 4);
            assert_eq!(full.parents.has_any(), present);
            assert!(branch.email.is_empty() && branch.parents.ids().next().is_none());
            assert_eq!(branch.parents.has_any(), present);
            assert_eq!(
                (branch.hash, branch.short, branch.author, branch.time),
                (full.hash, full.short, full.author, full.time)
            );
            assert!(
                branch
                    .refs
                    .iter()
                    .map(|chip| chip.name.as_ref())
                    .eq(["b", "a"])
            );
        }
    }

    #[test]
    fn branch_pages_share_only_the_same_full_head() {
        let a = json!(format!("1234567{}", "a".repeat(57)));
        let b = json!(format!("1234567{}", "b".repeat(57)));
        let mut slot = Some(page(a.clone(), "first", true));
        let first = slot.as_ref().unwrap().entries[0].summary().as_ptr();
        assert!(slot.as_ref().unwrap().can_page_branch());
        Log::append_branch_page(&mut slot, page(a, "second", true));
        let log = slot.as_ref().unwrap();
        assert_eq!(log.entries.len(), 2);
        assert_eq!(log.entries[0].summary().as_ptr(), first);
        assert!(log.can_page_branch());
        Log::append_branch_page(&mut slot, page(b, "other-branch", false));
        assert!(
            slot.is_none(),
            "same short prefix does not make offsets compatible"
        );
    }

    #[test]
    fn unknown_head_keeps_the_confirmed_prefix_without_offering_more() {
        let old = Log::from_page(json!({"entries":[{"hash":"first"}],"has_more":true}));
        assert_eq!(old.entries.len(), 1);
        assert!(old.more);
        assert!(!old.can_page_branch());
        let a = json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        for bad in [Value::Null, json!("1234567"), json!(123)] {
            let mut slot = Some(page(a.clone(), "first", true));
            Log::append_branch_page(&mut slot, page(bad, "unconfirmed", false));
            let log = slot.as_ref().unwrap();
            assert_eq!(log.head.as_deref(), a.as_str());
            assert_eq!(log.entries.len(), 1);
            assert!(log.more, "retained prefix is visibly incomplete");
            assert!(!log.can_page_branch());
        }
    }
}
