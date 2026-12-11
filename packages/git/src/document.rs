//! Document tabs: a working tree diff, all changes, a commit and the commit graph.

use std::rc::Rc;

use proteus_extension::ui::{
    Node, button, confirm, diff, fill, muted, note, row, spacer, stack, text,
};
use proteus_extension::{Host, Value, ValueExt, json};

use crate::model::{self, Document, Staging};
use crate::widgets::{danger, icon_button};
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
    diff(id, data.str("patch")).with("files", Value::Array(vec![diff_info(data, entry)]))
}

fn aggregate_patch(patch: String) -> Value {
    // Tighten the already-owned join before moving it into the widget.
    // A borrowed replacement would keep both full strings live at once.
    let patch = String::from(patch.into_boxed_str());
    let mut widget = diff("changes", "");
    *widget
        .get_mut("patch")
        .expect("diff widget has a patch slot") = Value::String(patch);
    widget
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
    ) -> proteus_extension::Result<Rc<Value>> {
        if let Some(diff) = self.diffs.get(path) {
            return Ok(diff);
        }
        let diff = Rc::new(host.deferred_api("/workspace/diff", &[("path", path)])?);
        // A null token means the source changed during the read, or the
        // filesystem cannot provide a usable revision. Show it once only.
        if admit && diff.opt_str("revision").is_some() {
            self.diffs.insert(path.to_owned(), Rc::clone(&diff));
        }
        Ok(diff)
    }

    fn diff_document(&mut self, host: &Host, path: &str) -> proteus_extension::Result<Vec<Value>> {
        let changes = Rc::clone(&self.changes);
        let entry = changes
            .list("entries")
            .iter()
            .find(|entry| entry.str("path") == path);
        let mut header = Vec::new();
        if let Some(entry) = entry {
            header.push(spacer());
            match model::staging(entry) {
                Staging::Staged => header.push(
                    button("Unstage", "unstage")
                        .with("value", json!([path]))
                        .with("icon", "minus"),
                ),
                _ => header.push(
                    button("Stage", "stage")
                        .with("value", json!([path]))
                        .with("icon", "plus"),
                ),
            }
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
        } else {
            header.push(spacer());
        }
        header.push(icon_button("copy", "copy", path, "Копировать путь"));
        let diff = self.working_diff(host, path, true)?;
        Ok(vec![row(header), patch_view("diff", &diff, entry)])
    }

    fn changes_document(&mut self, host: &Host) -> proteus_extension::Result<Vec<Value>> {
        let changes = Rc::clone(&self.changes);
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
        let mut patch = String::new();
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
            let data = self.working_diff(host, entry.str("path"), !wide || index < retained)?;
            let file = diff_info(&data, Some(entry));
            let text = data.opt_str("patch");
            // Newline, array punctuation and conservative per-file slack.
            let overhead = (CHANGES_BYTES - bytes)
                .checked_sub(32)
                .and_then(|limit| crate::cache::encoded_bytes(&file, limit))
                .map(|size| size + 32);
            let patch_bytes = overhead
                .and_then(|size| (CHANGES_BYTES - bytes).checked_sub(size))
                .and_then(|limit| self.diffs.encoded_patch_bytes(&data, limit));
            let Some(cost) = overhead
                .zip(patch_bytes)
                .and_then(|(file, patch)| file.checked_add(patch))
            else {
                break;
            };
            bytes += cost;
            files.push(file);
            if let Some(text) = text {
                patch.push_str(text);
                if !patch.ends_with('\n') {
                    patch.push('\n');
                }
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
        children.push(aggregate_patch(patch).with("files", files));
        Ok(children)
    }

    fn commit_document(
        &mut self,
        host: &Host,
        hash: &str,
    ) -> proteus_extension::Result<Vec<Value>> {
        let commit = self.commit_details(host, hash)?;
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
        let mut header = vec![text(history_data::summary(&commit)).with("size", "large")];
        let body = commit.str("body");
        if !body.is_empty() {
            header.push(muted(body));
        }
        let picked = self.commit_files.get(hash).cloned();
        let files = commit.list("files");
        let truncated = commit.bool("truncated");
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
            Some(path) => {
                let diff = self.commit_diff(host, full, &path)?;
                patch_view("commit-patch", &diff, files.iter().find(|file| file.str("path") == path))
            }
            None => diff("commit-patch", commit.str("patch")).with("files", files.iter().map(|file| {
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
    fn truncated_changes_do_not_present_loaded_files_as_the_whole_worktree() {
        let mut git = Git::default();
        let patch =
            json!({"kind":"text","path":"demo.txt","patch":"+report\n","revision":"fixture"});
        git.diffs.insert("demo.txt".into(), Rc::new(patch));
        git.changes = Rc::new(json!({
            "repository": true, "truncated": true, "added": 1, "deleted": 0,
            "entries": [{"path":"demo.txt", "status":"modified"}]
        }));
        let body = git.changes_document(&Host::default()).unwrap();
        assert_eq!(body[0]["children"][0]["text"], "Загружено изменений: 1");
        assert_eq!(body[1]["text"], "Список изменений неполный.");
        assert_eq!(body[2]["files"][0]["path"], "demo.txt");
        assert_eq!(body[2]["patch"], "+report\n");

        git.changes = Rc::new(json!({"repository": true, "truncated": true, "entries": []}));
        let empty = git.changes_document(&Host::default()).unwrap();
        assert_eq!(empty[0]["children"][0]["text"], "Загружено изменений: 0");
        assert_eq!(empty[1]["text"], "Список изменений неполный.");
    }

    #[test]
    fn aggregate_diff_keeps_wire_shape_and_drops_spare_capacity() {
        let mut loose = String::with_capacity(128);
        loose.push_str("+Ю\t\"\n");
        let tight = String::from(loose.clone().into_boxed_str());
        assert!(loose.capacity() > tight.capacity());
        let expected = diff("changes", &tight).to_string();
        for input in [loose, tight] {
            let node = aggregate_patch(input);
            assert_eq!(node.to_string(), expected);
            let Value::String(text) = &node["patch"] else {
                unreachable!()
            };
            assert_eq!(text.capacity(), text.len());
        }
    }
}
