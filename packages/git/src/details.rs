// Адаптировано из Zed: crates/git_ui/src/git_graph.rs (render_commit_detail_panel, render_search_bar)
//! Graph document and its selection inspector. Native controls own columns,
//! disclosures, tree navigation, scrolling and document preview behavior.
use crate::history_data::{self, GraphSearchIndex, Log, LogEntry};
use crate::inline_list::InlineList;
use crate::model::line_counts;
use crate::widgets::{danger, file_status, icon_button};
use crate::{Git, history};
use proteus_extension::ui::{
    Node, bar, button, disclosure, divider, empty, fill, note, search, spacer, split, stats, text,
    tree,
};
use proteus_extension::{Host, Result, Value, ValueExt, json};
use std::cell::OnceCell;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

fn files_in<'a>(
    files: impl IntoIterator<Item = &'a Value>,
    prefix: &str,
    depth: usize,
    closed: Option<&HashSet<String>>,
    picked: Option<&str>,
    rows: &mut Vec<Value>,
) -> (usize, u64, u64) {
    // A diff can remove a file and add descendants under the same name
    // (or the reverse). File and directory occupy distinct row identities.
    let mut groups = BTreeMap::<(&str, bool), InlineList<&Value>>::new();
    for file in files {
        let Some(relative) = file.str("path").strip_prefix(prefix) else {
            continue;
        };
        let key = match relative.split_once('/') {
            Some((directory, _)) => (directory, true),
            None => (relative, false),
        };
        groups.entry(key).or_default().push(file);
    }
    let (mut counted, mut added, mut deleted) = (0, 0, 0);
    for ((name, directory), group) in groups {
        let items = group.as_slice();
        if directory {
            // split_once above proves the first item already contains the
            // whole folder prefix and its slash. Only the JSON row owns it;
            // collapse lookup and recursion borrow the immutable file path.
            let end = prefix.len() + name.len();
            let path = &items[0].str("path")[..=end];
            let expanded = !closed.is_some_and(|closed| closed.contains(&path[..end]));
            rows.push(json!({"id":path,"label":name,"depth":depth,"expanded":expanded}));
            if expanded {
                let (n, a, d) =
                    files_in(items.iter().copied(), path, depth + 1, closed, picked, rows);
                counted += n;
                added += a;
                deleted += d;
                continue;
            }
        }
        // Every reported file contributes once, even in a collapsed folder
        // or behind an earlier row with the same path. Only that first row draws.
        for (index, file) in items.iter().enumerate() {
            let lines = line_counts(file);
            if let Some((a, d)) = lines {
                counted += 1;
                added += a;
                deleted += d;
            }
            if directory || index != 0 {
                continue;
            }
            let leaf_path = file.str("path");
            let display = file_status(file.str("status"));
            let mut entry = json!({"id":leaf_path,"label":name,"depth":depth,"icon":display.icon,"icon_tone":display.tone,"selected":picked == Some(leaf_path),"strike":display.strike,"hint":leaf_path});
            if let Some((a, d)) = lines {
                entry["stats"] = stats(a, d);
            }
            rows.push(entry);
        }
    }
    (counted, added, deleted)
}

/// Keep the spelling typed into the search box. Only a case-insensitive
/// search needs its Unicode lowercase form, shared across renders and navigation.
#[derive(Default)]
pub(super) struct GraphQuery {
    text: String,
    folded: OnceCell<Option<String>>,
    case_sensitive: bool,
    #[cfg(test)]
    examined: std::cell::Cell<usize>,
}

const MAX_CACHED_HITS: usize = 4096;
const MAX_CACHED_QUERY_BYTES: usize = 512;

impl GraphQuery {
    pub(super) fn is_default(&self) -> bool {
        self.text.is_empty() && !self.case_sensitive
    }

    pub(super) fn set(&mut self, text: &str) {
        if self.text != text {
            self.text = text.to_owned();
            self.folded = OnceCell::new();
        }
    }

    pub(super) fn toggle_case(&mut self) {
        self.case_sensitive = !self.case_sensitive;
    }

