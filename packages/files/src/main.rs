mod document;
mod git;
mod icons;
mod menu;
mod operations;
mod paths;
mod tree;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Weak as WeakRoot};
use std::time::{Duration, Instant};

use proteus_extension::ui::{Node, fill, muted, text};
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, json, run};

use git::Git;
use tree::{Kind, Line, LineKind, Project};

const POLL: Duration = Duration::from_secs(5);
/// Tree id of the session folder row; entry paths never equal it.
const ROOT: &str = ".";

const PREVIEW_ROWS: [(&str, &str, usize, LineKind); 5] = [
    ("", "Пример проекта", 0, LineKind::Folder(true)),
    ("src", "src", 1, LineKind::Folder(true)),
    ("src/main.rs", "main.rs", 2, LineKind::File),
    ("src/ui.rs", "ui.rs", 2, LineKind::File),
    ("README.md", "README.md", 1, LineKind::File),
];

/// A root belongs to the exact inputs it renders. Only the SDK keeps it
/// alive; a mounted sibling can still reuse it after another snapshot is shown.
struct PanelSnapshot {
    inputs: PanelInputs,
    root: RefCell<WeakRoot<Value>>,
}

impl PanelSnapshot {
    fn root(&self) -> Arc<Value> {
        if let Some(root) = self.root.borrow().upgrade() {
            return root;
        }
        let root = Arc::new(Files::panel(&self.inputs));
        self.root.replace(Arc::downgrade(&root));
        root
    }
}

#[derive(Default)]
struct Files {
    project: Project,
    git: Git,
    /// Absolute folder of the addressed session.
    cwd: Option<String>,
    /// Highlighted document; expanding folders does not change it.
    selected: Option<String>,
    /// Demo selection is local to the settings preview, never the live tree.
    preview_selection: HashMap<String, &'static str>,
    deadline: Option<Instant>,
    git_pending: bool,
    /// The next refresh lists every folder again, not only the open ones.
    stale: bool,
    /// Failure of the last file operation, shown above the tree.
    error: Option<String>,
    mutation: Option<(proteus_extension::PendingHttp, operations::Mutation)>,
    /// Fetched documents by path and mode (`file` or `diff`).
    documents: document::Documents,
    /// Live document views in this session, shared across its windows.
    document_views: HashMap<String, document::DocumentView>,
    panel_inputs: HashMap<String, Rc<PanelSnapshot>>,
    // Sibling panels of this session usually publish the same snapshot.
    // The hint never keeps rows alive after their views release them.
    last_panel_inputs: Weak<PanelSnapshot>,
    modes: HashMap<String, Cow<'static, str>>,
    legacy_git_status: bool,
}

/// Inputs to a panel's rows and menus. Comparing these on a timer avoids
/// rebuilding the much larger widget tree just to detect an unchanged view.
#[derive(PartialEq)]
struct PanelInputs {
    cwd: Option<String>,
    selected: Option<String>,
    error: Option<String>,
    repository: bool,
    truncated: bool,
    // Compare inexpensive panel state before walking the entire row list.
    rows: Vec<(Line, git::RowStatus)>,
}

impl Extension for Files {
    fn poll(&self) -> Option<Duration> {
        Some(if self.mutation.is_some() {
            proteus_extension::HTTP_POLL
        } else {
            POLL
        })
    }

    fn poll_during_input() -> bool {
        true
    }

    fn session_changed(&mut self, _: &mut Host) {
        // An addressed render can switch sessions before session_opened.
        *self = Self::default();
    }

    fn event(&mut self, host: &mut Host, event: &str) {
        if event == "navigation_changed"
            && let Some(document) = host
                .active_document
                .as_ref()
                .and_then(Value::as_str)
                .filter(|document| !document.is_empty())
        {
            self.selected = Some(document.to_owned());
            self.project.reveal(document);
        }
        if matches!(event, "session_opened" | "run_settled") {
            self.documents.clear();
            self.deadline = None;
            self.stale = true;
        }
    }

