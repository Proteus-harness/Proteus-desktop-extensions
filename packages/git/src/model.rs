// Адаптировано из Zed: crates/git_ui/src/git_panel.rs
//! What the panel knows about `/workspace/changes`: sections, counts, the
//! commit message suggestion and the state of the commit and remote buttons.

use proteus_extension::{Value, ValueExt};

const DIFF: &str = " · diff";
const CHANGES: &str = "Все изменения";
const COMMIT: &str = "Коммит ";
const GRAPH: &str = "Граф коммитов";

/// Arguments double as tab titles (`document.label` is `{filename}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Document<'a> {
    Diff(&'a str),
    Changes,
    Commit(&'a str),
    Graph,
}

impl<'a> Document<'a> {
    pub fn parse(argument: &'a str) -> Self {
        if let Some(path) = argument.strip_suffix(DIFF) {
            return Self::Diff(path);
        }
        if let Some(hash) = argument.strip_prefix(COMMIT)
            && (4..=64).contains(&hash.len())
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Self::Commit(hash);
        }
        match argument {
            CHANGES => Self::Changes,
            GRAPH => Self::Graph,
            path => Self::Diff(path),
        }
    }

    pub fn commit_argument(short: &str) -> String {
        format!("{COMMIT}{short}")
    }

    pub fn argument(&self) -> String {
        match self {
            Self::Diff(path) => format!("{path}{DIFF}"),
            Self::Changes => CHANGES.to_owned(),
            Self::Commit(hash) => Self::commit_argument(hash),
            Self::Graph => GRAPH.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Group {
    /// Конфликты / Отслеживаемые / Новые.
    #[default]
    Status,
    /// Конфликты / В индексе / Не в индексе.
    Staging,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Conflicts,
    Tracked,
    New,
    Staged,
    Unstaged,
}

impl Section {
    pub const ALL: [Section; 5] = [
        Self::Conflicts,
        Self::Tracked,
        Self::New,
        Self::Staged,
        Self::Unstaged,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Conflicts => "conflicts",
            Self::Tracked => "tracked",
            Self::New => "new",
            Self::Staged => "staged",
            Self::Unstaged => "unstaged",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|section| section.key() == key)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Conflicts => "Conflicts",
            Self::Tracked => "Tracked",
            Self::New => "Новые",
            Self::Staged => "Staged",
            Self::Unstaged => "Unstaged",
        }
    }
}

/// A partial file occurs twice in the staging tree; its row, not the
/// whole-file status, determines what its checkbox shows and toggles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FileRow {
    File,
    Staged,
    Unstaged,
}

impl FileRow {
    pub(super) fn in_section(section: Section) -> Self {
        match section {
            Section::Staged => Self::Staged,
            Section::Unstaged => Self::Unstaged,
            _ => Self::File,
        }
    }

    pub(super) fn parse(identity: &str) -> (Self, &str) {
        match identity.split_once(':') {
            Some(("staged", path)) => (Self::Staged, path),
            Some(("unstaged", path)) => (Self::Unstaged, path),
            Some(("file", path)) => (Self::File, path),
            _ => (Self::File, identity),
        }
    }

    pub(super) fn id(self, path: &str) -> String {
        let prefix = match self {
            Self::File => "file",
            Self::Staged => "staged",
            Self::Unstaged => "unstaged",
        };
        format!("{prefix}:{path}")
    }

    pub(super) fn staging(self, file: impl FnOnce() -> Staging) -> Staging {
        match self {
            Self::Staged => Staging::Staged,
            Self::Unstaged => Staging::Unstaged,
            Self::File => file(),
        }
    }
}

/// How much of a file is in the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Staging {
    Unstaged,
    Partial,
    Staged,
}

pub fn staging(entry: &Value) -> Staging {
    staging_flags(entry.at("staged").truthy(), entry.at("unstaged").truthy())
}

fn staging_flags(staged: bool, unstaged: bool) -> Staging {
    match (staged, unstaged) {
        (true, false) => Staging::Staged,
        (true, true) => Staging::Partial,
        _ => Staging::Unstaged,
    }
}

pub fn conflict(entry: &Value) -> bool {
    entry.str("status") == "conflict"
}

