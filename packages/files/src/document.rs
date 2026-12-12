//! A workspace file or its diff in a document tab.

use proteus_extension::ui::{
    Node, button, code, content, diff_owned, loading, muted, row, segments, text,
};
use proteus_extension::{Host, Result, Value, ValueExt, json};

use crate::{Files, paths};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Weak},
    time::Instant,
};

struct SavedDocument {
    body: Arc<Value>,
    checked: Instant,
}

/// Mode buckets keep arbitrary mode labels distinct, while hot lookups
/// borrow both strings and closing a file removes only its entries.
#[derive(Default)]
pub(super) struct Documents(HashMap<String, HashMap<String, SavedDocument>>);

impl Documents {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn remove(&mut self, path: &str, mode: &str) {
        if let Some(paths) = self.0.get_mut(mode) {
            paths.remove(path);
            if paths.is_empty() {
                self.0.remove(mode);
            }
        }
    }

    fn release(&mut self, path: &str) {
        self.0.retain(|_, paths| {
            paths.remove(path);
            !paths.is_empty()
        });
    }

    fn get(&self, path: &str, mode: &str) -> Option<&SavedDocument> {
        self.0.get(mode)?.get(path)
    }

    fn store(&mut self, path: &str, mode: &str, body: Value) -> Arc<Value> {
        self.store_at(path, mode, body, Instant::now())
    }

    fn store_at(&mut self, path: &str, mode: &str, body: Value, checked: Instant) -> Arc<Value> {
        let paths = match self.0.get_mut(mode) {
            Some(paths) => paths,
            None => self.0.entry(mode.to_owned()).or_default(),
        };
        if let Some(saved) = paths.get_mut(path) {
            // Refresh the timestamp even if this view already has the exact
            // body. Its publication identity only changes with visible text.
            if saved.body.as_ref() != &body {
                saved.body = Arc::new(body);
            }
            saved.checked = checked;
            Arc::clone(&saved.body)
        } else {
            let body = Arc::new(body);
            paths.insert(
                path.to_owned(),
                SavedDocument {
                    body: Arc::clone(&body),
                    checked,
                },
            );
            body
        }
    }
}

fn preview_body(mut document: Arc<Value>, path: &str, mode: &str) -> Value {
    let diff = mode == "diff";
    // The SDK may still own the reply. Copy only visible text, never
    // the entire response; take the string when we are the sole owner.
    let field = if diff { "patch" } else { "text" };
    let source = match Arc::get_mut(&mut document) {
        Some(value) => value.get_mut(field).map(Value::take),
        None => document.get(field).filter(|v| v.is_string()).cloned(),
    };
    match source {
        Some(Value::String(source)) if diff && source.is_empty() => muted("Изменений нет"),
        Some(Value::String(source)) if diff => {
            diff_owned("content", source).with("file_in_tab", true)
        }
        Some(Value::String(source)) => file_text(source, path, mode),
        _ => muted(match (diff, document.str("kind")) {
            (_, "binary") => "Двоичный файл",
            (false, "too_large") => "Файл превышает предел предпросмотра",
            (true, "too_large") => "Изменения слишком велики для предпросмотра",
            (true, "unavailable") => "Сравнение недоступно",
            _ => "Нет текстового содержимого",
        }),
    }
}

fn file_text(source: String, path: &str, mode: &str) -> Value {
    let language = paths::language(path);
    if language == "markdown" && mode != "source" {
        return content("content", "text/markdown", source);
    }
    let mut widget = code("content", "", language);
    widget["text"] = Value::String(String::from(source.into_boxed_str()));
    if language == "markdown" {
        // Soft wrapping never changes the underlying source or copied text.
        widget["wrap"] = Value::Bool(true);
    }
    widget
}

pub(super) struct DocumentView {
    pub(super) path: String,
    shown: Option<(Weak<Value>, Toolbar)>,
}