    fn needle(&self) -> &str {
        if self.case_sensitive {
            return &self.text;
        }
        self.folded
            .get_or_init(|| {
                let lower = self.text.to_lowercase();
                (lower != self.text).then_some(lower)
            })
            .as_deref()
            .unwrap_or(&self.text)
    }

    fn with_matches<'a, T>(
        &'a self,
        log: &'a mut Log,
        read: impl FnOnce(&mut dyn Iterator<Item = &'a str>) -> T,
    ) -> T {
        if self.text.is_empty()
            || self.text.len() > MAX_CACHED_QUERY_BYTES
            || u32::try_from(log.entries.len()).is_err()
        {
            log.search_index = None;
            return read(&mut self.matches(&log.entries));
        }
        let entries = &log.entries;
        if let Some(index) = log.search_index.as_ref().filter(|index| {
            index.query == self.text
                && index.case_sensitive == self.case_sensitive
                && index.entry_count == entries.len()
        }) {
            return match index.rows.as_deref() {
                Some(rows) => read(&mut rows.iter().map(|&index| entries[index as usize].hash())),
                None => read(&mut self.matches(entries)),
            };
        }

        // Build the index during the scan a full render already needs. A
        // first-hit action remains lazy; partial results never enter the cache.
        log.search_index = None;
        let mut rows = Vec::new();
        let mut finished = false;
        let mut scan = self.matching_rows(entries);
        let result = read(&mut std::iter::from_fn(|| match scan.next() {
            Some((index, entry)) => {
                if rows.len() <= MAX_CACHED_HITS {
                    rows.push(index as u32);
                }
                Some(entry.hash())
            }
            None => {
                finished = true;
                None
            }
        }));
        if finished {
            log.search_index = Some(GraphSearchIndex {
                query: self.text.clone(),
                case_sensitive: self.case_sensitive,
                entry_count: entries.len(),
                rows: (rows.len() <= MAX_CACHED_HITS).then(|| rows.into_boxed_slice()),
            });
        }
        result
    }

    fn matches<'a>(&'a self, entries: &'a [LogEntry]) -> impl Iterator<Item = &'a str> {
        self.matching_rows(entries).map(|(_, entry)| entry.hash())
    }

    fn matching_rows<'a>(
        &'a self,
        entries: &'a [LogEntry],
    ) -> impl Iterator<Item = (usize, &'a LogEntry)> {
        let query = self.needle();
        // Only a literal space can cross the separator between commit fields.
        let separate_fields = self.case_sensitive && !query.contains(' ');
        // Other searches keep full-text Unicode casing and cross-field matches.
        // One scratch buffer serves all commits examined by this search.
        let mut text = String::new();
        entries
            .iter()
            .enumerate()
            .take(if query.is_empty() { 0 } else { entries.len() })
            .filter(move |(_, e)| {
                #[cfg(test)]
                self.examined.set(self.examined.get() + 1);
                let hash = e.hash();
                if separate_fields {
                    return [hash, e.summary(), &e.author, &e.email]
                        .iter()
                        .any(|field| field.contains(query));
                }
                text.clear();
                write!(text, "{hash} {} {} {}", e.summary(), e.author, e.email)
                    .expect("writing to a String");
                if !self.case_sensitive {
                    if !text.is_ascii() {
                        // Unicode lowercasing can change length and depends on
                        // context (e.g. final sigma). Keep the whole-string rule.
                        return text.to_lowercase().contains(query);
                    }
                    text.make_ascii_lowercase();
                }
                text.contains(query)
            })
    }
}

pub(super) enum GraphHit {
    First,
    Previous,
    Next,
}