/// A new file: untracked or added to the index.
pub fn created(entry: &Value) -> bool {
    created_status(entry.str("status"))
}

fn created_status(status: &str) -> bool {
    matches!(status, "untracked" | "added")
}

pub fn untracked(entry: &Value) -> bool {
    entry.str("status") == "untracked" && !entry.at("staged").truthy()
}

/// Git omits both line statistics for e.g. a binary; a partial pair is not a total.
pub(super) fn line_counts(file: &Value) -> Option<(u64, u64)> {
    Some((file.at("added").as_u64()?, file.at("deleted").as_u64()?))
}

pub fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Folder of a path, empty at the top.
pub fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |index| &path[..index])
}

impl Group {
    fn section_order(self) -> [Section; 3] {
        match self {
            Self::Status => [Section::Conflicts, Section::Tracked, Section::New],
            Self::Staging => [Section::Conflicts, Section::Staged, Section::Unstaged],
        }
    }

    /// Membership in the corresponding slots of section_order.
    fn membership(self, entry: &Value) -> [bool; 3] {
        self.membership_for(entry.str("status"), || {
            (entry.at("staged").truthy(), entry.at("unstaged").truthy())
        })
    }

    fn membership_for(self, status: &str, flags: impl FnOnce() -> (bool, bool)) -> [bool; 3] {
        if status == "conflict" {
            return [true, false, false];
        }
        match self {
            Self::Status => {
                let new = created_status(status);
                [false, !new, new]
            }
            Self::Staging => {
                let (staged, unstaged) = flags();
                [false, staged, unstaged]
            }
        }
    }
}

/// A heading keeps its counts and check state even when its rows are hidden.
pub struct SectionRows<'a> {
    pub section: Section,
    pub open: bool,
    pub count: usize,
    pub checked: Staging,
    pub items: Vec<&'a Value>,
}

/// Sections with their visible files in display order. A partially staged
/// file belongs to both staging sections, whether or not either is open.
pub fn panel_sections(
    entries: &[Value],
    group: Group,
    is_open: impl Fn(Section) -> bool,
) -> (
    Counts,
    Option<&Value>,
    impl Iterator<Item = SectionRows<'_>>,
) {
    let mut buckets = group.section_order().map(|section| SectionRows {
        section,
        open: is_open(section),
        count: 0,
        checked: if section == Section::Staged {
            Staging::Staged
        } else {
            Staging::Unstaged
        },
        items: Vec::new(),
    });
    // The panel controls and tree use the same decoded row flags.
    let (counts, candidate) = Counts::scan_with(entries, |entry, status, staged, unstaged| {
        for (bucket, member) in buckets
            .iter_mut()
            .zip(group.membership_for(status, || (staged, unstaged)))
        {
            if !member {
                continue;
            }
            if !matches!(bucket.section, Section::Staged | Section::Unstaged)
                && bucket.checked != Staging::Partial
            {
                let next = staging_flags(staged, unstaged);
                if bucket.count == 0 {
                    bucket.checked = next;
                } else if bucket.checked != next {
                    bucket.checked = Staging::Partial;
                }
            }
            bucket.count += 1;
            if bucket.open {
                bucket.items.push(entry);
            }
        }
    });
    (
        counts,
        candidate,
        buckets.into_iter().filter(|bucket| bucket.count != 0),
    )
}

#[cfg(test)]
fn sections(
    entries: &[Value],
    group: Group,
    is_open: impl Fn(Section) -> bool,
) -> impl Iterator<Item = SectionRows<'_>> {
    panel_sections(entries, group, is_open).2
}

/// An action on one header does not need the unrelated sections.
fn section_items(
    entries: &[Value],
    group: Group,
    section: Section,
) -> impl Iterator<Item = &Value> + Clone {
    group
        .section_order()
        .into_iter()
        .position(|key| key == section)
        .into_iter()
        .flat_map(move |index| {
            entries
                .iter()
                .filter(move |entry| group.membership(entry)[index])
        })
}

