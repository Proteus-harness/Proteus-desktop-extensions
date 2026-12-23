//! Context menu actions: creating, renaming and deleting entries, Git and
//! folder expansion. Failures stay above the tree instead of an error view.

use std::{collections::BTreeMap, rc::Rc};

use proteus_extension::{Host, Result, Value, ValueExt, json};

use crate::{Files, document::Mode, paths, workspace_listing};

pub(super) enum Mutation {
    Refresh,
    Create {
        path: String,
        open_in: Option<String>,
    },
    Rename {
        from: String,
        to: String,
    },
    Delete(String),
}

impl Files {
    pub(super) fn operation(&mut self, host: &Host, view: &str, action: &str, value: &Value) {
        let path = value
            .as_str()
            .or_else(|| value.opt_str("value"))
            .unwrap_or("");
        let typed = value.str("text");
        match action {
            "copy" => host.clipboard(path),
            "diff" => self.open_pinned(host, path, "diff"),
            "new-file" | "new-folder" => self.create(host, path, typed, action == "new-file", view),
            "rename" => self.rename(host, path, typed),
            "delete" if !path.is_empty() => self.write(
                host,
                "/workspace/delete",
                [("paths", json!([path]))],
                Mutation::Delete(path.to_owned()),
            ),
            "restore" => self.write(
                host,
                "/workspace/discard",
                [("paths", json!([path]))],
                Mutation::Refresh,
            ),
            "ignore" => {
                let (path, target) = (value[0].as_str().unwrap_or(""), value[1].as_str());
                self.write(
                    host,
                    "/workspace/ignore",
                    [
                        ("paths", json!([path])),
                        ("target", json!(target.unwrap_or("gitignore"))),
                    ],
                    Mutation::Refresh,
                )
            }
            "expand-all" => self.project.expand_all(path, &mut workspace_listing(host)),
            "collapse-all" => self.project.clear_expanded_subtree(path),
            _ => {}
        }
    }

    pub(super) fn remember_mode(&mut self, path: &str, mode: &str) {
        // Absence already selects the normal preview. Browsing files must
        // not leave an entry for every path ever visited in this session.
        if mode == "file" {
            self.modes.remove(path);
            return;
        }
        match self.modes.get_mut(path) {
            Some(known) if known.key() != mode => *known = Mode::parse(mode),
            Some(_) => {}
            None => {
                self.modes.insert(path.to_owned(), Mode::parse(mode));
            }
        }
    }

    /// Explicit document actions open a pinned tab; tree browsing owns preview selection.
    fn open_pinned(&mut self, host: &Host, path: &str, mode: &str) {
        self.remember_mode(path, mode);
        self.documents.remove(path, mode);
        host.open_document(path, false, true);
    }

