//! Document tabs: a working tree diff, all changes, a commit and the commit graph.

use std::rc::Rc;
use std::sync::Arc;

use proteus_extension::ui::{
    Node, button, confirm, diff, diff_owned, fill, muted, note, row, spacer, stack, text,
};
use proteus_extension::{Host, Value, ValueExt, json};

use crate::cache::WorkingDiff;
use crate::model::{self, Document};
use crate::widgets::{danger, icon_button, stage_action};
use crate::{Git, history_data};

/// Files whose diffs the changes document reads at most.
const CHANGES_LIMIT: usize = 40;
/// Encoded patch/file payload, leaving ample headroom for the 16 MiB frame's
/// envelope and other nodes. This is a wire-byte budget, including escaping.
const CHANGES_BYTES: usize = 4 * 1024 * 1024;

fn diff_info(data: &Value, entry: Option<&Value>) -> Value {
    let message = match data.str("kind") {
        "binary" => Some("Двоичный файл"),
        "too_large" => Some("Diff превышает предел 512 КБ"),
        "unavailable" => Some("Diff недоступен"),
        _ => None,
    };
    json!({"path": data.str("path"), "status": entry.map(|entry| entry.str("status")).unwrap_or(""),
           "message": message})
}

fn patch_view(id: &str, data: &Value, entry: Option<&Value>) -> Value {
    single_patch(id, data.str("patch"), diff_info(data, entry))
}

fn single_patch(id: &str, patch: &str, file: Value) -> Value {
    diff(id, patch).with("files", Value::Array(vec![file]))
}

impl Git {
    pub fn document(
        &mut self,
        host: &Host,
        document: &Document<'_>,
    ) -> proteus_extension::Result<Value> {
        let mut children = Vec::new();
        children.extend(self.error.as_ref().map(danger));
        let body = match document {
            Document::Diff(path) => self.diff_document(host, path),
            Document::Changes => self.changes_document(host),
            Document::Commit(hash) => self.commit_document(host, hash),
            Document::Graph => self.graph_document(host),
        };
        match body {
            Ok(body) => children.extend(body),
            Err(error) if error.is::<proteus_extension::HttpPending>() => return Err(error),
            Err(error) => children.push(danger(error)),
        }
        Ok(fill(children))
    }

    fn working_diff(
        &mut self,
        host: &Host,
        path: &str,
        admit: bool,
    ) -> proteus_extension::Result<Rc<WorkingDiff>> {
        if let Some(diff) = self.diffs.get(path) {
            return Ok(diff);
        }
        let diff =
            WorkingDiff::shared(host.deferred_shared_api("/workspace/diff", &[("path", path)])?);
        // A null token means the source changed during the read, or the
        // filesystem cannot provide a usable revision. Show it once only.
        if admit && diff.data().opt_str("revision").is_some() {
            self.diffs.insert(path.to_owned(), Rc::clone(&diff));
        }
        Ok(diff)
    }

    fn diff_document(&mut self, host: &Host, path: &str) -> proteus_extension::Result<Vec<Value>> {
        // A deferred read may suspend the render. Resolve it before scanning
        // the status and building controls that cannot be shown yet.
        let diff = self.working_diff(host, path, true)?;
        let entry = self
            .changes
            .list("entries")
            .iter()
            .find(|entry| entry.str("path") == path);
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
        Ok(vec![row(header), patch_view("diff", diff.data(), entry)])
    }

