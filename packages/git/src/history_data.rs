//! Decoded Git history pages and records, shared by state and presentation.

use std::borrow::Cow;
use std::sync::Arc;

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
    hash: Box<str>,
    short: ShortHash,
    pub author: Box<str>,
    pub email: Box<str>,
    pub github_user_id: Option<std::num::NonZeroU64>,
    summary: Box<str>,
    pub(super) parents: Parents,
    pub(super) refs: Box<[LogRef]>,
    pub(super) time: Option<f64>,
}

// Git chooses the abbreviation length. Reuse the immutable full hash
// only for an exact prefix, preserving any other label byte for byte.
#[derive(Debug)]
enum ShortHash {
    Prefix(usize),
    Label(Box<str>),
}

/// Graph lanes read string IDs only. The HEAD check also needs to know
/// whether the raw list has any entries (including malformed entries).
#[derive(Debug)]
pub(super) enum Parents {
    Root,
    // Parent presence is sufficient for branch history and malformed graph rows.
    Present,
    Single(Box<str>),
    Merge(Box<[Box<str>]>),
}

impl Parents {
    fn from_values(parents: Cow<'_, Value>, graph: bool) -> Self {
        if parents.as_array().is_none_or(Vec::is_empty) {
            return Self::Root;
        }
        if !graph {
            return Self::Present;
        }
        let mut ids = rows(parents).filter_map(text);
        let Some(first) = ids.next() else {
            return Self::Present;
        };
        let Some(second) = ids.next() else {
            return Self::Single(first);
        };
        Self::Merge([first, second].into_iter().chain(ids).collect())
    }