    fn render(
        &mut self,
        host: &mut Host,
        view: &str,
        surface: Surface,
        argument: Option<&str>,
    ) -> Result {
        if surface != Surface::Panel {
            self.forget_create_target(view);
            if surface == Surface::Preview {
                // The settings demo returns before ordinary document tracking.
                self.track_document_view(view, None);
            }
            self.release_panel(view);
        }
        if surface == Surface::Preview {
            host.show(
                view,
                Self::preview(self.preview_selection.get(view).copied()),
            );
            return Ok(());
        }
        self.preview_selection.remove(view);
        self.finish_mutation(host);
        self.project
            .continue_expansion(&mut workspace_listing(host));
        let has_session = host
            .session
            .as_deref()
            .is_some_and(|session| !session.is_empty());
        self.track_document_view(
            view,
            (has_session && surface == Surface::Document).then_some(argument.unwrap_or("")),
        );
        if !has_session {
            host.show(view, muted("Нет активной сессии."));
            return Ok(());
        }
        match surface {
            Surface::Panel => {
                self.refresh(host);
                let inputs = match self.panel_inputs(host) {
                    Ok(inputs) => inputs,
                    Err(error) => {
                        self.panel_inputs.remove(view);
                        return Err(error);
                    }
                };
                if let Some(inputs) = self.panel_snapshot(view, inputs, host.is_poll_render()) {
                    let root = self.share_panel(view, inputs);
                    host.show_shared_root_with_keys(view, root, json!({"escape": "escape"}));
                }
            }
            Surface::Document => {
                self.show_document(host, view, argument.unwrap_or(""));
            }
            _ => {}
        }
        Ok(())
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Preview) {
            if action == "files" {
                self.select_preview(view, value.str("id"));
            }
            return Ok(());
        }
        match action {
            "document-mode" => {
                if let (Some(owner), Some(path), Some(mode)) = (
                    self.document_views.get(view),
                    value[0].as_str(),
                    value[1].as_str(),
                ) && owner.path == path
                {
                    self.remember_mode(path, mode);
                }
            }
            "escape" => host.focus(view, None),
            "files" => self.file(host, value.str("id"), value.str("event")),
            _ => self.operation(host, view, action, value),
        }
        Ok(())
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.forget_create_target(view);
        self.release_panel(view);
        self.preview_selection.remove(view);
        self.track_document_view(view, None);
    }
}

impl Files {
    fn release_panel(&mut self, view: &str) {
        if self.panel_inputs.remove(view).is_some() && self.panel_inputs.is_empty() {
            self.project.release_idle_listings(self.selected.as_deref());
        }
    }

    /// A completed write invalidates its old directory listings immediately.
    fn changed(&mut self) {
        self.project.clear_listings();
        self.deadline = None;
        self.stale = true;
    }

    fn refresh(&mut self, host: &Host) {
        self.refresh_with(Instant::now(), |legacy| Git::poll(host, legacy));
    }

    fn refresh_with(&mut self, now: Instant, poll_git: impl FnOnce(&mut bool) -> Result<Git>) {
        // File discovery must not wait for optional Git decorations.
        if self.deadline.is_none_or(|deadline| now >= deadline) {
            self.project.invalidate(std::mem::take(&mut self.stale));
            self.deadline = Some(now + POLL);
        } else if !self.git_pending {
            return;
        }
        match poll_git(&mut self.legacy_git_status) {
            Ok(git) => self.git = git,
            Err(error) if error.is::<proteus_extension::HttpPending>() => {
                self.git_pending = true;
                return;
            }
            Err(_) => self.git = Git::default(),
        }
        self.git_pending = false;
    }

    fn root_label(folder: Option<&str>) -> String {
        match paths::name(folder.unwrap_or("")) {
            "" => "Проект".to_owned(),
            name => name.to_owned(),
        }
    }

    // Retained Core versions do not send the root in the listing.
    fn legacy_workspace_path(host: &Host) -> Option<String> {
        let sessions = host.deferred_shared_api("/sessions/current", &[]).ok()?;
        sessions
            .as_array()?
            .iter()
            .find(|summary| Some(summary.str("session_dir")) == host.session.as_deref())?
            .opt_str("workspace_path")
            .filter(|cwd| !cwd.is_empty())
            .map(str::to_owned)
    }

    fn absolute(cwd: Option<&str>, path: &str) -> String {
        match cwd {
            Some(cwd) => paths::absolute(cwd, path),
            None if path.is_empty() => ".".to_owned(),
            None => path.to_owned(),
        }
    }

