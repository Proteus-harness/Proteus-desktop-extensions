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
    fn from_values(parents: &[Value], graph: bool) -> Self {
        if parents.is_empty() {
            return Self::Root;
        }
        if !graph {
            return Self::Present;
        }
        let mut ids = parents
            .iter()
            .filter_map(Value::as_str)
            .map(Box::<str>::from);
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
    fn decode(entry: &Value, graph: bool) -> Self {
        let hash: Box<str> = entry.str("hash").into();
        let short = match entry.opt_str("short") {
            Some(label) if hash.starts_with(label) => ShortHash::Prefix(label.len()),
            label => ShortHash::Label(label.unwrap_or_default().into()),
        };
        let github_user_id = github_id(entry.str("email"));
        Self {
            hash,
            short,
            github_user_id,
            author: entry.str("author").into(),
            email: if graph {
                entry.str("email").into()
            } else {
                Box::default()
            },
            summary: entry.str("summary").into(),
            parents: Parents::from_values(entry.list("parents"), graph),
            refs: entry
                .list("refs")
                .iter()
                .filter(|chip| graph || chip.str("kind") == "tag")
                .map(|chip| LogRef {
                    kind: match chip.str("kind") {
                        "head" => RefKind::Head,
                        "branch" => RefKind::Branch,
                        "tag" => RefKind::Tag,
                        _ => RefKind::Other,
                    },
                    name: chip.str("name").into(),
                })
                .collect(),
            time: entry.f64("time"),
        }
    }
}

#[cfg(test)]
impl From<Value> for LogEntry {
    fn from(entry: Value) -> Self {
        Self::decode(&entry, true)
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

pub(super) fn short_prefix(hash: &str) -> &str {
    let boundary = hash.char_indices().nth(7);
    boundary.map_or(hash, |(end, _)| &hash[..end])
}

fn is_full_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn oid_matches(oid: &str, prefix: &str) -> bool {
    is_full_oid(oid)
        && oid
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

impl Log {
    #[cfg(test)]
    pub(super) fn from_page(page: Value) -> Self {
        Self::decode_page(&page, true)
    }

    // The branch panel preserves pages and offsets when closed, but never
    // draws lanes, searches email, or shows non-tag ref chips. The graph
    // loads its own all-refs pages, including their full identities.
    pub(super) fn decode_page(page: &Value, graph: bool) -> Self {
        let more = page.bool("has_more");
        let head = page
            .opt_str("head")
            .filter(|oid| is_full_oid(oid))
            .map(str::to_owned);
        let entries = page
            .list("entries")
            .iter()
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
            let full = LogEntry::decode(&row, true);
            let branch = LogEntry::decode(&row, false);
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
    fn short_labels_borrow_only_exact_prefixes_in_graph_and_branch() {
        for (label, prefix) in [
            ("abcdef012", true),
            ("ab", true),
            ("abcdef012λ", true),
            ("ABCDEF0", false),
            ("alias", false),
            ("abcdef012λ-extra", false),
        ] {
            let row = json!({"hash":"abcdef012λ", "short":label});
            for entry in [LogEntry::decode(&row, true), LogEntry::decode(&row, false)] {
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
