// Адаптировано из Zed: crates/git_ui/src/git_graph.rs (render_commit_detail_panel, render_search_bar)
//! Graph document and its selection inspector. Native controls own columns,
//! disclosures, tree navigation, scrolling and document preview behavior.
use crate::history_data::{self, LogEntry};
use crate::model::line_counts;
use crate::widgets::{danger, icon_button, status_icon};
use crate::{Git, history};
use proteus_extension::ui::{
    Node, bar, button, disclosure, divider, empty, fill, note, person, search, spacer, split,
    stats, text, tree,
};
use proteus_extension::{Host, Result, Value, ValueExt, json};
use std::cell::OnceCell;
use std::collections::{BTreeMap, btree_map::Entry};
use std::fmt::Write as _;

// Most leaf groups contain only one file. Keep that reference inline.
enum FileGroup<'a> {
    One(&'a Value),
    Many(Vec<&'a Value>),
}

fn files_in<'a>(
    files: impl IntoIterator<Item = &'a Value>,
    prefix: &str,
    depth: usize,
    hash: &str,
    closed: &std::collections::HashSet<String>,
    picked: Option<&str>,
    rows: &mut Vec<Value>,
) {
    // A diff can remove a file and add descendants under the same name
    // (or the reverse). File and directory occupy distinct row identities.
    let mut groups = BTreeMap::<(&str, bool), FileGroup<'_>>::new();
    for file in files {
        let Some(relative) = file.str("path").strip_prefix(prefix) else {
            continue;
        };
        let key = match relative.split_once('/') {
            Some((directory, _)) => (directory, true),
            None => (relative, false),
        };
        match groups.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(FileGroup::One(file));
            }
            Entry::Occupied(mut entry) => {
                let group = entry.get_mut();
                match group {
                    FileGroup::One(first) => {
                        let mut files = Vec::with_capacity(4);
                        files.extend([*first, file]);
                        *group = FileGroup::Many(files);
                    }
                    FileGroup::Many(files) => files.push(file),
                }
            }
        }
    }
    for ((name, directory), group) in groups {
        let items = match &group {
            FileGroup::One(file) => std::slice::from_ref(file),
            FileGroup::Many(files) => files.as_slice(),
        };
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
                files_in(
                    items.iter().copied(),
                    &path,
                    depth + 1,
                    hash,
                    closed,
                    picked,
                    rows,
                );
            }
        } else if let Some(file) = items.first() {
            let leaf_path = file.str("path");
            let status = file.str("status");
            let (icon, tone) = status_icon(status);
            let mut entry = json!({"id":leaf_path,"label":name,"depth":depth,"icon":icon,"icon_tone":tone,"selected":picked == Some(leaf_path),"strike":status=="deleted","hint":leaf_path});
            if let Some((a, d)) = line_counts(file) {
                entry["stats"] = stats(a, d);
            }
            rows.push(entry);
        }
    }
}

/// Keep the spelling typed into the search box. Only a case-insensitive
/// search needs its Unicode lowercase form, shared across renders and navigation.
#[derive(Default)]
pub(super) struct GraphQuery {
    text: String,
    folded: OnceCell<Option<String>>,
}

impl From<&str> for GraphQuery {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            folded: OnceCell::new(),
        }
    }
}

impl GraphQuery {
    pub(super) fn set(&mut self, text: &str) {
        if self.text != text {
            *self = Self::from(text);
        }
    }