impl Git {
    pub(crate) fn graph_document(&mut self, host: &Host) -> Result<Vec<Value>> {
        if self.graph.loaded.is_none() {
            self.graph_page_error = None;
        }
        let log = self.graph.load(host)?;
        if log.entries.is_empty() {
            return Ok(vec![empty("Коммитов нет")]);
        }
        let (count, current) = self.graph_query.with_matches(log, |matches| {
            match_position(matches, self.commit.as_deref())
        });
        let mut left = vec![bar(vec![
            search(
                "graph-search",
                &self.graph_query.text,
                "Поиск по коммитам",
                "graph_search",
            ),
            spacer(),
            button("Aa", "graph_case")
                .with("variant", "ghost")
                .with("selected", self.graph_query.case_sensitive)
                .with("hint", "Учитывать регистр"),
            icon_button(
                "chevron-left",
                "graph_previous",
                Value::Null,
                "Предыдущее совпадение",
            )
            .with("disabled", count == 0),
            icon_button(
                "chevron-right",
                "graph_next",
                Value::Null,
                "Следующее совпадение",
            )
            .with("disabled", count == 0),
            note(format!("{current}/{count}")).with("single_line", true),
        ])];
        left.push(history::graph_widget(log, self.commit.as_deref()));
        left.extend(self.graph_page_error.as_ref().map(danger));
        if log.more {
            left.push(bar(vec![
                note(format!("{} коммитов", log.entries.len())),
                spacer(),
                button("Загрузить ещё", "graph_more").with("variant", "ghost"),
            ]));
        }
        let Some(hash) = self.commit.clone() else {
            return Ok(vec![fill(left)]);
        };
        let right = match self.commit_inspector_data(host, &hash) {
            Ok(commit) => self.commit_inspector(&commit.fields),
            Err(error) => fill(vec![
                bar(vec![
                    spacer(),
                    icon_button("x", "close_commit_details", Value::Null, "Закрыть сведения"),
                ]),
                if error.is::<proteus_extension::HttpPending>() {
                    proteus_extension::ui::loading("Загрузка сведений о коммите…")
                } else {
                    danger(error)
                },
            ]),
        };
        Ok(vec![split(vec![fill(left), right], vec![None, Some(320.)])])
    }

    fn commit_inspector(&self, commit: &Value) -> Value {
        let hash = commit.str("hash");
        let files = commit.list("files");
        let mut rows = Vec::new();
        let short = self.short_of(hash);
        let (counted, added, deleted) = files_in(
            files,
            "",
            0,
            self.detail_folders.get(hash),
            self.commit_files.get(short).map(String::as_str),
            &mut rows,
        );
        // The file list and patch body can be truncated independently. Git
        // also omits line counts for e.g. binaries, even in a complete list.
        let partial = commit.bool("files_truncated");
        let count = files.len();
        let mut totals = vec![
            note(if partial {
                format!("Показано файлов: {count} (список неполный)")
            } else {
                format!("{count} изменённых файлов")
            }),
            spacer(),
        ];
        let has_line_stats = counted > 0 || (count == 0 && !partial);
        if has_line_stats {
            totals.extend([
                json!({"type":"text","text":format!("+{added}"),"tone":"success"}),
                json!({"type":"text","text":format!("−{deleted}"),"tone":"danger"}),
            ]);
        }
        let mut message = vec![text(history_data::summary(commit))];
        if !commit.str("body").is_empty() {
            message.push(text(commit.str("body")));
        }
        let mut content = vec![
            bar(vec![
                note("Commit Details"),
                spacer(),
                icon_button("x", "close_commit_details", Value::Null, "Закрыть сведения"),
            ])
            .with("border", false),
            crate::widgets::commit_author(commit, false),
            bar(vec![
                icon_button("mail", "copy", commit.str("email"), "Копировать email")
                    .with("label", commit.str("email")),
            ])
            .with("border", false),
            bar(vec![
                icon_button("hash", "copy", hash, "Копировать полный хеш").with("label", hash),
            ])
            .with("border", false),
            divider(),
            disclosure("commit-message", "Message", message),
            divider(),
            bar(totals).with("border", false),
        ];
        if !has_line_stats {
            content.push(note("Построчная статистика недоступна."));
        } else if partial || counted < count {
            content.push(note("Статистика строк неполная."));
        }
        content.extend([
            tree("commit-detail-files", rows, "detail_file").with("chevrons", false),
            bar(vec![
                button("View Commit", "open_commit")
                    .with("value", hash)
                    .with("icon", "git-commit-horizontal")
                    .with("variant", "ghost"),
                spacer(),
                icon_button("pin", "keep_commit", hash, "Открыть и закрепить коммит"),
            ]),
        ]);
        fill(content)
    }

