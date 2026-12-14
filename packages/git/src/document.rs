//! Document tabs: a working tree diff, all changes, a commit and the commit graph.

use proteus_extension::ui::{
    Node, button, confirm, diff, fill, muted, note, row, spacer, stack, text,
};
use proteus_extension::{Host, Value, ValueExt, json};

use crate::model::{self, Document};
use crate::widgets::{danger, icon_button, stage_action};
use crate::{Git, history_data};

pub(super) fn diff_info(data: &Value, entry: Option<&Value>) -> Value {
    let message = match data.str("kind") {
        "binary" => Some("Двоичный файл"),
        "too_large" => Some("Diff превышает предел 512 КБ"),
        "unavailable" => Some("Diff недоступен"),
        _ => None,
    };
    json!({"path": data.str("path"), "status": entry.map(|entry| entry.str("status")).unwrap_or(""),
           "message": message})
}

fn single_patch(id: &str, patch: &str, data: &Value, entry: Option<&Value>) -> Value {
    let file = diff_info(data, entry);
    diff(id, patch).with("files", Value::Array(vec![file]))
}

impl Git {
    pub fn document(
        &mut self,
        host: &Host,
        view: &str,
        document: &Document<'_>,
    ) -> proteus_extension::Result<Value> {
        let notice = self.error.as_ref().map(danger);
        let body = match document {
            Document::Diff(path) => self.diff_document(host, path),
            Document::Changes => self.changes_document(host, view),
            Document::Commit(hash) => self.commit_document(host, hash),
            Document::Graph => self.graph_document(host),
        };
        let mut children = match body {
            Ok(children) => children,
            Err(error) if error.is::<proteus_extension::HttpPending>() => return Err(error),
            Err(error) => return Ok(fill(notice.into_iter().chain([danger(error)]).collect())),
        };
        if let Some(notice) = notice {
            children.insert(0, notice);
        }
        Ok(fill(children))
    }

    fn diff_document(&mut self, host: &Host, path: &str) -> proteus_extension::Result<Vec<Value>> {
        let entry = self
            .changes
            .list("entries")
            .iter()
            .find(|entry| entry.str("path") == path);
        let diff = self.diffs.read_patch(
            host,
            path,
            entry.and_then(|entry| entry.opt_str("revision")),
        )?;
        let mut header = Vec::with_capacity(4);
        header.push(spacer());
        if let Some(entry) = entry {
            header.push(stage_action(button, path, model::staging(entry)));
            let (label, action, title) = if model::untracked(entry) {
                ("Удалить", "trash", "Удалить")
            } else {
                ("Отменить", "discard", "Отменить изменения в")
            };
            let ask = confirm(&format!("{title} `{}`?", model::name(path)))
                .with("message", "Это нельзя отменить.")
                .with("ok", label)
                .with("danger", true);
            header.push(
                button(label, action)
                    .with("value", json!([path]))
                    .with("variant", "ghost")
                    .with("icon", "undo-2")
                    .with("confirm", ask),
            );
        }
        header.push(icon_button("copy", "copy", path, "Копировать путь"));
        let data = diff.data();
        Ok(vec![
            row(header),
            single_patch("diff", data.str("patch"), data, entry).with("file_in_tab", true),
        ])
    }