    fn needle(&self, case: bool) -> &str {
        if case {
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

    fn matches<'a>(&'a self, entries: &'a [LogEntry], case: bool) -> impl Iterator<Item = &'a str> {
        let query = self.needle(case);
        // Only a literal space can cross the separator between commit fields.
        let separate_fields = case && !query.contains(' ');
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
                if !case {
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

impl Git {
    pub(crate) fn graph_document(&mut self, host: &Host) -> Result<Vec<Value>> {
        self.ensure_history(host, true)?;
        let log = self.graph.as_ref().expect("graph history was loaded");
        if log.entries.is_empty() {
            return Ok(vec![empty("Коммитов нет")]);
        }
        let (count, current) = match_position(
            self.graph_query.matches(&log.entries, self.graph_case),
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
                .with("selected", self.graph_case)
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
        files_in(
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
        let (counted, added, deleted) = files
            .iter()
            .filter_map(line_counts)
            .fold((0, 0, 0), |(counted, added, deleted), (a, d)| {
                (counted + 1, added + a, deleted + d)
            });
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
    pub(crate) fn graph_search(&mut self) {
        let entries = self
            .graph
            .as_ref()
            .map(|g| g.entries.as_slice())
            .unwrap_or(&[]);
        let first = self
            .graph_query
            .matches(entries, self.graph_case)
            .next()
            .map(str::to_owned);
        if let Some(first) = first {
            self.commit = Some(first);
        }
    }

    pub(crate) fn graph_find(&mut self, previous: bool) {
        let entries = self
            .graph
            .as_ref()
            .map(|g| g.entries.as_slice())
            .unwrap_or(&[]);
        let next = adjacent_match(
            self.graph_query.matches(entries, self.graph_case),
            self.commit.as_deref(),
            previous,
        )
        .map(str::to_owned);
        if let Some(next) = next {
            self.commit = Some(next);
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

fn adjacent_match<'a>(
    mut matches: impl Iterator<Item = &'a str>,
    selected: Option<&str>,
    previous: bool,
) -> Option<&'a str> {
    let first = matches.next()?;
    if previous {
        // Before the first occurrence, or the last hit when wrapping or absent.
        let wrap = Some(first) == selected;
        let mut target = first;
        for hash in matches {
            if !wrap && Some(hash) == selected {
                break;
            }
            target = hash;
        }
        Some(target)
    } else {
        let is_current = |hash| Some(hash) == selected;
        let found = selected.is_some() && (is_current(first) || matches.by_ref().any(is_current));
        Some(if found {
            matches.next().unwrap_or(first)
        } else {
            first
        })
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
            let git = Git {
                graph_case,
                graph_query: graph_query.into(),
                ..Git::default()
            };
            assert_eq!(
                git.graph_query
                    .matches(&entries, git.graph_case)
                    .collect::<Vec<_>>(),
                expected
            );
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
        let mut git = Git {
            graph_query: "FIX ALICE".into(),
            ..Git::default()
        };
        assert_eq!(
            git.graph_query
                .matches(&entries, git.graph_case)
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        git.graph_case = true;
        assert_eq!(
            git.graph_query
                .matches(&entries, git.graph_case)
                .collect::<Vec<_>>(),
            ["c"]
        );
    }

    #[test]
    fn graph_match_navigation_uses_first_duplicate_and_keeps_wrap() {
        let hits = ["one", "two", "one", "", "last"];
        let p = |selected| match_position(hits.into_iter(), selected);
        let n = |selected, previous| adjacent_match(hits.into_iter(), selected, previous);
        assert_eq!(p(Some("one")), (5, 1));
        assert_eq!(p(Some("")), (5, 4));
        assert_eq!(p(Some("missing")), (5, 0));
        assert_eq!(p(None), (5, 0));
        assert_eq!(n(Some("one"), false), Some("two"));
        assert_eq!(n(Some("one"), true), Some("last"));
        assert_eq!(n(Some("two"), true), Some("one"));
        assert_eq!(n(Some(""), false), Some("last"));
        assert_eq!(n(Some("last"), false), Some("one"));
        assert_eq!(n(Some("missing"), true), Some("last"));
        assert_eq!(n(Some("missing"), false), Some("one"));
        assert_eq!(n(None, true), Some("last"));
        assert_eq!(n(None, false), Some("one"));
        assert_eq!(
            adjacent_match(["d", "d", "f"].into_iter(), Some("d"), false),
            Some("d")
        );
        assert_eq!(
            adjacent_match(["d", "a", "d"].into_iter(), Some("d"), true),
            Some("d")
        );
        assert_eq!(n(Some(""), true), Some("one"));
        for dir in [true, false] {
            assert_eq!(adjacent_match([].into_iter(), None, dir), None);
            assert_eq!(adjacent_match(["x"].into_iter(), Some("x"), dir), Some("x"));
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
    let mut q = GraphQuery::from("ΟDΟΣ İ");
    assert_eq!(q.needle(true), "ΟDΟΣ İ");
    assert!(q.folded.get().is_none());
    assert_eq!(q.needle(false), "οdος i\u{307}");
    let first = q.needle(false).as_ptr();
    q.set("ΟDΟΣ İ");
    assert_eq!(first, q.needle(false).as_ptr());
    q.set("different");
    assert!(q.folded.get().is_none());
    assert_eq!(q.needle(false).as_ptr(), q.text.as_ptr());
    assert_eq!(q.folded.get(), Some(&None));
}