    fn changes_document(&mut self, host: &Host) -> proteus_extension::Result<Vec<Value>> {
        let changes = Arc::clone(&self.changes);
        let entries = changes.list("entries");
        let truncated = changes.bool("truncated");
        let (added, deleted) = (
            changes.i64("added").unwrap_or(0),
            changes.i64("deleted").unwrap_or(0),
        );
        let count = if truncated {
            "Загружено изменений"
        } else {
            "Изменения"
        };
        let lines = if truncated {
            format!("По загруженным: +{added} −{deleted}")
        } else {
            format!("+{added} −{deleted}")
        };
        const INCOMPLETE: &str = "Список изменений неполный.";
        let header = row(vec![
            text(format!("{count}: {}", entries.len())),
            note(lines),
            spacer(),
            icon_button("refresh-cw", "diff_all", Value::Null, "Обновить"),
        ]);
        if entries.is_empty() {
            let message = if truncated {
                INCOMPLETE
            } else {
                "Нет изменений для коммита"
            };
            return Ok(vec![header, muted(message)]);
        }
        // A deferred read may suspend this render once per missing file.
        // Keep handles, not a growing patch that each retry would throw away.
        let mut parts = Vec::new();
        let mut patch_len = 0;
        let mut files = Vec::new();
        let mut bytes = 0;
        let retained = self.diffs.entry_limit();
        // Sequential passes over more paths than the cache can hold otherwise
        // evict the entire previous pass before reaching its hits. Reuse any
        // valid hit, but admit at most one fixed prefix without growing the cache.
        // Keep the old behavior for malformed snapshots repeating a path.
        let wide = entries.len().min(CHANGES_LIMIT) > retained && {
            let mut paths = std::collections::HashSet::new();
            entries
                .iter()
                .take(CHANGES_LIMIT)
                .all(|entry| paths.insert(entry.str("path")))
        };
        for (index, entry) in entries.iter().take(CHANGES_LIMIT).enumerate() {
            let diff = self.working_diff(host, entry.str("path"), !wide || index < retained)?;
            let file = diff_info(diff.data(), Some(entry));
            let text = diff.data().opt_str("patch");
            // Newline, array punctuation and conservative per-file slack.
            let overhead = (CHANGES_BYTES - bytes)
                .checked_sub(32)
                .and_then(|limit| crate::cache::encoded_bytes(&file, limit))
                .map(|size| size + 32);
            let patch_bytes = overhead
                .and_then(|size| (CHANGES_BYTES - bytes).checked_sub(size))
                .and_then(|limit| diff.encoded_patch_bytes(limit));
            let Some(cost) = overhead
                .zip(patch_bytes)
                .and_then(|(file, patch)| file.checked_add(patch))
            else {
                break;
            };
            bytes += cost;
            files.push(file);
            if let Some(text) = text
                && (!text.is_empty() || parts.is_empty())
            {
                // A leading empty patch contributes one newline. Later empty
                // patches follow an already terminated prefix.
                let newline = !text.ends_with('\n');
                patch_len += text.len() + usize::from(newline);
                parts.push((diff, newline));
            }
        }
        let mut patch = String::with_capacity(patch_len);
        for (part, newline) in parts {
            patch.push_str(part.data().str("patch"));
            if newline {
                patch.push('\n');
            }
        }
        let mut children = vec![header];
        if truncated {
            children.push(note(INCOMPLETE));
        }
        if entries.len() > files.len() {
            let scope = if truncated {
                " загруженных"
            } else {
                ""
            };
            children.push(note(format!(
                "Показаны первые {} файлов из {}{scope} (предел объёма или числа файлов)",
                files.len(),
                entries.len()
            )));
        }
        children.push(diff_owned("changes", patch).with("files", files));
        Ok(children)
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
            note(format!(
                "{} <{}>  ·  {}",
                commit.str("author"),
                commit.str("email"),
                history_data::commit_time(commit.f64("time"))
            )),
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
                diff_info(
                    &diff.fields,
                    files.iter().find(|file| file.str("path") == path),
                ),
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
        let body = git.changes_document(&Host::default()).unwrap();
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
        let body = git.changes_document(&Host::default()).unwrap();
        assert_eq!(body[0]["children"][0]["text"], "Загружено изменений: 1");
        assert_eq!(body[1]["text"], "Список изменений неполный.");
        assert_eq!(body[2]["files"][0]["path"], "demo.txt");
        assert_eq!(body[2]["patch"], "+report\n");

        git.changes = Arc::new(json!({"repository": true, "truncated": true, "entries": []}));
        let empty = git.changes_document(&Host::default()).unwrap();
        assert_eq!(empty[0]["children"][0]["text"], "Загружено изменений: 0");
        assert_eq!(empty[1]["text"], "Список изменений неполный.");
    }
}