    pub(crate) fn detail_file(&mut self, host: &Host, id: &str, event: &str) {
        let Some(hash) = self.commit.as_deref() else {
            return;
        };
        if let Some(path) = id.strip_suffix('/') {
            let closed = self.detail_folders.get_mut(hash);
            let open = match event {
                "expand" => true,
                "collapse" => false,
                "select" => closed.as_ref().is_some_and(|paths| paths.contains(path)),
                _ => return,
            };
            match (open, closed) {
                (true, Some(paths)) => {
                    paths.remove(path);
                    if paths.is_empty() {
                        self.detail_folders.remove(hash);
                    }
                }
                (false, Some(paths)) if !paths.contains(path) => {
                    paths.insert(path.to_owned());
                }
                (false, None) => {
                    self.detail_folders
                        .insert(hash.to_owned(), HashSet::from([path.to_owned()]));
                }
                _ => {}
            }
        } else if matches!(event, "select" | "preview" | "open") {
            let short = self.short_of(hash);
            let argument = crate::model::Document::commit_argument(short);
            let key = short.to_owned();
            self.commit_files.insert(key, id.to_owned());
            host.browse_document(&argument, event);
        }
    }

    /// A changed query starts a new result set. Advancing belongs only to
    /// the explicit previous/next actions, as in Zed's GitGraph::search.
    pub(super) fn select_graph_hit(&mut self, hit: GraphHit) {
        let Some(log) = &mut self.graph.loaded else {
            return;
        };
        let current = self.commit.as_deref();
        if let Some(hash) = self
            .graph_query
            .with_matches(log, |matches| hit.pick(matches, current))
            && Some(hash) != current
        {
            self.commit = Some(hash.to_owned());
        }
    }
}

fn match_position<'a>(
    matches: impl Iterator<Item = &'a str>,
    selected: Option<&str>,
) -> (usize, usize) {
    let mut count = 0;
    let mut current = 0;
    for hash in matches {
        count += 1;
        if current == 0 && Some(hash) == selected {
            current = count;
        }
    }
    (count, current)
}