    fn commit_document(
        &mut self,
        host: &Host,
        hash: &str,
    ) -> proteus_extension::Result<Vec<Value>> {
        // Finish both reads before allocating the header and commit body.
        // A selected file needs its own patch, never the aggregate one.
        let (snapshot, picked) = match self.commit_files.get(hash).cloned() {
            Some(path) => {
                let snapshot = self.commit_inspector_data(host, hash)?;
                let diff = self.commit_diff(host, snapshot.fields.str("hash"), &path)?;
                (snapshot, Some((path, diff)))
            }
            None => (self.commit_details(host, hash)?, None),
        };
        let commit = &snapshot.fields;
        let full = commit.str("hash");
        let mut meta = vec![
            proteus_extension::ui::person(
                commit.str("author"),
                &format!(
                    "{}  ·  {}",
                    commit.str("email"),
                    history_data::commit_time(commit.f64("time"))
                ),
            )
            .with("inline", true)
            .maybe(
                "github_user_id",
                history_data::github_id(commit.str("email")).map(|id| id.get()),
            ),
            spacer(),
            text(commit.str("short")).with("mono", true),
            icon_button("copy", "copy", full, "Копировать хеш"),
        ];
        for parent in commit.list("parents").iter().filter_map(Value::as_str) {
            let short: String = parent.chars().take(7).collect();
            meta.push(
                button(&short, "open_commit")
                    .with("value", parent)
                    .with("variant", "ghost")
                    .with("icon", "git-commit-horizontal")
                    .with("hint", "Открыть родительский коммит"),
            );
        }
        let mut header = vec![text(history_data::summary(commit)).with("size", "large")];
        let body = commit.str("body");
        if !body.is_empty() {
            header.push(muted(body));
        }
        let files = commit.list("files");
        let truncated = picked.is_none() && commit.bool("truncated");
        let partial_list = picked.is_none() && commit.bool("files_truncated");
        if picked.is_some() {
            meta.push(
                button("All Files", "all_commit_files")
                    .with("variant", "ghost")
                    .with("hint", "Показать изменения всех файлов этого коммита"),
            );
        }
        header.push(row(meta));
        let patch = match picked {
            Some((path, diff)) => single_patch(
                "commit-patch",
                diff.patch(),
                &diff.fields,
                files.iter().find(|file| file.str("path") == path),
            ),
            None => diff("commit-patch", snapshot.patch()).with("files", files.iter().map(|file| {
                let message = if truncated {
                    Some("Выберите файл в дереве графа коммитов")
                } else if file.at("added").is_null() { Some("Двоичный файл") } else { None };
                json!({"path":file.str("path"), "status":file.str("status"), "message":message})
            }).collect::<Vec<_>>()),
        };
        let mut children = vec![stack(header)];
        if partial_list {
            children.push(note("Список файлов коммита неполный."));
        }
        if truncated {
            children.push(row(vec![
                note("Общий diff обрезан: выберите файл в графе"),
                button("Commit Graph", "graph")
                    .with("value", full)
                    .with("variant", "ghost"),
            ]));
        }
        children.push(patch);
        Ok(children)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::WorkingDiff;
    use std::sync::Arc;

    #[test]
    fn aggregate_keeps_file_order_and_separators_across_empty_and_missing_text() {
        let mut git = Git::default();
        let mut entries = Vec::new();
        for (index, patch) in [
            None,
            Some(""),
            Some(""),
            Some("+λ"),
            Some(""),
            None,
            Some("-x\r\n"),
        ]
        .into_iter()
        .enumerate()
        {
            let path = index.to_string();
            entries.push(json!({"path":path, "status":"modified"}));
            git.diffs.insert(
                path.clone(),
                WorkingDiff::shared(json!({"path":path, "patch":patch})),
            );
        }
        git.changes = Arc::new(json!({"entries":entries}));
        let body = git.changes_document(&Host::default(), "test").unwrap();
        assert_eq!(body[1]["patch"], "\n+λ\n-x\r\n");
        let files = body[1].list("files");
        assert_eq!(files.len(), 7);
        for (index, file) in files.iter().enumerate() {
            assert_eq!(file["path"], index.to_string());
        }
    }

    #[test]
    fn truncated_changes_do_not_present_loaded_files_as_the_whole_worktree() {
        let mut git = Git::default();
        let patch =
            json!({"kind":"text","path":"demo.txt","patch":"+report\n","revision":"fixture"});
        git.diffs
            .insert("demo.txt".into(), WorkingDiff::shared(patch));
        git.changes = Arc::new(json!({
            "repository": true, "truncated": true, "added": 1, "deleted": 0,
            "entries": [{"path":"demo.txt", "status":"modified"}]
        }));
        let body = git.changes_document(&Host::default(), "test").unwrap();
        assert_eq!(body[0]["children"][0]["text"], "Загружено изменений: 1");
        assert_eq!(body[1]["text"], "Список изменений неполный.");
        assert_eq!(body[2]["files"][0]["path"], "demo.txt");
        assert_eq!(body[2]["patch"], "+report\n");

        git.changes = Arc::new(json!({"repository": true, "truncated": true, "entries": []}));
        let empty = git.changes_document(&Host::default(), "test").unwrap();
        assert_eq!(empty[0]["children"][0]["text"], "Загружено изменений: 0");
        assert_eq!(empty[1]["text"], "Список изменений неполный.");
    }
}