    pub(super) fn has_any(&self) -> bool {
        !matches!(self, Self::Root)
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = &str> {
        let names: &[Box<str>] = match self {
            Self::Root | Self::Present => &[],
            Self::Single(name) => std::slice::from_ref(name),
            Self::Merge(names) => names,
        };
        names.iter().map(AsRef::as_ref)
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

// The SDK may still own a cached page. Borrow only until projection; a
// one-owner page can instead donate the strings in its rows and ref chips.
fn field<'a>(row: &mut Cow<'a, Value>, key: &str) -> Cow<'a, Value> {
    match row {
        Cow::Borrowed(row) => Cow::Borrowed(row.at(key)),
        Cow::Owned(row) => Cow::Owned(row.get_mut(key).map(Value::take).unwrap_or_default()),
    }
}

fn rows(value: Cow<'_, Value>) -> impl Iterator<Item = Cow<'_, Value>> {
    let (borrowed, owned) = match value {
        Cow::Borrowed(Value::Array(items)) => (items.as_slice(), Vec::new()),
        Cow::Owned(Value::Array(items)) => (&[][..], items),
        _ => (&[][..], Vec::new()),
    };
    borrowed
        .iter()
        .map(Cow::Borrowed)
        .chain(owned.into_iter().map(Cow::Owned))
}

fn text(value: Cow<'_, Value>) -> Option<Box<str>> {
    match value {
        Cow::Borrowed(Value::String(text)) => Some(text.as_str().into()),
        Cow::Owned(Value::String(text)) => Some(text.into_boxed_str()),
        _ => None,
    }
}

/// Only GitHub's numbered noreply form provides a public account identifier.
/// Ordinary addresses and legacy names stay local. Never derive an image URL
/// from email text or submit a hash to a lookup service.
pub(super) fn github_id(email: &str) -> Option<std::num::NonZeroU64> {
    let (local, host) = email.split_once('@')?;
    if !host.eq_ignore_ascii_case("users.noreply.github.com") {
        return None;
    }
    let (number, login) = local.split_once('+')?;
    let login = login.strip_suffix("[bot]").unwrap_or(login);
    if number.starts_with('0')
        || !number.bytes().all(|b| b.is_ascii_digit())
        || login.is_empty()
        || login.len() > 39
        || login.starts_with('-')
        || login.ends_with('-')
        || login.contains("--")
        || !login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    number.parse().ok()
}

impl LogEntry {
    fn decode(mut entry: Cow<'_, Value>, graph: bool) -> Self {
        let hash = text(field(&mut entry, "hash")).unwrap_or_default();
        let short = field(&mut entry, "short");
        let short = match short.as_str() {
            Some(label) if hash.starts_with(label) => ShortHash::Prefix(label.len()),
            _ => ShortHash::Label(text(short).unwrap_or_default()),
        };
        let github_user_id = github_id(entry.str("email"));
        Self {
            hash,
            short,
            github_user_id,
            author: text(field(&mut entry, "author")).unwrap_or_default(),
            email: if graph {
                text(field(&mut entry, "email")).unwrap_or_default()
            } else {
                Box::default()
            },
            summary: text(field(&mut entry, "summary")).unwrap_or_default(),
            parents: Parents::from_values(field(&mut entry, "parents"), graph),
            refs: rows(field(&mut entry, "refs"))
                .filter(|chip| graph || chip.str("kind") == "tag")
                .map(|mut chip| LogRef {
                    kind: match chip.str("kind") {
                        "head" => RefKind::Head,
                        "branch" => RefKind::Branch,
                        "tag" => RefKind::Tag,
                        _ => RefKind::Other,
                    },
                    name: text(field(&mut chip, "name")).unwrap_or_default(),
                })
                .collect(),
            time: entry.f64("time"),
        }
    }
}

#[cfg(test)]
impl From<Value> for LogEntry {
    fn from(entry: Value) -> Self {
        Self::decode(Cow::Owned(entry), true)
    }
}

impl LogEntry {
    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn short(&self) -> &str {
        match &self.short {
            ShortHash::Prefix(end) => &self.hash[..*end],
            ShortHash::Label(label) => label,
        }
    }

    pub fn summary(&self) -> &str {
        summary_or_placeholder(&self.summary)
    }
}

impl Log {
    #[cfg(test)]
    pub(super) fn from_page(page: Value) -> Self {
        Self::decode_page(Arc::new(page), true)
    }

    // The branch panel preserves pages and offsets when closed, but never
    // draws lanes, searches email, or shows non-tag ref chips. The graph
    // loads its own all-refs pages, including their full identities.
    pub(super) fn decode_page(mut page: Arc<Value>, graph: bool) -> Self {
        let mut page = match Arc::get_mut(&mut page) {
            Some(owned) => Cow::Owned(owned.take()),
            None => Cow::Borrowed(page.as_ref()),
        };
        let more = page.bool("has_more");
        let valid =
            |oid: &str| matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit());
        let head = match field(&mut page, "head") {
            Cow::Owned(Value::String(oid)) if valid(&oid) => Some(oid),
            Cow::Borrowed(Value::String(oid)) if valid(oid) => Some(oid.clone()),
            _ => None,
        };
        let entries = rows(field(&mut page, "entries"))
            .map(|entry| LogEntry::decode(entry, graph))
            .collect();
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
            let full = LogEntry::decode(Cow::Owned(row.clone()), true);
            let branch = LogEntry::decode(Cow::Owned(row), false);
            assert_eq!(&*full.email, "find-in-graph");
            assert_eq!(full.refs.len(), 4);
            assert_eq!(full.parents.has_any(), present);
            assert!(branch.email.is_empty() && branch.parents.ids().next().is_none());
            assert_eq!(branch.parents.has_any(), present);
            assert_eq!(
                (branch.hash(), branch.short(), &branch.author, branch.time),
                (full.hash(), full.short(), &full.author, full.time)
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
    fn short_labels_borrow_only_exact_prefixes_on_shared_and_owned_pages() {
        for (label, prefix) in [
            ("abcdef012", true),
            ("ab", true),
            ("abcdef012λ", true),
            ("ABCDEF0", false),
            ("alias", false),
            ("abcdef012λ-extra", false),
        ] {
            let row = json!({"hash":"abcdef012λ", "short":label});
            for entry in [
                LogEntry::decode(Cow::Borrowed(&row), true),
                LogEntry::decode(Cow::Owned(row.clone()), false),
            ] {
                assert_eq!(entry.short(), label);
                assert_eq!(entry.hash().as_ptr() == entry.short().as_ptr(), prefix);
            }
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
