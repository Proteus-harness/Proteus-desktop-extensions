// Адаптировано из Zed: crates/git_ui/src/git_graph.rs (render_commit_detail_panel, render_search_bar)
//! Graph document and its selection inspector. Native controls own columns,
//! disclosures, tree navigation, scrolling and document preview behavior.
use crate::history_data::{self, LogEntry};
use crate::inline_list::InlineList;
use crate::model::line_counts;
use crate::widgets::{danger, icon_button, status_icon};
use crate::{Git, history};
use proteus_extension::ui::{
    Node, bar, button, disclosure, divider, empty, fill, note, person, search, spacer, split,
    stats, text, tree,
};
use proteus_extension::{Host, Result, Value, ValueExt, json};
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;

fn files_in<'a>(
    files: impl IntoIterator<Item = &'a Value>,
    prefix: &str,
    depth: usize,
    hash: &str,
    closed: &std::collections::HashSet<String>,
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
            // Reserve the descendant separator in the same path buffer.
            let mut path = String::with_capacity(prefix.len() + name.len() + 1);
            path.push_str(prefix);
            path.push_str(name);
            let expanded = closed.is_empty() || !closed.contains(&format!("{hash}:{path}"));
            // Git file paths have no trailing slash. The folder row owns
            // the same disjoint identity used as its descendant prefix.
            path.push('/');
            rows.push(json!({"id":path,"label":name,"depth":depth,"expanded":expanded}));
            if expanded {
                let (n, a, d) = files_in(
                    items.iter().copied(),
                    &path,
                    depth + 1,
                    hash,
                    closed,
                    picked,
                    rows,
                );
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
            let status = file.str("status");
            let (icon, tone) = status_icon(status);
            let mut entry = json!({"id":leaf_path,"label":name,"depth":depth,"icon":icon,"icon_tone":tone,"selected":picked == Some(leaf_path),"strike":status=="deleted","hint":leaf_path});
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
}

impl GraphQuery {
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

    fn matches<'a>(&'a self, entries: &'a [LogEntry]) -> impl Iterator<Item = &'a str> {
        let query = self.needle();
        // Only a literal space can cross the separator between commit fields.
        let separate_fields = self.case_sensitive && !query.contains(' ');
        // Other searches keep full-text Unicode casing and cross-field matches.
        // One scratch buffer serves all commits examined by this search.
        let mut text = String::new();
        entries
            .iter()
            .take(if query.is_empty() { 0 } else { entries.len() })
            .filter(move |e| {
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
            .map(LogEntry::hash)
    }
}

pub(super) enum GraphHit {
    First,
    Previous,
    Next,
}

impl Git {
    pub(crate) fn graph_document(&mut self, host: &Host) -> Result<Vec<Value>> {
        let log = self.graph.load(host)?;
        if log.entries.is_empty() {
            return Ok(vec![empty("Коммитов нет")]);
        }
        let (count, current) = match_position(
            self.graph_query.matches(&log.entries),
            self.commit.as_deref(),
        );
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
        let rows = history::rows(&log.entries, self.commit.as_deref());
        left.push(history::widget("graph", "graph_log", rows));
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
            hash,
            &self.detail_folders,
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
            person(
                commit.str("author"),
                &history_data::commit_time(commit.f64("time")),
            )
            .maybe(
                "github_user_id",
                history_data::github_id(commit.str("email")).map(|id| id.get()),
            ),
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
            let key = format!("{hash}:{path}");
            let open = match event {
                "expand" => true,
                "collapse" => false,
                "select" => self.detail_folders.contains(&key),
                _ => return,
            };
            if open {
                self.detail_folders.remove(&key);
            } else {
                self.detail_folders.insert(key);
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
        let Some(log) = &self.graph.loaded else {
            return;
        };
        let current = self.commit.as_deref();
        if let Some(hash) = hit.pick(self.graph_query.matches(&log.entries), current)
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
    fn commit_file_groups_preserve_paths_and_selection_when_expanded() {
        let files = [
            json!({"path":"src/util/b.rs","status":"modified"}),
            json!({"path":"README.md","status":"added"}),
            json!({"path":"src/a.rs","status":"deleted"}),
        ];
        let mut rows = Vec::new();
        files_in(
            &files,
            "",
            0,
            "commit",
            &Default::default(),
            Some("src/util/b.rs"),
            &mut rows,
        );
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
        for closed in [
            Default::default(),
            std::collections::HashSet::from(["c:src".into()]),
        ] {
            let mut rows = Vec::new();
            assert_eq!(
                files_in(&files, "", 0, "c", &closed, None, &mut rows),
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
                files_in(
                    files,
                    "",
                    0,
                    "commit",
                    &Default::default(),
                    Some("doc/guide"),
                    &mut rows,
                );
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
                    "commit",
                    &git.detail_folders,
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
            "commit",
            &git.detail_folders,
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
        assert!(git.detail_folders.contains("commit:src"));
        git.detail_file(&host, leaf.str("id"), "select");
        assert_eq!(
            git.commit_files.get("commit").map(String::as_str),
            Some("dir:src"),
        );
        assert!(git.detail_folders.contains("commit:src"));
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