    fn panel_inputs(&mut self, host: &Host) -> Result<PanelInputs> {
        let mut load = workspace_listing(host);
        let cwd = &mut self.cwd;
        let git = &self.git;
        let mut rows = Vec::new();
        let mut first_folder = None;
        let truncated = self.project.visit_lines(
            |workspace_path| {
                if cwd.is_none() {
                    *cwd = workspace_path
                        .map(str::to_owned)
                        .or_else(|| Self::legacy_workspace_path(host));
                }
                Self::root_label(cwd.as_deref().or(host.workspace.as_deref()))
            },
            &mut load,
            |line| {
                // Defer one tint until we know whether to index all ancestors.
                let status = if first_folder.is_none()
                    && line.kind == LineKind::Folder(false)
                    && !line.path().is_empty()
                {
                    first_folder = Some(rows.len());
                    git::RowStatus::Clean
                } else {
                    Self::row_status(git, &line)
                };
                rows.push((line, status));
            },
        )?;
        if let Some(index) = first_folder {
            let (line, status) = &mut rows[index];
            *status = git.first_folder(line.path());
        }
        if self
            .selected
            .as_deref()
            .is_some_and(|selected| !self.project.exists(selected))
        {
            self.selected = None;
        }
        Ok(PanelInputs {
            rows,
            cwd: self.cwd.clone(),
            selected: self.selected.clone(),
            error: self.error.clone(),
            repository: self.git.repository,
            truncated,
        })
    }

    fn panel_snapshot(
        &self,
        view: &str,
        mut inputs: PanelInputs,
        poll: bool,
    ) -> Option<Rc<PanelSnapshot>> {
        let previous = self.panel_inputs.get(view);
        if let Some(previous) = previous
            && previous.inputs == inputs
        {
            return (!poll).then(|| Rc::clone(previous));
        }
        Some(
            self.last_panel_inputs
                .upgrade()
                // A pointer-identical snapshot just failed the comparison above.
                .filter(|last| previous.is_none_or(|seen| !Rc::ptr_eq(seen, last)))
                .filter(|last| last.inputs == inputs)
                .unwrap_or_else(|| {
                    // Only a new snapshot keeps these rows. Equal polls and
                    // sibling views must not resize a temporary comparison.
                    inputs.rows.shrink_to_fit();
                    Rc::new(PanelSnapshot {
                        inputs,
                        root: RefCell::default(),
                    })
                }),
        )
    }

    fn share_panel(&mut self, view: &str, inputs: Rc<PanelSnapshot>) -> Arc<Value> {
        let root = inputs.root();
        self.last_panel_inputs = Rc::downgrade(&inputs);
        // Refreshing a mounted panel replaces its inputs, not its view ID.
        if let Some(previous) = self.panel_inputs.get_mut(view) {
            *previous = inputs;
        } else {
            self.panel_inputs.insert(view.to_owned(), inputs);
        }
        root
    }

    fn panel(inputs: &PanelInputs) -> Value {
        let mut children = Vec::new();
        if let Some(error) = &inputs.error {
            children.push(text(error).with("tone", "danger"));
        }
        if inputs.truncated {
            children.push(muted(
                "Часть папок показана не полностью: слишком много файлов.",
            ));
        }
        if !inputs.truncated
            && inputs.rows.len() == 1
            && inputs.rows[0].0.kind == LineKind::Folder(true)
        {
            children.push(muted("Нет видимых файлов и папок."));
        }
        let rows = inputs
            .rows
            .iter()
            .map(|(line, status)| {
                Self::project_row(
                    line,
                    *status,
                    inputs.repository,
                    inputs.cwd.as_deref(),
                    inputs.selected.as_deref(),
                )
            })
            .collect();
        children.push(Self::tree("files", rows));
        fill(children)
    }

    fn select_preview(&mut self, view: &str, id: &str) {
        // Only an authored file row can be highlighted. Clicking the root or
        // a folder leaves no selection in this view.
        match PREVIEW_ROWS
            .iter()
            .find(|(path, _, _, kind)| *path == id && *kind == LineKind::File)
        {
            Some(&(path, _, _, _)) => match self.preview_selection.get_mut(view) {
                Some(selected) => *selected = path,
                None => {
                    self.preview_selection.insert(view.to_owned(), path);
                }
            },
            None => {
                self.preview_selection.remove(view);
            }
        }
    }