    /// A POST that changes the workspace; the tree and documents reload after it.
    fn write(
        &mut self,
        host: &Host,
        endpoint: &str,
        fields: impl IntoIterator<Item = (&'static str, Value)>,
        mutation: Mutation,
    ) {
        if self.mutation.is_some() {
            self.error = Some("Дождитесь завершения текущей операции с файлами.".into());
            return;
        }
        let payload = Value::from_iter(
            [("session_dir", json!(host.session))]
                .into_iter()
                .chain(fields),
        );
        match host.background_post(endpoint, payload, std::time::Duration::from_secs(15)) {
            Ok(request) => self.mutation = Some((request, mutation)),
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    /// The write is session-wide; only its optional navigation belongs to a panel.
    pub(super) fn forget_create_target(&mut self, view: &str) {
        if let Some((_, Mutation::Create { open_in, .. })) = &mut self.mutation
            && open_in.as_deref() == Some(view)
        {
            *open_in = None;
        }
    }

    pub(super) fn finish_mutation(&mut self, host: &mut Host) {
        let Some(result) = self
            .mutation
            .as_ref()
            .and_then(|(request, _)| request.try_result())
        else {
            return;
        };
        let (_, mutation) = self.mutation.take().expect("completed file request");
        if let Err(error) = result {
            self.error = Some(error.to_string());
            return;
        }
        host.invalidate_http_reads();
        self.project.clear_listings();
        self.invalidate_file_reads();
        self.error = None;
        match mutation {
            Mutation::Refresh => {}
            Mutation::Create { path, open_in } => {
                self.project.reveal(&path);
                if let Some(view) = open_in {
                    self.remember_mode(&path, "file");
                    host.open_document_for(&view, &path, false, true);
                }
            }
            Mutation::Rename { from, to } => {
                self.project.moved(&from, &to);
                self.project.reveal(&to);
                if let Err(error) = self.retarget_documents(host, &from, &to) {
                    self.error = Some(error.to_string());
                }
            }
            Mutation::Delete(path) => {
                self.project.clear_expanded_subtree(&path);
                self.modes.retain(|entry, _| !paths::within(entry, &path));
            }
        }
    }

    fn create(&mut self, host: &Host, folder: &str, typed: &str, file: bool, view: &str) {
        let Some(path) = paths::join(folder, typed) else {
            self.error = Some("Введите имя внутри папки.".to_owned());
            return;
        };
        let kind = if file { "file" } else { "directory" };
        self.write(
            host,
            "/workspace/create",
            [("path", json!(path)), ("kind", kind.into())],
            Mutation::Create {
                path,
                open_in: file.then(|| view.to_owned()),
            },
        )
    }

    fn rename(&mut self, host: &Host, from: &str, typed: &str) {
        let Some(to) = paths::join(paths::parent(from), typed) else {
            self.error = Some("Введите новое имя.".to_owned());
            return;
        };
        if to == from {
            return;
        }
        if !host.has_feature("documents.retarget.v1") {
            self.error = Some("Клиент не поддерживает переименование открытых документов".into());
            return;
        }
        self.write(
            host,
            "/workspace/rename",
            [("from", from.into()), ("to", json!(to))],
            Mutation::Rename {
                from: from.to_owned(),
                to,
            },
        )
    }

    fn retarget_documents(&mut self, host: &mut Host, from: &str, to: &str) -> Result {
        for (from, to) in self.moved_documents(from, to) {
            host.retarget_document(&from, &to)?;
        }
        Ok(())
    }

    fn moved_documents(&mut self, from: &str, to: &str) -> BTreeMap<Rc<str>, Rc<str>> {
        let mut changes: BTreeMap<Rc<str>, Rc<str>> = BTreeMap::new();
        if from.is_empty() || to.is_empty() {
            return changes;
        }
        for owner in self.document_views.values_mut() {
            if let Some(moved) = changes.get(owner.path.as_ref()) {
                owner.retarget(Rc::clone(moved));
            } else if let Some(moved) = paths::moved(&owner.path, from, to) {
                // The command pair and every mounted document share one target.
                let moved: Rc<str> = moved.into();
                changes.insert(owner.retarget(Rc::clone(&moved)), moved);
            }
        }
        // Core only renames into an absent destination. A mode remembered
        // there belongs to an older file, even when the source uses defaults.
        let mut moved_modes = Vec::new();
        self.modes.retain(|path, mode| {
            if let Some(moved) = paths::moved(path, from, to) {
                moved_modes.push((moved, std::mem::take(mode)));
                false
            } else {
                !paths::within(path, to)
            }
        });
        self.modes.extend(moved_modes);
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_file_browsing_does_not_retain_default_mode_per_path() {
        let mut files = Files::default();
        files.remember_mode("keep.diff", "diff");
        files.remember_mode("keep.md", "source");
        for index in 0..20_000 {
            files.remember_mode(&format!("folder/file-{index}.md"), "file");
        }
        assert_eq!(files.modes.len(), 2);
        files.remember_mode("keep.md", "file");
        assert_eq!(files.modes.len(), 1);
        assert_eq!(files.modes["keep.diff"], Mode::Diff);
    }

    #[test]
    fn explicit_modes_survive_rebinding_without_per_path_builtin_strings() {
        let mut files = Files::default();
        files.remember_mode("src/a", "file");
        files.remember_mode("src/b", "diff");
        assert!(!files.modes.contains_key("src/a"));
        assert_eq!(files.modes["src/b"], Mode::Diff);
        let other = String::from("custom/вид");
        files.remember_mode("src/a", &other);
        let opaque = files.modes["src/a"].key().as_ptr();
        files.remember_mode("src/a", &other);
        assert_eq!(files.modes["src/a"].key().as_ptr(), opaque);
        drop(other);
        files.remember_mode("dst/a", "diff");
        files.moved_documents("src", "dst");
        assert_eq!(files.modes["dst/a"].key().as_ptr(), opaque);
        assert_eq!(files.modes["dst/a"].key(), "custom/вид");
        assert_eq!(files.modes["dst/b"].key(), "diff");
        files.remember_mode("dst/a", "file");
        assert!(!files.modes.contains_key("dst/a"));
    }

    #[test]
    fn renaming_a_folder_retargets_owned_files_and_keeps_modes() {
        let mut files = Files::default();
        for (view, path) in [
            ("one", "src/a.rs"),
            ("two", "src/a.rs"),
            ("nested", "src/deep/b.rs"),
            ("other", "srcs/a.rs"),
        ] {
            files.track_document_view(view, Some(path));
        }
        files.remember_mode("src/a.rs", "diff");
        files.remember_mode("src/deep/b.rs", "file");
        files.remember_mode("lib/a.rs", "source");
        files.remember_mode("lib/deep/b.rs", "diff");
        files.remember_mode("lib/obsolete", "source");
        files.remember_mode("srcs/a.rs", "opaque");
        let changed = files.moved_documents("src", "lib");
        assert_eq!(
            changed.len(),
            2,
            "shared views produce one exact retarget pair"
        );
        assert_eq!(changed["src/a.rs"].as_ref(), "lib/a.rs");
        assert_eq!(changed["src/deep/b.rs"].as_ref(), "lib/deep/b.rs");
        assert_eq!(files.document_views["other"].path.as_ref(), "srcs/a.rs");
        for view in ["one", "two"] {
            assert!(Rc::ptr_eq(
                &files.document_views[view].path,
                &changed["src/a.rs"]
            ));
        }
        assert!(Rc::ptr_eq(
            &files.document_views["nested"].path,
            &changed["src/deep/b.rs"]
        ));
        assert_eq!(files.modes["lib/a.rs"].key(), "diff");
        assert!(!files.modes.contains_key("lib/deep/b.rs"));
        assert!(!files.modes.contains_key("lib/obsolete"));
        assert!(!files.modes.contains_key("src/a.rs"));
        assert_eq!(files.modes["srcs/a.rs"].key(), "opaque");
        assert!(files.moved_documents("", "ignored").is_empty());
        assert_eq!(files.modes.len(), 2);
    }
}
