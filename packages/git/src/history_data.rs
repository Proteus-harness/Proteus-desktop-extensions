//! Decoded Git history pages and records, shared by state and presentation.

use proteus_extension::{Value, ValueExt};

/// Loaded pages of `/workspace/log`.
#[derive(Debug, Default)]
pub struct Log {
    pub entries: Vec<LogEntry>,
    pub more: bool,
}

/// The top-level log record has a fixed set of fields used by History and Graph.
#[derive(Debug)]
pub struct LogEntry {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub email: String,
    summary: String,
    pub(super) parents: Parents,
    pub(super) refs: Vec<LogRef>,
    pub(super) time: Option<f64>,
}

/// Graph lanes read string IDs only. The HEAD check also needs to know
/// whether the raw list has any entries (including malformed entries).
#[derive(Debug)]
pub(super) enum Parents {
    Root,
    NonString,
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
            0 => Self::NonString,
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
            Self::Root | Self::NonString => (None, &[][..]),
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
    pub(super) name: String,
    pub(super) kind: RefKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RefKind {
    Head,
    Branch,
    Tag,
    Other,
}

impl From<Value> for LogEntry {
    fn from(mut entry: Value) -> Self {
        fn take(entry: &mut Value, key: &str) -> Value {
            entry.get_mut(key).map(Value::take).unwrap_or_default()
        }

        fn text(entry: &mut Value, key: &str) -> String {
            match take(entry, key) {
                Value::String(text) => text,
                _ => String::new(),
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
            email: text(&mut entry, "email"),
            summary: text(&mut entry, "summary"),
            parents: Parents::from_values(list(&mut entry, "parents")),
            refs: list(&mut entry, "refs")
                .into_iter()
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

impl LogEntry {
    pub fn summary(&self) -> &str {
        summary_or_placeholder(&self.summary)
    }
}

impl Log {
    pub(super) fn from_page(mut page: Value) -> Self {
        let more = page.bool("has_more");
        let entries = match page.get_mut("entries").map(Value::take) {
            Some(Value::Array(items)) => {
                let mut entries = Vec::with_capacity(items.len());
                entries.extend(items.into_iter().map(LogEntry::from));
                entries
            }
            _ => Vec::new(),
        };
        Self { entries, more }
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