impl DocumentView {
    fn shows(&self, body: &Arc<Value>, toolbar: Toolbar) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|(last, old)| last.as_ptr() == Arc::as_ptr(body) && *old == toolbar)
    }

    pub(super) fn retarget(&mut self, path: String) -> String {
        self.shown = None;
        std::mem::replace(&mut self.path, path)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Toolbar {
    Plain,
    Changes,
    Back,
    Markdown {
        selected: &'static str,
        changes: bool,
    },
}

struct Document {
    body: Arc<Value>,
    toolbar: Toolbar,
}

impl Document {
    fn into_children(self, path: &str) -> Vec<Arc<Value>> {
        // The tab already names the document. No header is needed without
        // an action, including for regular source files in a clean tree.
        let header = match self.toolbar {
            Toolbar::Plain => return vec![self.body],
            Toolbar::Markdown { selected, changes } => {
                let mut modes = vec![
                    (json!([path, "file"]), String::from("Просмотр")),
                    (json!([path, "source"]), String::from("Исходник")),
                ];
                if changes {
                    modes.push((json!([path, "diff"]), String::from("Изменения")));
                }
                segments("document-mode", &modes, &json!([path, selected]))
            }
            Toolbar::Changes | Toolbar::Back => {
                let (label, next) = if self.toolbar == Toolbar::Changes {
                    ("Изменения", "diff")
                } else {
                    ("К файлу", "file")
                };
                row(vec![
                    button(label, "document-mode")
                        .with("value", json!([path, next]))
                        .with("variant", "ghost"),
                ])
            }
        };
        vec![Arc::new(header), self.body]
    }
}

impl Files {
    pub(super) fn track_document_view(&mut self, view: &str, path: Option<&str>) {
        if self
            .document_views
            .get(view)
            .map(|owner| owner.path.as_str())
            == path
        {
            return;
        }
        if let Some(previous) = self.document_views.remove(view)
            && !self
                .document_views
                .values()
                .any(|owner| owner.path == previous.path)
        {
            // Keep both file/diff variants while another view owns this path.
            // Closing a window must not invalidate an active sibling preview.
            self.documents.release(&previous.path);
        }
        if let Some(path) = path {
            self.document_views.insert(
                view.to_owned(),
                DocumentView {
                    path: path.to_owned(),
                    shown: None,
                },
            );
        }
    }

    pub(super) fn show_document(&mut self, host: &mut Host, view: &str, path: &str) {
        let Some(document) = self.document(host, view, path) else {
            return;
        };
        if let Some(owner) = self.document_views.get_mut(view) {
            // A cache hit can avoid resending a large body only to this already
            // mounted view and only when its toolbar did not change. Explicit
            // renders/actions still acknowledge their input.
            if host.is_poll_render()
                && host.is_shown(view)
                && owner.shows(&document.body, document.toolbar)
            {
                return;
            }
            owner.shown = Some((Arc::downgrade(&document.body), document.toolbar));
        }
        host.show_shared_fill(view, document.into_children(path));
    }

    fn document(&mut self, host: &Host, view: &str, path: &str) -> Option<Document> {
        // A plain preview needs the change list for its toolbar even if the
        // tree is closed. A diff already has its own endpoint and a back button.
        let diff = self.modes.get(path).is_some_and(|mode| mode == "diff");
        if !diff {
            self.refresh(host);
        }
        let mode = self.modes.get(path).map_or("file", |mode| mode.as_ref());
        let changed = diff || self.git.row(path, false).changed();
        let toolbar_for = |body: &Value| {
            if paths::language(path) == "markdown"
                && (diff || matches!(body.str("type"), "content" | "code"))
            {
                Toolbar::Markdown {
                    selected: match mode {
                        "diff" => "diff",
                        "source" => "source",
                        _ => "file",
                    },
                    changes: changed,
                }
            } else if diff {
                Toolbar::Back
            } else if changed {
                Toolbar::Changes
            } else {
                Toolbar::Plain
            }
        };
        let body = match self.documents.body(host, path, mode) {
            Ok(body) => body,
            Err(error) if error.is::<proteus_extension::HttpPending>() => {
                // On a timer, leave the exact already mounted body alone. Never
                // send old bytes in response to a new view, explicit render or mode.
                if host.is_poll_render()
                    && host.is_shown(view)
                    && let Some(saved) = self.documents.get(path, mode)
                    && self.document_views.get(view).is_some_and(|owner| {
                        owner.path == path && owner.shows(&saved.body, toolbar_for(&saved.body))
                    })
                {
                    return None;
                }
                static LOADING: LazyLock<Arc<Value>> =
                    LazyLock::new(|| Arc::new(loading("Загрузка…")));
                Arc::clone(&LOADING)
            }
            Err(error) => Arc::new(text(error).with("tone", "danger")),
        };
        let toolbar = toolbar_for(&body);
        Some(Document { body, toolbar })
    }
}

impl Documents {
    // Revalidation still reads the server. Its one-second SDK cache owns the
    // reply: compare source bytes there before copying a large unchanged file.
    fn store_reply(&mut self, path: &str, mode: &str, reply: Arc<Value>) -> Arc<Value> {
        match mode {
            "file" => self.remove(path, "source"),
            "source" => self.remove(path, "file"),
            _ => {}
        }
        let diff = mode == "diff";
        if let Some(source) = reply
            .get(if diff { "patch" } else { "text" })
            .and_then(Value::as_str)
            && let Some(saved) = self.0.get_mut(mode).and_then(|paths| paths.get_mut(path))
        {
            // Placeholder text is not file content. The body for a given path
            // and mode has a fixed language and comes only from preview_body.
            let previous = match saved.body.str("type") {
                "code" => saved.body.opt_str("text"),
                "content" => saved.body.opt_str("source"),
                "diff" => saved.body.opt_str("patch"),
                _ => None,
            };
            if let Some(previous) = previous {
                if previous != source {
                    saved.body = Arc::new(preview_body(reply, path, mode));
                }
                saved.checked = Instant::now();
                return Arc::clone(&saved.body);
            }
        }
        self.store(path, mode, preview_body(reply, path, mode))
    }

    fn body(&mut self, host: &Host, path: &str, mode: &str) -> Result<Arc<Value>> {
        // The server bounds each preview. Recheck only the active document on
        // the package's existing poll interval; hidden retained views keep their
        // snapshot until activation, and sibling views share this one read.
        let active = host.active_document.as_ref().and_then(Value::as_str) == Some(path);
        if let Some(saved) = self.get(path, mode)
            && (!active || saved.checked.elapsed() < crate::POLL)
        {
            return Ok(Arc::clone(&saved.body));
        }
        // Preview and source display exactly the same bytes. Reuse the last
        // read when switching, and keep only one body in the document cache.
        if let Some(other) = match mode {
            "file" => Some("source"),
            "source" => Some("file"),
            _ => None,
        } && let Some(saved) = self.get(path, other)
            && (!active || saved.checked.elapsed() < crate::POLL)
            && paths::language(path) == "markdown"
            && let Some(source) = match saved.body.str("type") {
                "content" => saved.body.opt_str("source"),
                "code" => saved.body.opt_str("text"),
                _ => None,
            }
        {
            let checked = saved.checked;
            let body = file_text(source.to_owned(), path, mode);
            self.remove(path, other);
            // Switching modes must not postpone the next actual revalidation.
            return Ok(self.store_at(path, mode, body, checked));
        }
        let diff = mode == "diff";
        let document = host.deferred_shared_api(
            if diff {
                "/workspace/diff"
            } else {
                "/workspace/file"
            },
            &[("path", path)],
        )?;
        Ok(self.store_reply(path, mode, document))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::{Extension, Surface};

    #[test]
    fn revalidation_reuses_only_the_same_published_source_in_its_mode() {
        for (path, mode, field) in [
            ("src.rs", "file", "text"),
            ("заметка.md", "file", "text"),
            ("заметка.md", "source", "text"),
            ("src.rs", "diff", "patch"),
        ] {
            assert_eq!(
                json!({field:"fixture"}).get(field).and_then(Value::as_str),
                Some("fixture")
            );
            let mut docs = Documents::default();
            let mut previous = None;
            for data in [
                json!({"kind":"binary"}),
                json!({field:"Двоичный файл"}),
                json!({field:"Двоичный файл", "irrelevant":"new"}),
                json!({field:""}),
                json!({field:""}),
                json!({field:"text 🧪"}),
                json!({field:"text 🧪"}),
                json!({field:"text x"}),
                json!({field:null}),
                json!({"kind":"too_large"}),
                json!({field:3}),
            ] {
                let expected = preview_body(Arc::new(data.clone()), path, mode);
                let reply = Arc::new(data);
                let got = docs.store_reply(path, mode, Arc::clone(&reply));
                assert_eq!(*got, expected);
                if let Some(old) = previous {
                    assert_eq!(Arc::ptr_eq(&old, &got), *old == expected);
                }
                previous = Some(got);
            }
        }
    }

    #[test]
    fn publication_reuse_requires_the_identical_body_and_toolbar() {
        let body = Arc::new(text("preview"));
        let other = Arc::new((*body).clone());
        let view = DocumentView {
            path: "one.rs".to_owned(),
            shown: Some((Arc::downgrade(&body), Toolbar::Changes)),
        };
        assert!(view.shows(&body, Toolbar::Changes));
        assert!(!view.shows(&other, Toolbar::Changes));
        assert!(!view.shows(&body, Toolbar::Back));
    }

    #[test]
    fn retarget_drops_previous_document_publication_identity() {
        let body = Arc::new(text("an already published preview"));
        let mut view = DocumentView {
            path: "original.rs".to_owned(),
            shown: Some((Arc::downgrade(&body), Toolbar::Plain)),
        };
        assert_eq!(view.retarget("moved.rs".to_owned()), "original.rs");
        assert_eq!(view.path, "moved.rs");
        assert!(view.shown.is_none());
    }

    fn host() -> Host {
        let mut host = Host::default();
        host.session = Some("/fixture/chat".into());
        host
    }

    fn seed(files: &mut Files, path: &str, mode: &str) {
        files.documents.store(
            path,
            mode,
            preview_body(
                Arc::new(
                    json!({"text": format!("file: {path}"), "patch": format!("diff: {path}")}),
                ),
                path,
                mode,
            ),
        );
    }

    fn contains(files: &Files, path: &str, mode: &str) -> bool {
        files.documents.get(path, mode).is_some()
    }

    #[test]
    fn closing_one_path_drops_its_opaque_modes_but_keeps_the_other_paths() {
        let mut files = Files::default();
        for mode in ["file", "diff", "legacy"] {
            seed(&mut files, "a.rs", mode);
        }
        seed(&mut files, "b.rs", "file");
        files.documents.remove("a.rs", "diff");
        assert!(!files.documents.0.contains_key("diff"));
        assert!(contains(&files, "a.rs", "legacy"));
        files.documents.release("a.rs");
        assert_eq!(files.documents.0.len(), 1);
        assert!(contains(&files, "b.rs", "file"));
    }

    #[test]
    fn markdown_uses_the_document_renderer_and_keeps_its_diff_as_a_patch() {
        for path in ["README.md", "docs/manual.MARKDOWN"] {
            let file = Arc::new(json!({"text": "# Heading", "patch": "+# Heading"}));
            let preview = preview_body(Arc::clone(&file), path, "file");
            assert_eq!(preview["type"], "content");
            assert_eq!(preview["language"], "text/markdown");
            assert_eq!(preview["source"], "# Heading");
            let source = preview_body(Arc::clone(&file), path, "source");
            assert_eq!(
                source,
                code("content", "# Heading", "markdown").with("wrap", true)
            );
            let patch = preview_body(file, path, "diff");
            assert_eq!(patch["type"], "diff");
            assert_eq!(patch["file_in_tab"], true);
            assert_eq!(patch["patch"], "+# Heading");
        }
    }

    #[test]
    fn preview_distinguishes_empty_unavailable_and_oversized_diffs() {
        for (payload, diff, expected) in [
            (
                json!({"kind": "unavailable", "patch": null}),
                true,
                "Сравнение недоступно",
            ),
            (json!({"kind": "text", "patch": ""}), true, "Изменений нет"),
            (
                json!({"kind": "too_large", "patch": null}),
                true,
                "Изменения слишком велики для предпросмотра",
            ),
            (
                json!({"kind": "too_large", "text": null}),
                false,
                "Файл превышает предел предпросмотра",
            ),
            (
                json!({"kind": "binary", "patch": null}),
                true,
                "Двоичный файл",
            ),
        ] {
            assert_eq!(
                preview_body(
                    Arc::new(payload),
                    "sample.rs",
                    if diff { "diff" } else { "file" }
                ),
                muted(expected)
            );
        }
        assert_eq!(
            preview_body(
                Arc::new(json!({"kind": "text", "text": ""})),
                "empty.rs",
                "file"
            ),
            code("content", "", "rust")
        );
    }

    #[test]
    fn toolbar_offers_only_available_actions_and_can_return_from_a_diff() {
        let mut files = Files::default();
        files.deadline = Some(Instant::now() + crate::POLL);
        files.git = crate::git::Git::parse(json!({
            "repository": true,
            "entries": [{"path": "dirty.md", "status": "modified"}],
        }));
        seed(&mut files, "clean.md", "file");
        seed(&mut files, "dirty.md", "file");
        seed(&mut files, "dirty.md", "diff");
        let mut host = host();
        files.track_document_view("fixture-view", Some("dirty.md"));

        let clean = files
            .document(&host, "fixture-view", "clean.md")
            .unwrap()
            .into_children("clean.md");
        let labels = |header: &Value| {
            header["children"]
                .as_array()
                .unwrap()
                .iter()
                .map(|child| child.str("label").to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&clean[0]), ["Просмотр", "Исходник"]);
        assert!(clean[0]["children"][0].bool("selected"));
        let checked = files.documents.get("dirty.md", "file").unwrap().checked;
        let mut shown = files
            .document(&host, "fixture-view", "dirty.md")
            .unwrap()
            .into_children("dirty.md");
        for (at, expected) in [(1, "code"), (2, "diff"), (1, "code"), (0, "content")] {
            assert_eq!(labels(&shown[0]), ["Просмотр", "Исходник", "Изменения"]);
            files
                .action(
                    &mut host,
                    "fixture-view",
                    "document-mode",
                    &shown[0]["children"][at]["value"],
                )
                .unwrap();
            shown = files
                .document(&host, "fixture-view", "dirty.md")
                .unwrap()
                .into_children("dirty.md");
            assert!(shown[0]["children"][at].bool("selected"));
            assert_eq!(shown[1]["type"], expected);
            if at == 1 {
                assert_eq!(shown[1]["text"], "file: dirty.md");
                assert!(!contains(&files, "dirty.md", "file"));
                assert_eq!(
                    files.documents.get("dirty.md", "source").unwrap().checked,
                    checked
                );
            }
        }
        assert!(!contains(&files, "dirty.md", "source"));
        assert_eq!(shown[1]["source"], "file: dirty.md");
        seed(&mut files, "sample.rs", "file");
        let plain = files
            .document(&host, "fixture-view", "sample.rs")
            .unwrap()
            .into_children("sample.rs");
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0]["type"], "code");
    }

    #[test]
    fn diff_does_not_refresh_git_or_consume_pending_tree_invalidation() {
        let mut files = Files::default();
        let mut host = host();
        files.event(&mut host, "run_settled");
        seed(&mut files, "dirty.rs", "diff");
        seed(&mut files, "dirty.rs", "file");
        files.modes.insert("dirty.rs".into(), "diff".into());

        let view = files
            .document(&host, "fixture-view", "dirty.rs")
            .unwrap()
            .into_children("dirty.rs");
        assert_eq!(view[0]["children"][0]["label"], "К файлу");
        assert!(files.deadline.is_none() && files.stale);

        files.modes.remove("dirty.rs");
        files.document(&host, "fixture-view", "dirty.rs").unwrap();
        assert!(files.deadline.is_some() && !files.stale);
    }

    #[test]
    fn closing_one_owner_keeps_both_modes_until_the_last_owner_leaves() {
        let (mut files, mut host) = (Files::default(), host());
        for mode in ["file", "diff"] {
            seed(&mut files, "shared.rs", mode);
        }
        seed(&mut files, "other.rs", "file");
        files.modes.insert("shared.rs".into(), "diff".into());
        for (view, path) in [
            ("window-a", "shared.rs"),
            ("window-b", "shared.rs"),
            ("other", "other.rs"),
        ] {
            files
                .render(&mut host, view, Surface::Document, Some(path))
                .unwrap();
        }
        files.closed(&mut host, "window-a");
        files.closed(&mut host, "untracked-panel");
        assert!(contains(&files, "shared.rs", "file"));
        assert!(contains(&files, "shared.rs", "diff"));
        assert_eq!(
            files
                .document_views
                .get("window-b")
                .map(|owner| owner.path.as_str()),
            Some("shared.rs")
        );
        files.closed(&mut host, "window-b");
        assert!(!contains(&files, "shared.rs", "file"));
        assert!(!contains(&files, "shared.rs", "diff"));
        assert!(contains(&files, "other.rs", "file"));
        assert_eq!(
            files.modes.get("shared.rs").map(AsRef::<str>::as_ref),
            Some("diff")
        );
    }

    #[test]
    fn rebinding_to_the_settings_demo_releases_only_the_last_document_owner() {
        let (mut files, mut host) = (Files::default(), host());
        for mode in ["file", "diff"] {
            seed(&mut files, "shared.rs", mode);
        }
        seed(&mut files, "other.rs", "file");
        for view in ["first", "last"] {
            files.track_document_view(view, Some("shared.rs"));
        }
        files.track_document_view("other", Some("other.rs"));
        let old = Arc::downgrade(&files.documents.get("shared.rs", "file").unwrap().body);

        files
            .render(&mut host, "first", Surface::Preview, None)
            .unwrap();
        assert!(!files.document_views.contains_key("first"));
        assert!(old.upgrade().is_some() && contains(&files, "shared.rs", "diff"));
        files
            .render(&mut host, "last", Surface::Preview, None)
            .unwrap();
        assert!(old.upgrade().is_none() && !contains(&files, "shared.rs", "diff"));
        assert!(contains(&files, "other.rs", "file"));
    }

    #[test]
    fn replacing_a_view_argument_releases_only_unowned_paths() {
        let (mut files, mut host) = (Files::default(), host());
        for path in ["a.rs", "b.rs"] {
            seed(&mut files, path, "file");
        }
        for view in ["preview", "retained"] {
            files
                .render(&mut host, view, Surface::Document, Some("a.rs"))
                .unwrap();
        }
        let original = files.documents.get("a.rs", "file").unwrap().body["text"]
            .as_str()
            .unwrap()
            .as_ptr();
        files
            .render(&mut host, "preview", Surface::Document, Some("a.rs"))
            .unwrap();
        assert_eq!(
            files.documents.get("a.rs", "file").unwrap().body["text"]
                .as_str()
                .unwrap()
                .as_ptr(),
            original
        );
        files
            .render(&mut host, "preview", Surface::Document, Some("b.rs"))
            .unwrap();
        assert!(contains(&files, "a.rs", "file"));
        assert!(contains(&files, "b.rs", "file"));
        files.closed(&mut host, "retained");
        assert!(!contains(&files, "a.rs", "file"));
        assert!(contains(&files, "b.rs", "file"));
        seed(&mut files, "c.rs", "file");
        files
            .render(&mut host, "preview", Surface::Document, Some("c.rs"))
            .unwrap();
        assert!(!contains(&files, "b.rs", "file"));
        assert!(contains(&files, "c.rs", "file"));
        files
            .render(&mut host, "preview", Surface::Page, None)
            .unwrap();
        assert!(files.documents.0.is_empty());
        assert!(files.document_views.is_empty());
    }

    #[test]
    fn toggling_modes_keeps_the_other_cached_variant_and_shared_path_selection() {
        let (mut files, mut host) = (Files::default(), host());
        for mode in ["file", "diff"] {
            seed(&mut files, "shared.rs", mode);
        }
        for view in ["one", "two"] {
            files
                .render(&mut host, view, Surface::Document, Some("shared.rs"))
                .unwrap();
        }
        for mode in ["diff", "file", "diff"] {
            files
                .action(
                    &mut host,
                    "one",
                    "document-mode",
                    &json!(["shared.rs", mode]),
                )
                .unwrap();
            for view in ["one", "two"] {
                files
                    .render(&mut host, view, Surface::Document, Some("shared.rs"))
                    .unwrap();
            }
            assert!(contains(&files, "shared.rs", "file"));
            assert!(contains(&files, "shared.rs", "diff"));
            assert_eq!(
                files.modes.get("shared.rs").map(AsRef::<str>::as_ref),
                Some(mode)
            );
            assert_eq!(files.document_views.len(), 2);
        }
    }

    #[test]
    fn delayed_toolbar_action_cannot_change_a_document_its_view_no_longer_shows() {
        let (mut files, mut host) = (Files::default(), host());
        files.track_document_view("tab", Some("a.rs"));
        files.track_document_view("peer", Some("a.rs"));
        let action = json!(["a.rs", "diff"]);

        files.track_document_view("tab", Some("b.rs"));
        files
            .action(&mut host, "tab", "document-mode", &action)
            .unwrap();
        assert!(files.modes.is_empty());
        files.track_document_view("tab", None);
        files
            .action(&mut host, "tab", "document-mode", &action)
            .unwrap();
        assert!(files.modes.is_empty());
        files
            .action(&mut host, "peer", "document-mode", &action)
            .unwrap();
        assert_eq!(
            files.modes.get("a.rs").map(AsRef::<str>::as_ref),
            Some("diff")
        );
    }

    #[test]
    fn failed_fetch_retains_only_the_view_owner_and_close_is_idempotent() {
        // No server is configured: Host::api returns its existing error before
        // any network request. The document renders the ordinary error node.
        let (mut files, mut host) = (Files::default(), host());
        files
            .render(&mut host, "failed", Surface::Document, Some("missing.rs"))
            .unwrap();
        assert!(files.documents.0.is_empty());
        assert_eq!(
            files
                .document_views
                .get("failed")
                .map(|owner| owner.path.as_str()),
            Some("missing.rs")
        );
        files.closed(&mut host, "failed");
        files.closed(&mut host, "failed");
        assert!(files.documents.0.is_empty());
        assert!(files.document_views.is_empty());
    }

    #[test]
    fn invalidation_keeps_live_owners_and_session_reset_clears_both_maps() {
        let (mut files, mut host) = (Files::default(), host());
        seed(&mut files, "active.rs", "file");
        files
            .render(&mut host, "active", Surface::Document, Some("active.rs"))
            .unwrap();
        files.event(&mut host, "run_settled");
        assert!(files.documents.0.is_empty());
        assert_eq!(
            files
                .document_views
                .get("active")
                .map(|owner| owner.path.as_str()),
            Some("active.rs")
        );
        seed(&mut files, "active.rs", "file");
        files.closed(&mut host, "active");
        assert!(files.documents.0.is_empty());
        seed(&mut files, "next.rs", "file");
        files
            .render(&mut host, "next", Surface::Document, Some("next.rs"))
            .unwrap();
        files.modes.insert("next.rs".into(), "file".into());
        files.session_changed(&mut host);
        assert!(files.documents.0.is_empty());
        assert!(files.document_views.is_empty());
        assert!(files.modes.is_empty());
    }

    #[test]
    fn losing_a_session_releases_the_addressed_owner_not_other_live_paths() {
        let (mut files, mut host) = (Files::default(), host());
        for path in ["one.rs", "two.rs"] {
            seed(&mut files, path, "file");
            files
                .render(&mut host, path, Surface::Document, Some(path))
                .unwrap();
        }
        host.session = None;
        files
            .render(&mut host, "one.rs", Surface::Document, Some("one.rs"))
            .unwrap();
        assert!(!contains(&files, "one.rs", "file"));
        assert!(contains(&files, "two.rs", "file"));
        assert_eq!(files.document_views.len(), 1);
    }

    #[test]
    fn active_file_and_diff_recheck_after_poll_but_hidden_cached_views_do_not_read() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use std::time::Duration;
        for mode in ["file", "diff"] {
            let field = if mode == "diff" { "patch" } else { "text" };
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let server = std::thread::spawn(move || {
                for (status, content) in [
                    ("200 OK", "OLD!"),
                    ("200 OK", "OLD!"),
                    ("503 Unavailable", ""),
                    ("200 OK", "NEW!"),
                ] {
                    let deadline = Instant::now() + Duration::from_secs(3);
                    let mut socket = loop {
                        if let Ok((socket, _)) = listener.accept() {
                            break socket;
                        }
                        assert!(Instant::now() < deadline, "missing active document read");
                        std::thread::sleep(Duration::from_millis(5));
                    };
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut request = BufReader::new(socket.try_clone().unwrap());
                    let mut line = String::new();
                    request.read_line(&mut line).unwrap();
                    assert!(line.starts_with(if mode == "diff" {
                        "GET /workspace/diff?"
                    } else {
                        "GET /workspace/file?"
                    }));
                    assert!(line.contains("path=shared.rs"));
                    loop {
                        line.clear();
                        request.read_line(&mut line).unwrap();
                        assert!(!line.is_empty());
                        if line == "\r\n" {
                            break;
                        }
                    }
                    count.fetch_add(1, Ordering::SeqCst);
                    let body = json!({"text":content,"patch":content}).to_string();
                    write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            });
            let (mut files, mut host) = (Files::default(), host());
            host.server = Some(proteus_extension::Server {
                origin,
                token: "synthetic".into(),
            });
            host.active_document = Some(json!("shared.rs"));
            assert_eq!(
                files.documents.body(&host, "shared.rs", mode).unwrap()[field],
                "OLD!"
            );
            files
                .documents
                .0
                .get_mut(mode)
                .unwrap()
                .get_mut("shared.rs")
                .unwrap()
                .checked = Instant::now() - crate::POLL;
            host.active_document = Some(json!("another.rs"));
            assert_eq!(
                files.documents.body(&host, "shared.rs", mode).unwrap()[field],
                "OLD!"
            );
            assert_eq!(
                calls.load(Ordering::SeqCst),
                1,
                "hidden snapshot must be lazy"
            );
            host.active_document = Some(json!("shared.rs"));
            let saved = files.documents.get("shared.rs", mode).unwrap();
            let previous = Arc::clone(&saved.body);
            let checked = saved.checked;
            let fresh = files.documents.body(&host, "shared.rs", mode).unwrap();
            assert!(Arc::ptr_eq(&previous, &fresh));
            assert!(files.documents.get("shared.rs", mode).unwrap().checked > checked);
            files
                .documents
                .0
                .get_mut(mode)
                .unwrap()
                .get_mut("shared.rs")
                .unwrap()
                .checked = Instant::now() - crate::POLL;
            let checked = files.documents.get("shared.rs", mode).unwrap().checked;
            assert!(files.documents.body(&host, "shared.rs", mode).is_err());
            let saved = files.documents.get("shared.rs", mode).unwrap();
            assert!(Arc::ptr_eq(&previous, &saved.body));
            assert_eq!(saved.checked, checked);
            assert_eq!(
                files.documents.body(&host, "shared.rs", mode).unwrap()[field],
                "NEW!"
            );
            assert_eq!(
                files.documents.body(&host, "shared.rs", mode).unwrap()[field],
                "NEW!"
            );
            assert_eq!(
                calls.load(Ordering::SeqCst),
                4,
                "sibling reads share a fresh snapshot after a failed refresh"
            );
            server.join().unwrap();
        }
    }
}