/// Keep only the output paths. Fixed staging headers already determine the
/// direction; a mixed header needs only the first not-fully-staged member.
pub fn section_paths(entries: &[Value], group: Group, section: Section) -> (bool, Vec<&str>) {
    let items = section_items(entries, group, section);
    let unstage = match section {
        Section::Staged => true,
        Section::Unstaged => false,
        _ => items.clone().all(|entry| staging(entry) == Staging::Staged),
    };
    let field = if unstage { "staged" } else { "unstaged" };
    let paths = items
        .filter(|entry| entry.at(field).truthy())
        .map(|entry| entry.str("path"))
        .collect();
    (unstage, paths)
}

/// How much of a section is in the index, for its header checkbox: a
/// partially staged file makes the section partial.
#[cfg(test)]
fn section_staging(section: Section, items: &[&Value]) -> Staging {
    let (full, some) = match section {
        Section::Staged => (true, true),
        Section::Unstaged => (false, false),
        _ => (
            items.iter().all(|entry| staging(entry) == Staging::Staged),
            items
                .iter()
                .any(|entry| staging(entry) != Staging::Unstaged),
        ),
    };
    match (full, some) {
        (true, _) => Staging::Staged,
        (false, true) => Staging::Partial,
        _ => Staging::Unstaged,
    }
}

/// Counts behind the panel's buttons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub total: usize,
    pub staged: usize,
    pub unstaged: usize,
    pub tracked: usize,
    pub staged_tracked: usize,
    pub untracked: usize,
    pub unstaged_conflicts: usize,
}

impl Counts {
    /// Collect counts and find the sole file eligible for a suggested message.
    pub fn scan(entries: &[Value]) -> (Self, Option<&Value>) {
        Self::scan_with(entries, |_, _, _, _| {})
    }

    fn scan_with<'a>(
        entries: &'a [Value],
        mut visit: impl FnMut(&'a Value, &'a str, bool, bool),
    ) -> (Self, Option<&'a Value>) {
        let mut counts = Self {
            total: entries.len(),
            ..Self::default()
        };
        let mut staged_entry = None;
        let mut tracked_entry = None;
        let mut has_conflict = false;
        for entry in entries {
            let status = entry.str("status");
            let staged = entry.at("staged").truthy();
            let unstaged = entry.at("unstaged").truthy();
            if staged {
                counts.staged += 1;
                staged_entry = Some(entry);
            }
            counts.unstaged += usize::from(unstaged);
            if status == "conflict" {
                has_conflict = true;
                counts.unstaged_conflicts += usize::from(unstaged);
            } else if !created_status(status) {
                counts.tracked += 1;
                counts.staged_tracked += usize::from(staged);
                tracked_entry = Some(entry);
            }
            counts.untracked += usize::from(status == "untracked" && !staged);
            visit(entry, status, staged, unstaged);
        }
        let candidate = match (has_conflict, counts.staged, counts.tracked) {
            (false, 1, _) => staged_entry,
            (false, 0, 1) => tracked_entry,
            _ => None,
        };
        (counts, candidate)
    }
}

/// Zed's message for a commit of one file: «Обновить a.rs», «Создать …», «Удалить …».
pub fn suggestion(candidate: Option<&Value>) -> Option<String> {
    let entry = candidate?;
    let verb = match entry.str("status") {
        "deleted" => "Удалить",
        "added" | "untracked" => "Создать",
        "modified" | "renamed" => "Обновить",
        _ => return None,
    };
    Some(format!("{verb} {}", name(entry.str("path"))))
}

/// The message a commit uses: the typed text or, when nothing is typed, the suggestion.
fn message<'a>(typed: &'a str, suggestion: Option<&'a str>) -> Option<&'a str> {
    if !typed.trim().is_empty() {
        Some(typed)
    } else if typed.is_empty() {
        suggestion
    } else {
        None
    }
}

/// Height of the commit editor in lines, Zed's `MAX_PANEL_EDITOR_LINES`.
pub const EDITOR_LINES: usize = 6;

#[derive(Debug, PartialEq, Eq)]
pub struct CommitButton<'a> {
    pub label: &'static str,
    /// Text submitted by an enabled button, or the reason it is disabled.
    pub message: Result<&'a str, &'static str>,
    /// Stage tracked changes first: nothing is in the index.
    pub all_tracked: bool,
}