    fn preview(selected: Option<&str>) -> Value {
        // The settings sample has a fixed layout. Reading the session Project
        // here would reuse its cached workspace listings and expansion state.
        let rows = PREVIEW_ROWS.map(|row @ (path, ..)| {
            let fields = Self::row_fields(row, path, None, selected, Self::absolute(None, path));
            Value::Object(fields.collect())
        });
        Self::tree("files-preview", rows.into())
    }

    fn tree(id: &str, rows: Vec<Value>) -> Value {
        proteus_extension::ui::tree(id, rows, "files")
            .with("indent", 20)
            .with("chevrons", false)
            .with("guides", true)
    }

    #[cfg(test)]
    fn row(&self, line: Line) -> Value {
        let status = Self::row_status(&self.git, &line);
        Self::project_row(
            &line,
            status,
            self.git.repository,
            self.cwd.as_deref(),
            self.selected.as_deref(),
        )
    }

    fn row_status(git: &Git, line: &Line) -> git::RowStatus {
        let directory = matches!(line.kind, LineKind::Folder(_));
        // Open folders and the root use fixed tones, and folder menus do not
        // expose file diff/restore actions. Only a collapsed folder needs tint.
        if directory && (line.kind == LineKind::Folder(true) || line.path().is_empty()) {
            git::RowStatus::Clean
        } else {
            git.row(line.path(), directory)
        }
    }

    fn project_row(
        line: &Line,
        status: git::RowStatus,
        repository: bool,
        cwd: Option<&str>,
        selected: Option<&str>,
    ) -> Value {
        let path = line.path();
        let expanded = line.kind.expanded();
        let directory = expanded.is_some();
        let absolute = Self::absolute(cwd, path);
        let items = menu::build(&menu::Target {
            path,
            directory,
            absolute: &absolute,
            repository,
            status,
        });
        let fields = Self::row_fields(
            (path, line.label(), line.depth, line.kind),
            line.id(),
            status.color().map(git::Status::tone),
            selected,
            absolute,
        );
        // Include the live menu in the initial size; appending it grows
        // every retained row after the display fields have been collected.
        Value::Object(
            fields
                .chain([("menu".into(), Value::Array(items))])
                .collect(),
        )
    }

    // Workspace actions belong to the live tree, not the selectable settings sample.
    fn row_fields(
        (path, label, depth, kind): (&str, &str, usize, LineKind),
        id: &str,
        change_tone: Option<&str>,
        selected: Option<&str>,
        hint: String,
    ) -> impl Iterator<Item = (String, Value)> {
        let expanded = kind.expanded();
        let selected = expanded.is_none() && selected == Some(path);
        let icon = match expanded {
            Some(open) => icons::folder(open),
            None => icons::file(path, kind == LineKind::Symlink),
        };
        let (tone, icon_tone) = match expanded {
            Some(true) => ("default", "default"),
            Some(false) if path.is_empty() => ("muted", "muted"),
            Some(false) => ("muted", change_tone.unwrap_or("muted")),
            None => ("default", change_tone.unwrap_or("default")),
        };
        // The row owns its compact display strings.
        let id = if id.is_empty() { ROOT } else { id };
        [
            ("id".into(), id.into()),
            ("label".into(), label.into()),
            ("depth".into(), depth.into()),
            ("expanded".into(), expanded.map_or(Value::Null, Value::Bool)),
            ("tone".into(), tone.into()),
            ("selected".into(), selected.into()),
            ("icon".into(), icon.into()),
            ("icon_tone".into(), icon_tone.into()),
            ("hint".into(), tight_text(hint)),
        ]
        .into_iter()
    }

    fn file(&mut self, host: &Host, id: &str, event: &str) {
        let path = if id == ROOT { "" } else { id };
        let resolved = self.project.folder_for_row(path).unwrap_or(path);
        if matches!(event, "select" | "open") {
            self.error = None;
        }
        let Some(kind) = self.project.kind(resolved) else {
            // A delayed action can target a row from before a workspace write.
            return;
        };
        if kind == Kind::Directory {
            let path = resolved.to_owned();
            let mut load = workspace_listing(host);
            let open = self.project.is_expanded(&path);
            match event {
                // Zed toggles a folder on click and on Enter.
                "select" | "open" if open => self.project.collapse(&path),
                "select" | "open" | "expand" => self.project.expand(&path, &mut load),
                "collapse" => self.project.collapse(&path),
                _ => {}
            }
        } else if matches!(event, "select" | "preview" | "open") && !path.is_empty() {
            self.selected = Some(path.to_owned());
            self.remember_mode(path, "file");
            host.browse_document(path, event);
        }
    }
}