impl GraphHit {
    fn pick<'a>(
        &self,
        mut matches: impl Iterator<Item = &'a str>,
        selected: Option<&str>,
    ) -> Option<&'a str> {
        let first = matches.next()?;
        let current = |hash| Some(hash) == selected;
        let adjacent = match self {
            Self::Previous => {
                // Stop before the first occurrence. From the first hit, wrap to the last.
                let wrap = current(first);
                matches.take_while(|&hash| wrap || !current(hash)).last()
            }
            Self::Next
                if selected.is_some() && (current(first) || matches.by_ref().any(current)) =>
            {
                matches.next()
            }
            Self::First | Self::Next => None,
        };
        Some(adjacent.unwrap_or(first))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_rows_keep_exact_unicode_prefixes_across_disclosures() {
        let picked = "архив/α β/🧭.md";
        let files = [
            json!({"path":picked,"added":3,"deleted":1}),
            json!({"path":"архив/α β/other.md","added":5,"deleted":2}),
            json!({"path":"архив/root.md","added":1,"deleted":0}),
            json!({"path":"архив","added":0,"deleted":4}),
        ];
        let collapsed = HashSet::from(["архив/α β".into()]);
        for (closed, ids) in [
            (
                None,
                vec![
                    "архив",
                    "архив/",
                    "архив/root.md",
                    "архив/α β/",
                    "архив/α β/other.md",
                    picked,
                ],
            ),
            (
                Some(&collapsed),
                vec!["архив", "архив/", "архив/root.md", "архив/α β/"],
            ),
        ] {
            let mut rows = Vec::new();
            assert_eq!(
                files_in(&files, "", 0, closed, Some(picked), &mut rows),
                (4, 9, 7)
            );
            let got: Vec<_> = rows.iter().map(|row| row.str("id")).collect();
            assert_eq!(got, ids);
            assert_eq!(rows[3]["label"], "α β");
            assert_eq!(rows[3]["expanded"], closed.is_none());
            assert_eq!(
                rows.iter().filter(|row| row.bool("selected")).count(),
                usize::from(closed.is_none()),
            );
        }
    }

    #[test]
    fn commit_file_groups_preserve_paths_and_selection_when_expanded() {
        let files = [
            json!({"path":"src/util/b.rs","status":"modified"}),
            json!({"path":"README.md","status":"added"}),
            json!({"path":"src/a.rs","status":"deleted"}),
        ];
        let mut rows = Vec::new();
        files_in(&files, "", 0, None, Some("src/util/b.rs"), &mut rows);
        let ids: Vec<_> = rows.iter().map(|row| row.str("id")).collect();
        assert_eq!(
            ids,
            [
                "README.md",
                "src/",
                "src/a.rs",
                "src/util/",
                "src/util/b.rs"
            ]
        );
        assert_eq!(rows[1]["expanded"], true);
        assert_eq!(rows[2]["strike"], true);
        assert_eq!(rows[4]["selected"], true);
    }

    #[test]
    fn collapsed_and_duplicate_files_count_even_without_their_own_row() {
        let files = [
            json!({"path":"a", "added":0, "deleted":2}),
            json!({"path":"a", "added":8, "deleted":4}),
            json!({"path":"src/x", "added":3, "deleted":1}),
            json!({"path":"src/y", "added":7}),
        ];
        for closed in [Default::default(), HashSet::from(["src".into()])] {
            let mut rows = Vec::new();
            assert_eq!(
                files_in(&files, "", 0, Some(&closed), None, &mut rows),
                (3, 11, 7)
            );
            assert_eq!(rows[0]["stats"], stats(0, 2));
            assert_eq!(rows.len(), if closed.is_empty() { 4 } else { 2 });
        }
    }

    #[test]
    fn commit_tree_keeps_both_sides_when_a_file_becomes_a_directory_or_back() {
        fn ids(rows: &[Value]) -> Vec<&str> {
            rows.iter().map(|row| row.str("id")).collect()
        }
        let host = Host::default();
        for (leaf_status, child_status) in [("deleted", "added"), ("added", "deleted")] {
            let leaf = json!({"path":"doc/guide","status":leaf_status});
            let child = json!({"path":"doc/guide/start.md","status":child_status});
            for files in [[&leaf, &child], [&child, &leaf]] {
                let mut rows = Vec::new();
                files_in(files, "", 0, None, Some("doc/guide"), &mut rows);
                assert_eq!(
                    ids(&rows),
                    ["doc/", "doc/guide", "doc/guide/", "doc/guide/start.md"]
                );
                assert_eq!(rows[1]["selected"], true);
                assert_eq!(rows[1]["strike"], leaf_status == "deleted");
                assert_eq!(rows[2]["expanded"], true);
                assert_eq!(rows[3]["strike"], child_status == "deleted");

                let mut git = Git {
                    commit: Some("commit".into()),
                    ..Git::default()
                };
                git.detail_file(&host, rows[1].str("id"), "select");
                git.detail_file(&host, rows[2].str("id"), "collapse");
                let picked = git.commit_files.get("commit").map(String::as_str);
                assert_eq!(picked, Some("doc/guide"));
                rows.clear();
                files_in(
                    files,
                    "",
                    0,
                    git.detail_folders.get("commit"),
                    picked,
                    &mut rows,
                );
                assert_eq!(ids(&rows), ["doc/", "doc/guide", "doc/guide/"]);
                assert_eq!(rows[1]["selected"], true);
                assert_eq!(rows[2]["expanded"], false);
            }
        }
    }

    #[test]
    fn commit_tree_keeps_folder_ids_disjoint_from_file_paths() {
        let files = [
            json!({"path":"src/readme.md","status":"modified"}),
            json!({"path":"dir:src","status":"added"}),
        ];
        let mut rows = Vec::new();
        let mut git = Git {
            commit: Some("commit".into()),
            ..Git::default()
        };
        files_in(
            &files,
            "",
            0,
            git.detail_folders.get("commit"),
            None,
            &mut rows,
        );

        let leaf = rows
            .iter()
            .find(|row| row.str("label") == "dir:src")
            .unwrap();
        let folder = rows.iter().find(|row| row.str("label") == "src").unwrap();
        assert_eq!(leaf.str("id"), "dir:src");
        assert_ne!(folder.str("id"), leaf.str("id"));

        let host = Host::default();
        git.detail_file(&host, folder.str("id"), "collapse");
        assert!(git.detail_folders["commit"].contains("src"));
        git.detail_file(&host, leaf.str("id"), "select");
        assert_eq!(
            git.commit_files.get("commit").map(String::as_str),
            Some("dir:src"),
        );
        assert!(git.detail_folders["commit"].contains("src"));
    }

    #[test]
    fn reopening_the_last_folder_releases_only_its_commit_state() {
        let host = Host::default();
        let mut git = Git::default();
        for commit in ["a", "b"] {
            git.commit = Some(commit.into());
            git.detail_file(&host, "src/", "collapse");
            git.detail_file(&host, "src/", "collapse");
            assert_eq!(git.detail_folders[commit].len(), 1);
        }

        // Select toggles the current inspector folder, not a namesake in
        // another commit; explicit expand is idempotent for a missing entry.
        git.detail_file(&host, "src/", "select");
        git.detail_file(&host, "src/", "expand");
        assert!(!git.detail_folders.contains_key("b"));
        assert!(git.detail_folders["a"].contains("src"));
        git.detail_file(&host, "src/", "select");
        assert!(git.detail_folders["b"].contains("src"));
    }

    #[test]
    fn graph_query_can_span_fields_and_keeps_unicode_lowercase() {
        let entries = [
            LogEntry::from(json!({
                "hash":"A", "summary":"Σ\nΟΣ", "author":"İK", "email":"a@localhost",
                "refs":[{"name":"unindexed-ref","kind":"tag"}]
            })),
            LogEntry::from(json!({
                "hash":"b", "summary":"short", "author":"X", "email":"b@localhost"
            })),
            LogEntry::from(json!({"hash":"C", "summary":"", "author":"é"})),
        ];
        for (graph_case, graph_query, expected) in [
            (false, "ος i\u{307}k", vec!["A"]),
            (false, "b SHORT x", vec!["b"]),
            (false, "(беЗ Описания) É", vec!["C"]),
            (true, "A Σ\nΟΣ", vec!["A"]),
            (true, "ΟΣ İK", vec!["A"]),
            (true, "ος i\u{307}k", vec![]),
            (true, "a@localhost", vec!["A"]),
            (false, "unindexed-ref", vec![]),
            (false, "", vec![]),
        ] {
            let mut query = GraphQuery::default();
            query.set(graph_query);
            if graph_case {
                query.toggle_case();
            }
            assert_eq!(query.matches(&entries).collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn graph_query_crosses_fields_when_ascii_and_unicode_entries_are_mixed() {
        let entries = [
            json!({"hash":"a", "summary":"Fix", "author":"ALICE"}),
            json!({"hash":"b", "summary":"Ж Fix", "author":"ALICE"}),
            json!({"hash":"c", "summary":"HotFIX", "author":"ALICE"}),
            json!({"hash":"d", "summary":"Fix", "author":"BOB"}),
        ]
        .map(LogEntry::from);
        let mut query = GraphQuery::default();
        query.set("FIX ALICE");
        assert_eq!(query.matches(&entries).collect::<Vec<_>>(), ["a", "b", "c"]);
        query.toggle_case();
        assert_eq!(query.matches(&entries).collect::<Vec<_>>(), ["c"]);
        query.set("Fix ALICE");
        assert_eq!(query.matches(&entries).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn graph_navigation_and_render_share_one_exact_search_of_loaded_rows() {
        let log = |rows: std::ops::Range<usize>| {
            let entries: Vec<_> = rows
                .map(|i| {
                    json!({"hash":format!("{i:040x}"),"summary":if i % 7 == 0 {
                    "Fix Σ"
                } else {
                    "Other"
                },"author":"TEAM"})
                })
                .collect();
            history_data::Log::from_page(json!({"entries":entries}))
        };
        let mut git = Git::default();
        git.graph.loaded = Some(log(0..256));
        git.graph_query.set("fix σ team");
        let host = Host::default();
        for (action, expected) in [
            (GraphHit::First, 0),
            (GraphHit::Next, 7),
            (GraphHit::Previous, 0),
            (GraphHit::Previous, 252),
            (GraphHit::Next, 0),
        ] {
            git.select_graph_hit(action);
            assert_eq!(
                git.commit.as_deref(),
                Some(format!("{expected:040x}").as_str())
            );
            git.graph_document(&host).unwrap();
        }
        assert_eq!(
            git.graph_query.examined.get(),
            257, // one first hit, then one indexed full render
            "the same graph was searched repeatedly"
        );

        git.graph
            .loaded
            .as_mut()
            .unwrap()
            .entries
            .extend(log(256..260).entries);
        git.select_graph_hit(GraphHit::Previous);
        assert_eq!(
            git.commit.as_deref(),
            Some(format!("{:040x}", 259).as_str())
        );
        git.graph_query.toggle_case();
        assert_eq!(
            git.graph_query
                .with_matches(git.graph.loaded.as_mut().unwrap(), |matches| matches
                    .count()),
            0
        );
        git.graph.loaded = Some(log(300..306));
        git.graph_query.toggle_case();
        git.select_graph_hit(GraphHit::First);
        assert_eq!(
            git.commit.as_deref(),
            Some(format!("{:040x}", 301).as_str())
        );
    }

    #[test]
    fn graph_search_keeps_dense_results_and_long_keys_bounded() {
        let rows: Vec<_> = (0..MAX_CACHED_HITS + 23)
            .map(|i| json!({"hash":format!("{i:x}"),"summary":"same word"}))
            .collect();
        let mut log = Log::from_page(json!({"entries":rows}));
        let mut query = GraphQuery::default();
        query.set("word");
        assert_eq!(
            query.with_matches(&mut log, |matches| match_position(matches, Some("2"))),
            (rows.len(), 3)
        );
        assert!(log.search_index.as_ref().unwrap().rows.is_none());
        // A second dense navigation only scans as far as its first answer.
        query.examined.set(0);
        assert_eq!(
            query.with_matches(&mut log, |matches| GraphHit::First.pick(matches, None)),
            Some("0")
        );
        assert_eq!(query.examined.get(), 1);

        query.set(&"x".repeat(MAX_CACHED_QUERY_BYTES + 1));
        assert_eq!(query.with_matches(&mut log, |matches| matches.count()), 0);
        assert!(log.search_index.is_none());
    }

    #[test]
    fn graph_match_navigation_uses_first_duplicate_and_keeps_wrap() {
        let hits = ["one", "two", "one", "", "last"];
        let p = |selected| match_position(hits.into_iter(), selected);
        use GraphHit::{First, Next, Previous};
        let n = |selected, hit: GraphHit| hit.pick(hits.into_iter(), selected);
        assert_eq!(p(Some("one")), (5, 1));
        assert_eq!(p(Some("")), (5, 4));
        assert_eq!(p(Some("missing")), (5, 0));
        assert_eq!(p(None), (5, 0));
        assert_eq!(n(Some("one"), Next), Some("two"));
        assert_eq!(n(Some("one"), Previous), Some("last"));
        assert_eq!(n(Some("two"), Previous), Some("one"));
        assert_eq!(n(Some(""), Next), Some("last"));
        assert_eq!(n(Some("last"), Next), Some("one"));
        assert_eq!(n(Some("missing"), Previous), Some("last"));
        assert_eq!(n(Some("missing"), Next), Some("one"));
        assert_eq!(n(None, Previous), Some("last"));
        assert_eq!(n(None, Next), Some("one"));
        assert_eq!(Next.pick(["d", "d", "f"].into_iter(), Some("d")), Some("d"));
        assert_eq!(
            Previous.pick(["d", "a", "d"].into_iter(), Some("d")),
            Some("d")
        );
        assert_eq!(n(Some(""), Previous), Some("one"));
        for dir in [First, Previous, Next] {
            assert_eq!(dir.pick([].into_iter(), None), None);
            assert_eq!(dir.pick(["x"].into_iter(), Some("x")), Some("x"));
        }
    }

    fn inspector_labels(commit: &Value) -> Vec<String> {
        let inspector = Git::default().commit_inspector(commit);
        inspector
            .list("children")
            .iter()
            .flat_map(|node| std::iter::once(node).chain(node.list("children")))
            .filter_map(|node| node.opt_str("text").map(str::to_owned))
            .collect()
    }

    #[test]
    fn commit_inspector_uses_the_file_list_scope_not_the_patch_scope() {
        let mut commit = json!({"files_truncated":false, "truncated":true,
            "files":[{"path":"notes.txt", "added":6, "deleted":0}]});
        let complete = inspector_labels(&commit).join("\n");
        assert!(complete.contains("1 изменённых файлов"));
        assert!(complete.contains("+6\n−0"));
        assert!(!complete.contains("Статистика строк неполная."));

        commit["files_truncated"] = json!(true);
        commit["truncated"] = json!(false);
        let partial = inspector_labels(&commit).join("\n");
        assert!(partial.contains("Показано файлов: 1 (список неполный)"));
        assert!(!partial.contains("1 изменённых файлов"));
        assert!(partial.contains("+6\n−0"));
        assert!(partial.contains("Статистика строк неполная."));
    }

    #[test]
    fn commit_inspector_distinguishes_missing_line_counts_from_zero() {
        let mut commit = json!({"files_truncated":false,
            "files":[{"path":"binary.img", "added":null, "deleted":null}]});
        let unsupported = inspector_labels(&commit).join("\n");
        assert!(unsupported.contains("1 изменённых файлов"));
        assert!(unsupported.contains("Построчная статистика недоступна."));
        assert!(!unsupported.contains("+0\n−0"));

        commit["files"]
            .as_array_mut()
            .unwrap()
            .push(json!({"path":"renamed.txt", "status":"renamed", "added":0, "deleted":0}));
        let mixed = inspector_labels(&commit).join("\n");
        assert!(mixed.contains("2 изменённых файлов"));
        assert!(mixed.contains("+0\n−0"));
        assert!(mixed.contains("Статистика строк неполная."));

        let empty = inspector_labels(&json!({"files_truncated":true, "files":[]})).join("\n");
        assert!(empty.contains("Показано файлов: 0 (список неполный)"));
        assert!(!empty.contains("+0\n−0"));
    }
}

#[test]
fn normalized_graph_query_is_owned_by_the_current_spelling() {
    let mut q = GraphQuery::default();
    q.set("ΟDΟΣ İ");
    q.toggle_case();
    assert_eq!(q.needle(), "ΟDΟΣ İ");
    assert!(q.folded.get().is_none());
    q.toggle_case();
    assert_eq!(q.needle(), "οdος i\u{307}");
    let first = q.needle().as_ptr();
    q.toggle_case();
    assert_eq!(q.needle(), "ΟDΟΣ İ");
    q.toggle_case();
    q.set("ΟDΟΣ İ");
    assert_eq!(first, q.needle().as_ptr());
    q.set("different");
    assert!(q.folded.get().is_none());
    assert_eq!(q.needle().as_ptr(), q.text.as_ptr());
    assert_eq!(q.folded.get(), Some(&None));
}