pub fn commit_button<'a>(
    counts: Counts,
    amend: bool,
    typed: &'a str,
    suggestion: Option<&'a str>,
) -> CommitButton<'a> {
    let label = match (amend, counts.staged > 0, counts.tracked > 0) {
        (true, false, true) => "Amend Tracked",
        (true, ..) => "Amend",
        (false, true, _) => "Commit",
        (false, false, _) => "Commit Tracked",
    };
    let message = if counts.unstaged_conflicts > 0 {
        Err("Сначала разрешите конфликты")
    } else if counts.staged == 0 && counts.tracked == 0 && !amend {
        Err("Нет изменений для коммита")
    } else {
        message(typed, suggestion).ok_or("Нет сообщения коммита")
    };
    CommitButton {
        label,
        message,
        all_tracked: counts.staged == 0 && counts.tracked > 0,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Remote {
    Publish,
    Fetch,
    Push(u64),
    Pull { ahead: u64, behind: u64 },
}

impl Remote {
    pub fn of(changes: &Value) -> Self {
        let (ahead, behind) = (
            changes.i64("ahead").unwrap_or(0).max(0) as u64,
            changes.i64("behind").unwrap_or(0).max(0) as u64,
        );
        if changes.opt_str("upstream").is_none_or(str::is_empty) {
            Self::Publish
        } else if behind > 0 {
            Self::Pull { ahead, behind }
        } else if ahead > 0 {
            Self::Push(ahead)
        } else {
            Self::Fetch
        }
    }

    /// Label, icon, action and hint of the main part of the button.
    pub fn button(&self) -> (String, &'static str, &'static str, &'static str) {
        match *self {
            Self::Publish => (
                "Publish".into(),
                "cloud-upload",
                "publish",
                "Опубликовать ветку на удалённом сервере",
            ),
            Self::Fetch => (
                "Fetch".into(),
                "refresh-cw",
                "fetch",
                "Получить изменения с удалённого сервера",
            ),
            Self::Push(ahead) => (
                format!("{ahead} Push"),
                "arrow-up",
                "push",
                "Отправить коммиты на удалённый сервер",
            ),
            Self::Pull { ahead, behind } => {
                let label = if ahead > 0 {
                    format!("{behind} ↑{ahead} Pull")
                } else {
                    format!("{behind} Pull")
                };
                (
                    label,
                    "arrow-down",
                    "pull",
                    "Подтянуть изменения с удалённого сервера",
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn arguments_round_trip_and_read_as_titles() {
        for document in [
            Document::Diff("src/a.rs"),
            Document::Changes,
            Document::Commit("abc1234"),
            Document::Graph,
        ] {
            assert_eq!(Document::parse(&document.argument()), document);
        }
        assert_eq!(Document::parse("sample.py"), Document::Diff("sample.py"));
        assert_eq!(Document::parse("Коммит xyz"), Document::Diff("Коммит xyz"));
    }

    #[test]
    fn document_arguments_keep_exact_titles_precedence_and_hash_bounds() {
        for (document, argument) in [
            (Document::Diff("src/λ.rs"), "src/λ.rs · diff"),
            (Document::Changes, "Все изменения"),
            (Document::Commit("Ff00"), "Коммит Ff00"),
            (Document::Graph, "Граф коммитов"),
        ] {
            assert_eq!(document.argument(), argument);
            assert_eq!(Document::parse(argument), document);
        }
        let raw = "Коммит Ff00";
        assert_eq!(
            Document::parse(&format!("{raw} · diff")),
            Document::Diff(raw),
        );
        for hash in [
            "Ff0".to_owned(),
            "a".repeat(65),
            "abcdé".into(),
            "ab-z".into(),
        ] {
            let argument = format!("Коммит {hash}");
            assert_eq!(Document::parse(&argument), Document::Diff(&argument));
        }
        let hash = "aB".repeat(32);
        assert_eq!(
            Document::parse(&format!("Коммит {hash}")),
            Document::Commit(&hash),
        );
    }

    fn entry(path: &str, status: &str, staged: Option<&str>, unstaged: Option<&str>) -> Value {
        json!({"path": path, "status": status, "staged": staged, "unstaged": unstaged})
    }

    fn sample() -> Vec<Value> {
        vec![
            entry("src/a.rs", "modified", Some("modified"), Some("modified")),
            entry("b.py", "deleted", None, Some("deleted")),
            entry("new.md", "untracked", None, Some("untracked")),
            entry("both.txt", "conflict", Some("conflict"), Some("conflict")),
        ]
    }

    fn keys(entries: &[Value], group: Group) -> Vec<(&'static str, Vec<&str>)> {
        sections(entries, group, |_| true)
            .map(|bucket| {
                (
                    bucket.section.key(),
                    bucket.items.iter().map(|entry| entry.str("path")).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn sections_group_by_status_or_staging() {
        let entries = sample();
        assert_eq!(
            keys(&entries, Group::Status),
            [
                ("conflicts", vec!["both.txt"]),
                ("tracked", vec!["src/a.rs", "b.py"]),
                ("new", vec!["new.md"])
            ]
        );
        assert_eq!(
            keys(&entries, Group::Staging),
            [
                ("conflicts", vec!["both.txt"]),
                ("staged", vec!["src/a.rs"]),
                ("unstaged", vec!["src/a.rs", "b.py", "new.md"])
            ]
        );
        assert_eq!(staging(&entries[0]), Staging::Partial);
        let status: Vec<_> = sections(&entries, Group::Status, |_| true).collect();
        assert_eq!(status[1].checked, Staging::Partial);
        assert_eq!(status[2].checked, Staging::Unstaged);
        let counts = Counts::scan(&entries).0;
        assert_eq!((counts.staged, counts.tracked, counts.untracked), (2, 2, 1));
        assert_eq!(counts.unstaged_conflicts, 1);
    }

    #[test]
    fn section_partition_preserves_entry_identity_order_and_truthy_flags() {
        let entries = [
            json!({"path":"same", "status":"modified", "staged":[0], "unstaged":{"marker":false}}),
            json!({"path":"same", "status":"untracked", "unstaged":"untracked"}),
            json!({"path":"conflict-a", "status":"conflict", "staged":true, "unstaged":true}),
            json!({"path":"conflict-b", "status":"conflict", "staged":false, "unstaged":false}),
            json!({"path":"nonstring", "status":17, "staged":-1, "unstaged":0}),
            json!({"path":"missing", "staged":{}, "unstaged":[]}),
            json!({"path":"new", "status":"added", "staged":"", "unstaged":null}),
            json!({"path":"case", "status":"Conflict", "staged":true}),
        ];
        let project = |group| {
            sections(&entries, group, |_| true)
                .map(|bucket| {
                    let checked = section_staging(bucket.section, &bucket.items);
                    assert_eq!(bucket.checked, checked);
                    let indices = bucket
                        .items
                        .iter()
                        .map(|item| {
                            entries
                                .iter()
                                .position(|entry| std::ptr::eq(entry, *item))
                                .unwrap()
                        })
                        .collect::<Vec<_>>();
                    (bucket.section, checked, indices)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            project(Group::Status),
            [
                (Section::Conflicts, Staging::Partial, vec![2, 3]),
                (Section::Tracked, Staging::Partial, vec![0, 4, 5, 7]),
                (Section::New, Staging::Unstaged, vec![1, 6]),
            ]
        );
        assert_eq!(
            project(Group::Staging),
            [
                (Section::Conflicts, Staging::Partial, vec![2, 3]),
                (Section::Staged, Staging::Staged, vec![0, 4, 7]),
                (Section::Unstaged, Staging::Unstaged, vec![0, 1]),
            ]
        );
        for group in [Group::Status, Group::Staging] {
            let shown: Vec<_> = sections(&entries, group, |_| true).collect();
            let collapsed = sections(&entries, group, |_| false);
            for (open, closed) in shown.iter().zip(collapsed) {
                assert_eq!(open.section, closed.section);
                assert_eq!(open.count, closed.count);
                assert_eq!(open.checked, closed.checked);
                assert_eq!(closed.items.capacity(), 0);
            }
            for key in Section::ALL {
                let expected = shown
                    .iter()
                    .find(|bucket| bucket.section == key)
                    .map(|bucket| bucket.items.as_slice())
                    .unwrap_or_default();
                let selected: Vec<_> = section_items(&entries, group, key).collect();
                assert_eq!(selected.len(), expected.len());
                assert!(
                    selected
                        .iter()
                        .zip(expected)
                        .all(|(a, b)| std::ptr::eq(*a, *b))
                );
            }
        }
        assert!(
            sections(&entries[5..6], Group::Staging, |_| true)
                .next()
                .is_none()
        );
        assert!(sections(&[], Group::Status, |_| true).next().is_none());
    }

    #[test]
    fn suggestion_names_a_single_file() {
        let staged = [
            entry("src/a.rs", "modified", Some("modified"), None),
            entry("b.py", "modified", None, Some("modified")),
        ];
        assert_eq!(
            suggestion(Counts::scan(&staged).1).as_deref(),
            Some("Обновить a.rs")
        );
        let tracked = [
            entry("gone.txt", "deleted", None, Some("deleted")),
            entry("new.md", "untracked", None, Some("untracked")),
        ];
        assert_eq!(
            suggestion(Counts::scan(&tracked).1).as_deref(),
            Some("Удалить gone.txt")
        );
        let created = [entry("n.rs", "added", Some("added"), None)];
        assert_eq!(
            suggestion(Counts::scan(&created).1).as_deref(),
            Some("Создать n.rs")
        );
        let many = [
            entry("a", "modified", None, Some("modified")),
            entry("b", "modified", None, Some("modified")),
        ];
        assert_eq!(suggestion(Counts::scan(&many).1), None);
        let proposed = suggestion(Counts::scan(&created).1);
        assert_eq!(message("", proposed.as_deref()), Some("Создать n.rs"));
        assert_eq!(message("  ", proposed.as_deref()), None);
        assert_eq!(message("Fix", None), Some("Fix"));
    }

    #[test]
    fn suggestion_prefers_the_only_staged_file_and_never_ignores_a_conflict() {
        let mut entries = vec![
            entry("a", "modified", None, Some("modified")),
            entry("b", "deleted", None, Some("deleted")),
            entry("src/c", "added", Some("added"), None),
        ];
        assert_eq!(
            suggestion(Counts::scan(&entries).1).as_deref(),
            Some("Создать c")
        );
        entries.push(entry("d", "conflict", None, Some("conflict")));
        assert_eq!(suggestion(Counts::scan(&entries).1), None);
        entries.pop();
        entries.push(entry("d", "conflict", None, None));
        let (counts, candidate) = Counts::scan(&entries);
        assert_eq!(counts.unstaged_conflicts, 0);
        assert!(candidate.is_none());
        entries.pop();
        entries.push(entry("e", "untracked", Some("added"), None));
        assert_eq!(suggestion(Counts::scan(&entries).1), None);
    }

    #[test]
    fn commit_button_explains_why_it_is_disabled() {
        let counts = Counts::scan(&sample()).0;
        assert_eq!(
            commit_button(counts, false, "Fix", None).message.err(),
            Some("Сначала разрешите конфликты")
        );
        let tracked = Counts::scan(&[entry("a", "modified", None, Some("modified"))]).0;
        let button = commit_button(tracked, false, "Fix", None);
        assert_eq!(
            (button.label, button.message.err(), button.all_tracked),
            ("Commit Tracked", None, true)
        );
        assert_eq!(
            commit_button(tracked, false, "", None).message.err(),
            Some("Нет сообщения коммита")
        );
        assert_eq!(
            commit_button(tracked, true, "Fix", None).label,
            "Amend Tracked"
        );
        let empty = Counts::default();
        assert_eq!(
            commit_button(empty, false, "Fix", None).message.err(),
            Some("Нет изменений для коммита")
        );
        assert_eq!(commit_button(empty, true, "Fix", None).message.err(), None);
        let staged = Counts::scan(&[entry("a", "modified", Some("modified"), None)]).0;
        assert_eq!(commit_button(staged, false, "Fix", None).label, "Commit");
    }

    #[test]
    fn remote_button_follows_the_upstream() {
        let state = |upstream: Option<&str>, ahead: u64, behind: u64| {
            Remote::of(&json!({"upstream": upstream, "ahead": ahead, "behind": behind}))
        };
        assert_eq!(state(None, 3, 0), Remote::Publish);
        assert_eq!(state(Some("origin/main"), 0, 0), Remote::Fetch);
        assert_eq!(state(Some("origin/main"), 2, 0).button().0, "2 Push");
        assert_eq!(state(Some("origin/main"), 1, 4).button().0, "4 ↑1 Pull");
    }
}