fn workspace_listing(host: &Host) -> impl FnMut(&str) -> Result<tree::Listing> + '_ {
    |path| {
        host.deferred_shared_api("/workspace/list", &[("path", path)])
            .map(tree::Listing::parse)
    }
}

fn tight_text(value: String) -> Value {
    Value::String(String::from(value.into_boxed_str()))
}

fn main() {
    run(Files::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(path: &str, label: &str, kind: LineKind) -> Line {
        Line::labelled(path.to_owned(), label.to_owned(), 1, kind)
    }

    #[test]
    fn preview_remembers_only_highlightable_sample_rows_per_view() {
        let mut files = Files::default();
        files.select_preview("a", "src/main.rs");
        files.select_preview("b", "README.md");
        files.select_preview("a", "src/ui.rs");
        assert_eq!(files.preview_selection.get("a"), Some(&"src/ui.rs"));
        for id in [ROOT, "src", ""] {
            files.select_preview("a", "src/main.rs");
            files.select_preview("a", id);
            assert!(!files.preview_selection.contains_key("a"));
            assert_eq!(files.preview_selection.get("b"), Some(&"README.md"));
        }
    }

    #[test]
    fn the_empty_panel_requires_a_complete_open_listing() {
        let hidden = json!([{"name":".git","path":".git","kind":"directory"}]);
        let visible = json!([{"name":"README.md","path":"README.md","kind":"file"}]);
        for (entries, truncated, expanded, expected_notice) in [
            (
                hidden.clone(),
                true,
                true,
                Some("Часть папок показана не полностью: слишком много файлов."),
            ),
            (
                hidden.clone(),
                false,
                true,
                Some("Нет видимых файлов и папок."),
            ),
            (hidden, false, false, None),
            (visible, false, true, None),
        ] {
            let snapshot = json!({ "entries": entries, "truncated": truncated });
            let mut project = Project::default();
            if !expanded {
                project.collapse("");
            }
            let mut rows = Vec::new();
            let truncated = project
                .visit_lines(
                    |_| "Проект".into(),
                    &mut |path| {
                        assert!(path.is_empty(), "the fixture lists the root only");
                        Ok(tree::Listing::parse(snapshot.clone()))
                    },
                    |line| rows.push((line, git::RowStatus::Clean)),
                )
                .unwrap();
            let row_count = rows.len();
            let root = Files::panel(&PanelInputs {
                rows,
                cwd: None,
                selected: None,
                error: None,
                repository: false,
                truncated,
            });
            let children = root.list("children");
            let (tree, notices) = children.split_last().unwrap();
            assert_eq!(tree["type"], "tree");
            assert_eq!(tree.list("rows").len(), row_count);
            assert_eq!(
                notices
                    .iter()
                    .map(|notice| notice.str("text"))
                    .collect::<Vec<_>>(),
                expected_notice.into_iter().collect::<Vec<_>>(),
            );
        }
    }

    #[test]
    fn pending_git_does_not_hold_or_reinvalidate_the_directory_listing() {
        fn rows(files: &mut Files, file: &str, reads: &mut usize) -> Vec<String> {
            let mut paths = Vec::new();
            files
                .project
                .visit_lines(
                    |_| "root".into(),
                    &mut |_| {
                        *reads += 1;
                        Ok(tree::Listing::parse(json!({"entries": [
                            {"name": file, "path": file, "kind": "file"}
                        ]})))
                    },
                    |line| paths.push(line.path().to_owned()),
                )
                .unwrap();
            paths
        }
        let now = Instant::now();
        let mut files = Files::default();
        let mut reads = 0;
        files.refresh_with(now, |_| Ok(Git::parse(json!({"repository": true}))));
        assert_eq!(rows(&mut files, "old", &mut reads), ["", "old"]);

        files.changed();
        files.refresh_with(now, |_| Err(proteus_extension::HttpPending.into()));
        assert_eq!(rows(&mut files, "new", &mut reads), ["", "new"]);
        assert!(files.git.repository);

        files.refresh_with(now, |_| Ok(Git::default()));
        assert!(!files.git.repository);
        files.refresh_with(now, |_| panic!("Git already completed for this interval"));
        assert_eq!(rows(&mut files, "ignored", &mut reads), ["", "new"]);
        assert_eq!(reads, 2);
    }

    #[test]
    fn sibling_panels_share_equal_rows_but_keep_independent_shown_state() {
        fn inputs(selected: Option<&str>) -> PanelInputs {
            PanelInputs {
                rows: (0..2048)
                    .map(|i| {
                        let label = format!("file-{i}");
                        (line(&label, &label, LineKind::File), git::RowStatus::Clean)
                    })
                    .collect(),
                cwd: Some("/workspace".into()),
                error: None,
                repository: true,
                selected: selected.map(str::to_owned),
                truncated: false,
            }
        }

        fn show(
            files: &mut Files,
            view: &str,
            selected: Option<&str>,
            poll: bool,
        ) -> Option<(Rc<PanelSnapshot>, Arc<Value>)> {
            let snapshot = files.panel_snapshot(view, inputs(selected), poll)?;
            let root = files.share_panel(view, Rc::clone(&snapshot));
            Some((snapshot, root))
        }

        let mut files = Files::default();
        let (old, original_root) = show(&mut files, "a", None, false).unwrap();
        let (sibling, sibling_root) = show(&mut files, "b", None, false).unwrap();
        assert!(Arc::ptr_eq(&original_root, &sibling_root));
        assert!(Rc::ptr_eq(&old, &sibling));
        assert!(show(&mut files, "a", None, true).is_none());
        let (explicit, explicit_root) = show(&mut files, "a", None, false).unwrap();
        assert!(Rc::ptr_eq(&old, &explicit));
        assert!(Arc::ptr_eq(&original_root, &explicit_root));
        let released = Arc::downgrade(&original_root);
        drop((original_root, sibling_root, explicit_root));
        // Inputs can outlive the SDK root when a view is rebound.
        assert!(released.upgrade().is_none());
        let (rebuilt, rebuilt_root) = show(&mut files, "a", None, false).unwrap();
        assert!(Rc::ptr_eq(&rebuilt, &old));

        let (changed, changed_root) = show(&mut files, "a", Some("file-1"), true).unwrap();
        assert!(!Rc::ptr_eq(&changed, &old));
        assert!(!Arc::ptr_eq(&changed_root, &rebuilt_root));
        assert!(Rc::ptr_eq(&files.panel_inputs["b"], &old));
        let (_, old_again) = show(&mut files, "b", None, false).unwrap();
        assert!(Arc::ptr_eq(&old_again, &rebuilt_root));
        let (_, changed_again) = show(&mut files, "a", Some("file-1"), false).unwrap();
        assert!(Arc::ptr_eq(&changed_again, &changed_root));
        assert!(show(&mut files, "b", None, true).is_none());
        let (sibling, sibling_root) = show(&mut files, "b", Some("file-1"), true).unwrap();
        assert!(Arc::ptr_eq(&changed_root, &sibling_root));
        assert!(Rc::ptr_eq(&changed, &sibling));

        let mut host = Host::default();
        files.closed(&mut host, "a");
        files.closed(&mut host, "b");
        drop(changed);
        drop(sibling);
        assert!(files.last_panel_inputs.upgrade().is_none());
    }

    #[test]
    fn toggling_a_sibling_folder_keeps_the_active_file_highlighted() {
        let mut files = Files::default();
        files.selected = Some("README.md".into());
        files.project.expanded.insert("src".into());
        let mut load = |path: &str| {
            Ok(tree::Listing::parse(match path {
                "" => json!({"entries": [
                    {"name":"README.md","path":"README.md","kind":"file"},
                    {"name":"src","path":"src","kind":"directory"}
                ]}),
                "src" => json!({"entries": [
                    {"name":"main.rs","path":"src/main.rs","kind":"file"}
                ]}),
                _ => panic!("unexpected fixture path {path}"),
            }))
        };
        files
            .project
            .visit_lines(|_| "Проект".into(), &mut load, |_| {})
            .unwrap();

        // Both actions use the already listed folder and never navigate.
        let host = Host::default();
        files.file(&host, "src", "select");
        assert!(!files.project.is_expanded("src"));
        files.file(&host, "src", "expand");
        assert!(files.project.is_expanded("src"));
        let row = Files::project_row(
            &line("README.md", "README.md", LineKind::File),
            git::RowStatus::Clean,
            false,
            None,
            files.selected.as_deref(),
        );
        assert!(row.bool("selected"));
    }

    #[test]
    fn poll_comparison_only_tracks_git_status_used_by_rows() {
        let git = |status| {
            Git::parse(json!({"repository": true, "entries": [
                {"path": "folder/a.rs", "status": status},
            ]}))
        };
        let modified = git("modified");
        let deleted = git("deleted");
        let status = |git, path, open| {
            let line = line(path, path, LineKind::Folder(open));
            Files::row_status(git, &line)
        };
        for (path, open) in [("", true), ("", false), ("folder", true)] {
            assert_eq!(status(&modified, path, open), status(&deleted, path, open));
        }
        assert_ne!(
            status(&modified, "folder", false),
            status(&deleted, "folder", false),
        );
    }

    #[test]
    fn rows_keep_labels_neutral_and_show_status_on_icons() {
        let mut files = Files {
            cwd: Some("/w/proj".to_owned()),
            git: Git::parse(json!({"repository": true, "entries": [
                {"path": "src/main.rs", "status": "modified"},
                {"path": "docs/new.md", "status": "untracked"},
            ]})),
            ..Files::default()
        };
        let mut path = "src/main.rs".to_owned();
        let mut label = "main.rs".to_owned();
        path.reserve(256);
        label.reserve(256);
        let row = files.row(Line::labelled(path, label, 1, LineKind::File));
        for field in ["id", "label", "hint"] {
            let Value::String(text) = &row[field] else {
                panic!("expected string");
            };
            assert_eq!(text.capacity(), text.len());
        }
        let menu = row["menu"].as_array().unwrap();
        assert_eq!(menu.capacity(), menu.len());
        assert_eq!(
            (row.str("tone"), row.str("icon"), row.str("icon_tone")),
            ("default", "file-code", "warning")
        );
        assert_eq!(row.str("hint"), "/w/proj/src/main.rs");
        assert!(row.get("strike").is_none() && row.get("checked").is_none());
        let actions: Vec<&str> = row
            .list("menu")
            .iter()
            .map(|item| item.str("action"))
            .collect();
        assert!(actions.contains(&"restore") && actions.contains(&"diff"));

        let folder = files.row(line("docs", "docs", LineKind::Folder(false)));
        assert_eq!(
            (folder.str("tone"), folder.str("icon")),
            ("muted", "folder")
        );
        for (expanded, tone) in [(false, "muted"), (true, "default")] {
            let clean = files.row(line("assets", "assets", LineKind::Folder(expanded)));
            assert_eq!((clean.str("tone"), clean.str("icon_tone")), (tone, tone));
            files.selected = Some("docs".to_owned());
            let changed = files.row(line("docs", "docs", LineKind::Folder(expanded)));
            assert!(!changed.bool("selected"));
            assert_eq!(
                (changed.str("tone"), changed.str("icon_tone")),
                (tone, if expanded { "default" } else { "success" })
            );
        }

        for (path, name, tone) in [
            ("README", "README", "default"),
            ("src/main.rs", "main.rs", "warning"),
        ] {
            files.selected = None;
            let mut expected = files.row(line(path, name, LineKind::File));
            assert_eq!(
                (expected.str("tone"), expected.str("icon_tone")),
                ("default", tone)
            );
            assert!(!expected.bool("selected"));
            expected["selected"] = json!(true);
            files.selected = Some(path.to_owned());
            assert_eq!(files.row(line(path, name, LineKind::File)), expected);
        }

        let root = files.row(Line::labelled(
            String::new(),
            "proj".into(),
            0,
            LineKind::Folder(true),
        ));
        assert_eq!((root.str("id"), root.str("icon")), (ROOT, "folder-open"));
        assert_eq!(
            (root.str("tone"), root.str("icon_tone")),
            ("default", "default")
        );
        assert_eq!(root.str("hint"), "/w/proj");
        assert_eq!(root.list("menu").len(), 4);
        let closed_root = files.row(line("", "proj", LineKind::Folder(false)));
        assert_eq!(
            (closed_root.str("tone"), closed_root.str("icon_tone")),
            ("muted", "muted")
        );
    }
}
