// Адаптировано из Zed: crates/git_ui/src/git_panel.rs
//! What the panel knows about `/workspace/changes`: sections, counts, the
//! commit message suggestion and the state of the commit button.

use std::borrow::Cow;

use proteus_extension::{Value, ValueExt};

const DIFF: &str = " · diff";
const COMMIT: &str = "Коммит ";

/// Arguments double as tab titles (`document.label` is `{filename}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Document<'a> {
    Diff(&'a str),
    Changes,
    Commit(&'a str),
    Graph,
}

impl<'a> Document<'a> {
    pub(super) const CHANGES_ARGUMENT: &'static str = "Все изменения";
    pub(super) const GRAPH_ARGUMENT: &'static str = "Граф коммитов";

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
            Self::CHANGES_ARGUMENT => Self::Changes,
            Self::GRAPH_ARGUMENT => Self::Graph,
            path => Self::Diff(path),
        }
    }

    pub(super) fn reads_worktree(&self) -> bool {
        matches!(self, Self::Changes | Self::Diff(_))
    }

    pub fn commit_argument(short: &str) -> String {
        format!("{COMMIT}{short}")
    }

    pub(super) fn diff_argument(path: &str) -> String {
        format!("{path}{DIFF}")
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

// Five known sections; their wire spelling is not retained as panel state.
pub(super) type CollapsedSections = [bool; Section::ALL.len()];

impl Section {
    pub const ALL: [Section; 5] = [
        Self::Conflicts,
        Self::Tracked,
        Self::New,
        Self::Staged,
        Self::Unstaged,
    ];

    pub(super) fn heading(self) -> (&'static str, &'static str) {
        match self {
            Self::Conflicts => ("conflicts", "Conflicts"),
            Self::Tracked => ("tracked", "Tracked"),
            Self::New => ("new", "Новые"),
            Self::Staged => ("staged", "Staged"),
            Self::Unstaged => ("unstaged", "Unstaged"),
        }
    }

    pub fn key(self) -> &'static str {
        self.heading().0
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|section| section.key() == key)
    }

    pub(super) fn index(self) -> usize {
        self as usize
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

    fn prefix(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Staged => "staged",
            Self::Unstaged => "unstaged",
        }
    }

    pub(super) fn parse(identity: &str) -> (Self, &str) {
        let Some((prefix, path)) = identity.split_once(':') else {
            return (Self::File, identity);
        };
        [Self::File, Self::Staged, Self::Unstaged]
            .into_iter()
            .find(|row| row.prefix() == prefix)
            .map_or((Self::File, identity), |row| (row, path))
    }

    pub(super) fn id(self, path: &str) -> String {
        format!("{}:{path}", self.prefix())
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

/// Aggregate worktree totals default each missing or invalid counter to zero.
pub(super) fn worktree_line_counts(changes: &Value) -> [i64; 2] {
    ["added", "deleted"].map(|key| changes.i64(key).unwrap_or(0))
}

/// Git omits both line statistics for e.g. a binary; a partial pair is not a total.
pub(super) fn line_counts(file: &Value) -> Option<(u64, u64)> {
    Some((file.at("added").as_u64()?, file.at("deleted").as_u64()?))
}

pub fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl Group {
    fn section_order(self) -> [Section; 3] {
        match self {
            Self::Status => [Section::Conflicts, Section::Tracked, Section::New],
            Self::Staging => [Section::Conflicts, Section::Staged, Section::Unstaged],
        }
    }

    // Partial changes can belong to two sections. Membership names the
    // sections directly; section_order is solely the visual order.
    fn members(self, status: &str, flags: impl FnOnce() -> (bool, bool)) -> [Option<Section>; 2] {
        use Section::*;
        if status == "conflict" {
            return [Some(Conflicts), None];
        }
        match self {
            Self::Status => [
                Some(if created_status(status) { New } else { Tracked }),
                None,
            ],
            Self::Staging => {
                let (staged, unstaged) = flags();
                [staged.then_some(Staged), unstaged.then_some(Unstaged)]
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
) -> (Counts, [SectionRows<'_>; 3]) {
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
    let summary = Counts::scan_with(entries, |entry, status, staged, unstaged| {
        let sections = group.members(status, || (staged, unstaged));
        for bucket in &mut buckets {
            if !sections.contains(&Some(bucket.section)) {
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
    (summary, buckets)
}

#[cfg(test)]
fn sections(
    entries: &[Value],
    group: Group,
    is_open: impl Fn(Section) -> bool,
) -> impl Iterator<Item = SectionRows<'_>> {
    panel_sections(entries, group, is_open)
        .1
        .into_iter()
        .filter(|bucket| bucket.count != 0)
}

fn read_section_flag(entry: &Value, key: &str) -> bool {
    #[cfg(test)]
    SECTION_FLAG_READS.set(SECTION_FLAG_READS.get() + 1);
    entry.at(key).truthy()
}

#[cfg(test)]
thread_local! {
    static SECTION_FLAG_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// An action on one header does not need the unrelated sections.
fn section_items(
    entries: &[Value],
    group: Group,
    section: Section,
) -> impl Iterator<Item = &Value> {
    let entries = if group.section_order().contains(&section) {
        entries
    } else {
        &[]
    };
    // A split header needs only its own flag. Conflict rows never
    // belong to either half, even when Core gives them both flags.
    let key = match section {
        Section::Staged => Some("staged"),
        Section::Unstaged => Some("unstaged"),
        _ => None,
    };
    entries.iter().filter(move |entry| {
        let status = entry.str("status");
        if let Some(key) = key {
            return status != "conflict" && read_section_flag(entry, key);
        }
        group
            .members(status, || {
                (
                    read_section_flag(entry, "staged"),
                    read_section_flag(entry, "unstaged"),
                )
            })
            .contains(&Some(section))
    })
}

/// Keep only the output paths. Fixed staging headers already determine the
/// direction; a mixed header needs only the first not-fully-staged member.
pub fn section_paths(entries: &[Value], group: Group, section: Section) -> (bool, Vec<&str>) {
    let items = section_items(entries, group, section);
    if matches!(section, Section::Staged | Section::Unstaged) {
        return (
            section == Section::Staged,
            items.map(|entry| entry.str("path")).collect(),
        );
    }
    let mut unstage = true;
    let mut paths = Vec::new();
    for entry in items {
        let staged = read_section_flag(entry, "staged");
        let unstaged = read_section_flag(entry, "unstaged");
        if unstage && (!staged || unstaged) {
            // Every earlier row was fully staged, so none belongs to the
            // stage action. Start collecting the other direction in place.
            paths.clear();
            unstage = false;
        }
        if if unstage { staged } else { unstaged } {
            paths.push(entry.str("path"));
        }
    }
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

/// The editor and submit action derive their suggestion from the same
/// entries as the button state. A collapsed section still counts.
#[derive(Clone, Copy, Default)]
pub struct Counts {
    pub total: usize,
    pub staged: usize,
    pub tracked: usize,
    pub untracked: usize,
    pub has_unstaged: bool,
    has_unstaged_conflict: bool,
    candidate: Option<usize>,
}

#[cfg(test)]
thread_local! {
    pub(super) static WORKTREE_ROWS_SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Counts {
    pub fn scan(entries: &[Value]) -> Self {
        Self::scan_with(entries, |_, _, _, _| {})
    }

    fn scan_with<'a>(
        entries: &'a [Value],
        mut visit: impl FnMut(&'a Value, &'a str, bool, bool),
    ) -> Self {
        let mut summary = Self {
            total: entries.len(),
            ..Self::default()
        };
        #[cfg(test)]
        WORKTREE_ROWS_SCANNED.set(WORKTREE_ROWS_SCANNED.get() + entries.len());
        let mut has_conflict = false;
        for (index, entry) in entries.iter().enumerate() {
            let status = entry.str("status");
            let staged = entry.at("staged").truthy();
            let unstaged = entry.at("unstaged").truthy();
            let conflict = status == "conflict";
            let tracked = !conflict && !created_status(status);
            summary.staged += usize::from(staged);
            summary.tracked += usize::from(tracked);
            summary.untracked += usize::from(status == "untracked" && !staged);
            summary.has_unstaged |= unstaged;
            has_conflict |= conflict;
            summary.has_unstaged_conflict |= conflict && unstaged;
            // Once the index has a file, no unstaged row can displace it.
            if staged || (tracked && summary.staged == 0) {
                summary.candidate = Some(index);
            }
            visit(entry, status, staged, unstaged);
        }
        if has_conflict || !matches!((summary.staged, summary.tracked), (1, _) | (0, 1)) {
            summary.candidate = None;
        }
        summary
    }

    pub fn suggestion(self, entries: &[Value]) -> Option<String> {
        let entry = entries.get(self.candidate?)?;
        // The combined status may describe a later worktree change.
        // A staged candidate commits only the index. Older status replies
        // with a boolean staged flag still use the combined status.
        let status = entry.opt_str("staged").unwrap_or_else(|| entry.str("status"));
        let verb = match status {
            "deleted" => "Удалить",
            "added" | "untracked" => "Создать",
            "modified" | "renamed" => "Обновить",
            _ => return None,
        };
        Some(format!("{verb} {}", name(entry.str("path"))))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum AmendDraft {
    #[default]
    Off,
    Authored,
    LegacyPrefill,
    Loading,
    Ready,
    Unavailable,
}

impl AmendDraft {
    pub(super) fn wait(self) -> Option<&'static str> {
        match self {
            Self::Loading => Some("Загрузка исходного сообщения коммита…"),
            Self::Unavailable => Some("Введите сообщение или выберите Amend заново"),
            _ => None,
        }
    }
}

/// Height of the commit editor in lines, Zed's `MAX_PANEL_EDITOR_LINES`.
pub const EDITOR_LINES: usize = 6;

pub(super) fn commit_label(counts: Counts, amend: bool) -> &'static str {
    match (amend, counts.staged > 0, counts.tracked > 0) {
        (true, false, true) => "Amend Tracked",
        (true, ..) => "Amend",
        (false, true, _) => "Commit",
        (false, false, _) => "Commit Tracked",
    }
}

/// Both the button and submission agree on readiness and error priority.
/// Wait for Amend before reading worktree rows, and build a suggestion only
/// if an empty draft can actually commit. The panel may already have its hint.
pub(super) fn commit_request<'a>(
    counts: impl FnOnce() -> Counts,
    draft: AmendDraft,
    typed: &'a str,
    suggestion: impl FnOnce(Counts) -> Option<Cow<'a, str>>,
) -> Result<(Cow<'a, str>, bool), &'static str> {
    if let Some(reason) = draft.wait() {
        return Err(reason);
    }
    let counts = counts();
    if counts.has_unstaged_conflict {
        return Err("Сначала разрешите конфликты");
    }
    if counts.staged == 0 && counts.tracked == 0 && draft == AmendDraft::Off {
        return Err("Нет изменений для коммита");
    }
    let message = if !typed.trim().is_empty() {
        Some(Cow::Borrowed(typed))
    } else if typed.is_empty() {
        suggestion(counts)
    } else {
        None
    };
    Ok((
        message.ok_or("Нет сообщения коммита")?,
        counts.staged == 0 && counts.tracked > 0,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn arguments_round_trip_and_read_as_titles() {
        for (path, title) in [
            ("src/a.rs", "src/a.rs · diff"),
            ("src/λ.rs", "src/λ.rs · diff"),
        ] {
            assert_eq!(Document::diff_argument(path), title);
            assert_eq!(Document::parse(title), Document::Diff(path));
        }
        for (hash, title) in [("Ff00", "Коммит Ff00"), ("abc1234", "Коммит abc1234")] {
            assert_eq!(Document::commit_argument(hash), title);
            assert_eq!(Document::parse(title), Document::Commit(hash));
        }
        assert_eq!(Document::CHANGES_ARGUMENT, "Все изменения");
        assert_eq!(
            Document::parse(Document::CHANGES_ARGUMENT),
            Document::Changes
        );
        assert_eq!(Document::GRAPH_ARGUMENT, "Граф коммитов");
        assert_eq!(Document::parse(Document::GRAPH_ARGUMENT), Document::Graph);
        assert_eq!(Document::parse("sample.py"), Document::Diff("sample.py"));
        assert_eq!(Document::parse("Коммит xyz"), Document::Diff("Коммит xyz"));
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
    fn fixed_staging_sections_read_only_their_own_flag() {
        let count = 8192;
        let mut entries: Vec<_> = (0..count)
            .map(|at| {
                entry(
                    &format!("file-{at}"),
                    "modified",
                    (at % 3 != 0).then_some("yes"),
                    (at % 3 != 1).then_some("yes"),
                )
            })
            .collect();
        entries.push(entry("separate-conflict", "conflict", Some("yes"), Some("yes")));

        for (section, unstage, excluded) in
            [(Section::Staged, true, 0), (Section::Unstaged, false, 1)]
        {
            SECTION_FLAG_READS.set(0);
            let (operation, paths) = section_paths(&entries, Group::Staging, section);
            let reads = SECTION_FLAG_READS.get();
            assert_eq!(operation, unstage);
            let expected: Vec<_> = entries[..count]
                .iter()
                .enumerate()
                .filter(|(at, _)| at % 3 != excluded)
                .map(|(_, row)| row.str("path"))
                .collect();
            assert_eq!(paths, expected);
            eprintln!("{section:?}: {reads} flag inspections for {count} ordinary rows");
            assert_eq!(reads, count);
            assert_eq!(section_paths(&entries, Group::Status, section), (unstage, vec![]));
        }
    }

    #[test]
    fn section_action_one_pass_matches_reference_when_late_rows_change_direction() {
        let kinds = ["modified", "added", "untracked", "conflict"];
        for tail in 0..16 {
            for group in [Group::Status, Group::Staging] {
                let mut entries: Vec<_> = (0..64)
                    .map(|at| entry(&format!("row-{at}"), kinds[at % 4], Some("yes"), None))
                    .collect();
                entries.push(entry(
                    "tail",
                    kinds[tail / 4],
                    (tail & 1 != 0).then_some("yes"),
                    (tail & 2 != 0).then_some("yes"),
                ));
                for section in group.section_order() {
                    let unstage = match section {
                        Section::Staged => true,
                        Section::Unstaged => false,
                        _ => section_items(&entries, group, section)
                            .all(|entry| staging(entry) == Staging::Staged),
                    };
                    let field = if unstage { "staged" } else { "unstaged" };
                    let paths: Vec<_> = section_items(&entries, group, section)
                        .filter(|entry| entry.at(field).truthy())
                        .map(|entry| entry.str("path"))
                        .collect();
                    assert_eq!(section_paths(&entries, group, section), (unstage, paths));
                }
            }
        }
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
        let counts = Counts::scan(&entries);
        assert_eq!((counts.staged, counts.tracked, counts.untracked), (2, 2, 1));
        assert!(counts.has_unstaged_conflict);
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
            Counts::scan(&staged).suggestion(&staged).as_deref(),
            Some("Обновить a.rs")
        );
        let tracked = [
            entry("gone.txt", "deleted", None, Some("deleted")),
            entry("new.md", "untracked", None, Some("untracked")),
        ];
        assert_eq!(
            Counts::scan(&tracked).suggestion(&tracked).as_deref(),
            Some("Удалить gone.txt")
        );
        let created = [entry("n.rs", "added", Some("added"), None)];
        assert_eq!(
            Counts::scan(&created).suggestion(&created).as_deref(),
            Some("Создать n.rs")
        );
        let many = [
            entry("a", "modified", None, Some("modified")),
            entry("b", "modified", None, Some("modified")),
        ];
        assert_eq!(Counts::scan(&many).suggestion(&many), None);
        let proposed = Counts::scan(&created);
        let request = |typed| {
            commit_request(
                || proposed,
                AmendDraft::Off,
                typed,
                |counts| counts.suggestion(&created).map(Cow::Owned),
            )
        };
        assert_eq!(request("").unwrap().0, "Создать n.rs");
        assert_eq!(request("  ").unwrap_err(), "Нет сообщения коммита");
        assert_eq!(request("Fix").unwrap().0, "Fix");
    }

    #[test]
    fn commit_suggestion_describes_the_index_not_an_unstaged_removal() {
        let submit = |entry: Value| {
            let entries = [entry];
            let counts = Counts::scan(&entries);
            commit_request(
                || counts,
                AmendDraft::Off,
                "",
                |counts| counts.suggestion(&entries).map(Cow::Owned),
            )
            .map(|(message, tracked)| (message.into_owned(), tracked))
        };

        // The Core combines staged/unstaged with status priority. Deleted
        // wins over both Added and Modified even when only the index commits.
        for (staged, expected) in [
            ("added", "Создать a.rs"),
            ("modified", "Обновить a.rs"),
        ] {
            assert_eq!(
                submit(entry("src/a.rs", "deleted", Some(staged), Some("deleted"))),
                Ok((expected.to_owned(), false)),
            );
        }
        assert_eq!(
            submit(entry("src/a.rs", "deleted", None, Some("deleted"))),
            Ok(("Удалить a.rs".to_owned(), true)),
        );
        assert_eq!(
            submit(json!({"path":"src/a.rs","status":"modified","staged":true})),
            Ok(("Обновить a.rs".to_owned(), false)),
        );
    }

    #[test]
    fn suggestion_prefers_the_only_staged_file_and_never_ignores_a_conflict() {
        let mut entries = vec![
            entry("a", "modified", None, Some("modified")),
            entry("b", "deleted", None, Some("deleted")),
            entry("src/c", "added", Some("added"), None),
        ];
        assert_eq!(
            Counts::scan(&entries).suggestion(&entries).as_deref(),
            Some("Создать c")
        );
        entries.rotate_right(1);
        let (hidden, _) = panel_sections(&entries, Group::Staging, |_| false);
        assert!(hidden.has_unstaged);
        assert_eq!(hidden.candidate, Some(0));
        entries.push(entry("d", "conflict", None, Some("conflict")));
        assert_eq!(Counts::scan(&entries).suggestion(&entries), None);
        entries.pop();
        entries.push(entry("d", "conflict", None, None));
        let counts = Counts::scan(&entries);
        assert!(!counts.has_unstaged_conflict);
        assert!(counts.candidate.is_none());
        entries.pop();
        entries.push(entry("e", "untracked", Some("added"), None));
        assert_eq!(Counts::scan(&entries).suggestion(&entries), None);
    }

    #[test]
    fn commit_button_explains_why_it_is_disabled() {
        let entries = sample();
        let counts = Counts::scan(&entries);
        let request = |counts, draft, text| commit_request(|| counts, draft, text, |_| None);
        assert_eq!(
            request(counts, AmendDraft::Off, "Fix").unwrap_err(),
            "Сначала разрешите конфликты"
        );
        let entries = [entry("a", "modified", None, Some("modified"))];
        let tracked = Counts::scan(&entries);
        assert_eq!(commit_label(tracked, false), "Commit Tracked");
        assert_eq!(
            request(tracked, AmendDraft::Off, "Fix").unwrap(),
            ("Fix".into(), true)
        );
        assert_eq!(
            request(tracked, AmendDraft::Off, "").unwrap_err(),
            "Нет сообщения коммита"
        );
        assert_eq!(commit_label(tracked, true), "Amend Tracked");
        let empty = Counts::default();
        assert_eq!(
            request(empty, AmendDraft::Off, "Fix").unwrap_err(),
            "Нет изменений для коммита"
        );
        assert_eq!(
            request(empty, AmendDraft::Authored, "Fix").unwrap(),
            ("Fix".into(), false)
        );
        let entries = [entry("a", "modified", Some("modified"), None)];
        let staged = Counts::scan(&entries);
        assert_eq!(commit_label(staged, false), "Commit");
        for draft in [AmendDraft::Loading, AmendDraft::Unavailable] {
            assert_eq!(
                commit_request(|| panic!("wait precedes scan"), draft, "Fix", |_| None)
                    .unwrap_err(),
                draft.wait().unwrap()
            );
        }
    }
}
