mod document;
mod git;
mod icons;
mod menu;
mod operations;
mod paths;
mod tree;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Weak as WeakRoot};
use std::time::{Duration, Instant};

use proteus_extension::ui::{Node, fill, muted, text};
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, ViewReaders, json, run};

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
    git_readers: ViewReaders,
    /// Absolute folder of the addressed session.
    cwd: Option<String>,
    /// Demo selection is local to the settings preview, never the live tree.
    preview_selection: HashMap<String, &'static str>,
    deadline: Option<Instant>,
    git_needs_read: bool,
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
    modes: HashMap<String, document::Mode>,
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
    git_truncated: bool,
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

    fn event(&mut self, host: &mut Host, event: &str) {
        if event == "navigation_changed"
            && let Some(document) = active_document(host)
        {
            self.project.reveal(document);
        }
        if matches!(event, "session_opened" | "run_settled") {
            self.invalidate_file_reads();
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
            self.release_git_reader(view);
            host.show(
                view,
                Self::preview(self.preview_selection.get(view).copied()),
            );
            return Ok(());
        }
        self.preview_selection.remove(view);
        self.finish_mutation(host);
        let has_session = host
            .session
            .as_deref()
            .is_some_and(|session| !session.is_empty());
        self.track_document_view(
            view,
            (has_session && surface == Surface::Document).then_some(argument.unwrap_or("")),
        );
        if !has_session {
            self.release_git_reader(view);
            host.show(view, muted("Нет активной сессии."));
            return Ok(());
        }
        match surface {
            Surface::Panel => {
                self.git_readers.acquire(host, view);
                // Directory traversal belongs to the tree, not its file
                // previews. Keep the continuation parked until a panel renders.
                self.project
                    .continue_expansion(&mut workspace_listing(host));
                self.refresh(host);
                let inputs = match self.panel_inputs(host) {
                    Ok(inputs) => inputs,
                    Err(error) => {
                        // Failed publications retire the same owner as a
                        // close/rebind, including its derived tree caches.
                        self.release_panel(view);
                        return Err(error);
                    }
                };
                if let Some(root) = self.panel_root(view, inputs, host.is_poll_render()) {
                    host.show_shared_root_with_keys(view, root, json!({"escape": "escape"}));
                }
            }
            Surface::Document => {
                if let Some(children) = self.document_children(host, view, argument.unwrap_or("")) {
                    host.show_shared_fill(view, children);
                }
            }
            _ => self.release_git_reader(view),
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
                ) && owner.path.as_ref() == path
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
        self.release_git_reader(view);
        self.preview_selection.remove(view);
        self.track_document_view(view, None);
    }
}

impl Files {
    fn release_git_reader(&mut self, view: &str) {
        if self.git_readers.release(view) {
            self.git = Git::default();
            // A reopened status consumer may read before the directory
            // refresh is due. Do not invalidate the directory cache.
            self.git_needs_read = true;
        }
    }

    fn release_panel(&mut self, view: &str) {
        if let Some(snapshot) = self.panel_inputs.remove(view)
            && self.panel_inputs.is_empty()
        {
            self.project
                .release_idle_listings(snapshot.inputs.selected.as_deref());
            self.git.release_folder_colors();
        }
    }

    fn invalidate_file_reads(&mut self) {
        self.documents.clear();
        self.deadline = None;
        self.stale = true;
    }

    fn refresh(&mut self, host: &Host) {
        self.refresh_with(Instant::now(), |legacy| Git::poll(host, legacy));
    }

    fn refresh_with(
        &mut self,
        now: Instant,
        poll_git: impl FnOnce(&mut bool) -> Result<Arc<Value>>,
    ) {
        // File discovery must not wait for optional Git decorations.
        if self.deadline.is_none_or(|deadline| now >= deadline) {
            self.project.invalidate(std::mem::take(&mut self.stale));
            self.deadline = Some(now + POLL);
        } else if !self.git_needs_read {
            return;
        }
        match poll_git(&mut self.legacy_git_status) {
            Ok(changes) => self.git.apply_snapshot(&changes),
            Err(error) if error.is::<proteus_extension::HttpPending>() => {
                self.git_needs_read = true;
                return;
            }
            Err(_) => self.git = Git::default(),
        }
        self.git_needs_read = false;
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
                // The server's latest root owns absolute display paths.
                // Older replies omit it; keep the last known root rather
                // than clearing it or repeating legacy discovery.
                match workspace_path {
                    Some(path) if cwd.as_deref() != Some(path) => {
                        *cwd = Some(path.to_owned());
                    }
                    None if cwd.is_none() => *cwd = Self::legacy_workspace_path(host),
                    _ => {}
                }
                Self::root_label(cwd.as_deref().or(host.workspace.as_deref()))
            },
            &mut load,
            |line| {
                // Defer one tint until we know whether to index all ancestors.
                let status = if first_folder.is_none()
                    && matches!(line.kind, LineKind::Folder(_))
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
            *status = git.first_folder(line.id());
        }
        Ok(PanelInputs {
            rows,
            cwd: self.cwd.clone(),
            // The tree is session-wide, but which document is focused
            // belongs to the window of this view, including no document.
            selected: active_document(host).map(str::to_owned),
            error: self.error.clone(),
            repository: self.git.repository,
            truncated,
            git_truncated: self.git.truncated,
        })
    }

    fn panel_root(
        &mut self,
        view: &str,
        mut inputs: PanelInputs,
        poll: bool,
    ) -> Option<Arc<Value>> {
        let mounted = self.panel_inputs.get_mut(view);
        let previous = mounted.as_deref();
        let same = previous.filter(|seen| seen.inputs == inputs);
        if poll && same.is_some() {
            return None;
        }
        let snapshot = same
            .cloned()
            .or_else(|| {
                self.last_panel_inputs
                    .upgrade()
                    // Don't compare a mounted snapshot twice.
                    .filter(|last| previous.is_none_or(|seen| !Rc::ptr_eq(seen, last)))
                    .filter(|last| last.inputs == inputs)
            })
            .unwrap_or_else(|| {
                // Only a new snapshot keeps these rows.
                inputs.rows.shrink_to_fit();
                Rc::new(PanelSnapshot {
                    inputs,
                    root: RefCell::default(),
                })
            });
        let root = snapshot.root();
        self.last_panel_inputs = Rc::downgrade(&snapshot);
        if let Some(slot) = mounted {
            *slot = snapshot;
        } else {
            self.panel_inputs.insert(view.to_owned(), snapshot);
        }
        Some(root)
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
        if inputs.git_truncated {
            children.push(muted(
                "Часть изменений Git не подсвечена из-за ограничения размера списка.",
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
                let path = line.path();
                let hint = Self::absolute(inputs.cwd.as_deref(), path);
                let menu = menu::build(line, &hint, inputs.repository, *status);
                let fields = Self::row_fields(
                    (path, line.label(), line.depth, line.kind),
                    line.id(),
                    status.color().map(git::Status::tone),
                    inputs.selected.as_deref(),
                    hint,
                );
                // Include the menu in the initial allocation of each live row.
                fields.chain([("menu", Value::Array(menu))]).collect()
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
            Self::row_fields(row, path, None, selected, Self::absolute(None, path)).collect()
        });
        Self::tree("files-preview", rows.into())
    }

    fn tree(id: &str, rows: Vec<Value>) -> Value {
        proteus_extension::ui::tree(id, rows, "files")
            .with("indent", 20)
            .with("chevrons", false)
            .with("guides", true)
    }

    fn row_status(git: &Git, line: &Line) -> git::RowStatus {
        let directory = matches!(line.kind, LineKind::Folder(_));
        // A folded row represents the outer directory, including deleted siblings
        // that no longer appear in the visible chain. Keep the project root neutral.
        if directory && line.path().is_empty() {
            git::RowStatus::Clean
        } else {
            git.row(line.id(), directory)
        }
    }

    // Workspace actions belong to the live tree, not the selectable settings sample.
    fn row_fields(
        (path, label, depth, kind): (&str, &str, usize, LineKind),
        id: &str,
        change_tone: Option<&str>,
        selected: Option<&str>,
        hint: String,
    ) -> impl Iterator<Item = (&'static str, Value)> {
        let expanded = kind.expanded();
        let selected = expanded.is_none() && selected == Some(path);
        let icon = match expanded {
            Some(open) => icons::folder(open),
            None => icons::file(path, kind == LineKind::Symlink),
        };
        let tone = if expanded == Some(false) {
            "muted"
        } else {
            "default"
        };
        let icon_tone = match expanded {
            Some(_) if path.is_empty() => tone,
            Some(_) => change_tone.unwrap_or_else(|| icons::folder_tone(id)),
            None => change_tone.unwrap_or(tone),
        };
        // The row owns its compact display strings.
        let id = if id.is_empty() { ROOT } else { id };
        [
            ("id", id.into()),
            ("label", label.into()),
            ("depth", depth.into()),
            ("expanded", expanded.map_or(Value::Null, Value::Bool)),
            ("tone", tone.into()),
            ("selected", selected.into()),
            ("icon", icon.into()),
            ("icon_tone", icon_tone.into()),
            ("hint", tight_text(hint)),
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
                "select" | "open" if open => self.collapse_folder(host, &path),
                "select" | "open" | "expand" => self.project.expand(&path, &mut load),
                "collapse" if open => self.collapse_folder(host, &path),
                "collapse" => self.project.collapse(&path),
                _ => {}
            }
        } else if matches!(event, "select" | "preview" | "open") && !path.is_empty() {
            self.remember_mode(path, "file");
            host.browse_document(path, event);
        }
    }

    fn collapse_folder(&mut self, host: &Host, path: &str) {
        self.project.collapse(path);
        // A document may still use a path's metadata even if this tree
        // no longer shows its rows. Keep those owned listings.
        if active_document(host).is_some_and(|document| paths::parent(document) == path)
            || self.document_views.values().any(|owner| paths::parent(&owner.path) == path)
        {
            return;
        }
        self.project.park_large_closed_listing(path);
    }
}

fn active_document(host: &Host) -> Option<&str> {
    host.active_document
        .as_ref()
        .and_then(Value::as_str)
        .filter(|document| !document.is_empty())
}

fn workspace_listing(host: &Host) -> impl tree::Loader + '_ {
    host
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

    impl Files {
        fn row(&self, line: Line) -> Value {
            self.row_selected(line, None)
        }

        fn row_selected(&self, line: Line, selected: Option<&str>) -> Value {
            let status = Self::row_status(&self.git, &line);
            let mut root = Self::panel(&PanelInputs {
                rows: vec![(line, status)],
                cwd: self.cwd.clone(),
                selected: selected.map(str::to_owned),
                repository: self.git.repository,
                error: None,
                truncated: false,
                git_truncated: false,
            });
            root["children"].as_array_mut().unwrap().last_mut().unwrap()["rows"][0].take()
        }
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
                    &mut |path: &str| {
                        assert!(path.is_empty(), "the fixture lists the root only");
                        Ok(tree::Listing::parse(&snapshot))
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
                git_truncated: false,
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
                    &mut |_: &str| {
                        *reads += 1;
                        Ok(tree::Listing::parse(&json!({"entries": [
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
        files.refresh_with(now, |_| Ok(Arc::new(json!({"repository": true}))));
        assert_eq!(rows(&mut files, "old", &mut reads), ["", "old"]);

        files.project.clear_listings();
        files.invalidate_file_reads();
        files.refresh_with(now, |_| Err(proteus_extension::HttpPending.into()));
        assert_eq!(rows(&mut files, "new", &mut reads), ["", "new"]);
        assert!(files.git.repository);

        files.refresh_with(now, |_| Ok(Arc::new(Value::Null)));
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
                git_truncated: false,
            }
        }

        fn show(
            files: &mut Files,
            view: &str,
            selected: Option<&str>,
            poll: bool,
        ) -> Option<(Rc<PanelSnapshot>, Arc<Value>)> {
            let root = files.panel_root(view, inputs(selected), poll)?;
            Some((Rc::clone(&files.panel_inputs[view]), root))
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
    fn pending_tree_expansion_waits_until_the_closed_panel_reopens() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::Mutex;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let timeout = Instant::now() + Duration::from_secs(3);
                let mut stream = loop {
                    if let Ok((stream, _)) = listener.accept() {
                        break stream;
                    }
                    assert!(Instant::now() < timeout, "expected a fixture request");
                    std::thread::sleep(Duration::from_millis(2));
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let route = first
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .split('&')
                    .next()
                    .unwrap();
                let mut line = String::new();
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let body = match route {
                    "/workspace/diff?path=note.rs" => json!({"patch":"+example"}),
                    "/workspace/list?path=src" => {
                        json!({"entries":[{"name":"next","path":"src/next","kind":"directory"}]})
                    }
                    "/workspace/list?path=src%2Fnext" => json!({"entries":[]}),
                    "/workspace/list?path=" => {
                        json!({"workspace_path":"/fixture","entries":[{"name":"src","path":"src","kind":"directory"}]})
                    }
                    _ => panic!("unexpected fixture route {route}"),
                };
                log.lock().unwrap().push(route.to_owned());
                let body = body.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let mut host = Host::default();
        host.session = Some("/fixture/chat".into());
        host.server = Some(proteus_extension::Server {
            origin,
            token: "fixture".into(),
        });
        let mut files = Files::default();
        files.deadline = Some(Instant::now() + Duration::from_secs(60));
        files.remember_mode("note.rs", "diff");
        let old = PanelInputs {
            cwd: None,
            selected: None,
            error: None,
            repository: false,
            truncated: false,
            git_truncated: false,
            rows: vec![],
        };
        assert!(files.panel_root("tree", old, false).is_some());
        // The last panel closes while the user's Expand all is still waiting.
        files.project.expand_all("src", &mut |_: &str| {
            Err(proteus_extension::HttpPending.into())
        });
        files.closed(&mut host, "tree");
        files
            .render(&mut host, "document", Surface::Document, Some("note.rs"))
            .unwrap();
        let while_closed = requests.lock().unwrap().clone();
        let expanded_while_closed = files.project.is_expanded("src/next");
        files
            .render(&mut host, "tree", Surface::Panel, None)
            .unwrap();
        server.join().unwrap();
        assert_eq!(while_closed, ["/workspace/diff?path=note.rs"]);
        assert!(!expanded_while_closed);
        assert!(files.project.is_expanded("src/next"));
        assert_eq!(
            *requests.lock().unwrap(),
            [
                "/workspace/diff?path=note.rs",
                "/workspace/list?path=src",
                "/workspace/list?path=src%2Fnext",
                "/workspace/list?path=",
            ]
        );
    }

    #[test]
    fn toggling_a_sibling_folder_keeps_the_active_file_highlighted() {
        let mut files = Files::default();
        files.project.reveal("src/synthetic.txt");
        let mut load = |path: &str| {
            Ok(tree::Listing::parse(&match path {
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
        let mut host = Host::default();
        host.active_document = Some(json!("README.md"));
        files.file(&host, "src", "select");
        assert!(!files.project.is_expanded("src"));
        files.file(&host, "src", "expand");
        assert!(files.project.is_expanded("src"));
        let row = files.row_selected(
            line("README.md", "README.md", LineKind::File),
            active_document(&host),
        );
        assert!(row.bool("selected"));
    }

    #[test]
    fn poll_comparison_only_tracks_git_status_used_by_rows() {
        let git = |status| {
            Git::parse(&json!({"repository": true, "entries": [
                {"path": "folder/a.rs", "status": status},
            ]}))
        };
        let modified = git("modified");
        let deleted = git("deleted");
        let status = |git, path, open| {
            let line = line(path, path, LineKind::Folder(open));
            Files::row_status(git, &line)
        };
        for open in [true, false] {
            assert_eq!(status(&modified, "", open), status(&deleted, "", open));
            assert_ne!(
                status(&modified, "folder", open),
                status(&deleted, "folder", open)
            );
        }
    }

    #[test]
    fn rows_keep_labels_neutral_and_show_status_on_icons() {
        let files = Files {
            cwd: Some("/w/proj".to_owned()),
            git: Git::parse(&json!({"repository": true, "entries": [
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
            assert_eq!(
                (clean.str("tone"), clean.str("icon_tone")),
                (tone, crate::icons::folder_tone("assets"))
            );
            let changed = files.row_selected(
                line("docs", "docs", LineKind::Folder(expanded)),
                Some("docs"),
            );
            assert!(!changed.bool("selected"));
            assert_eq!(
                (changed.str("tone"), changed.str("icon_tone")),
                (tone, "success")
            );
        }

        for (path, name, tone) in [
            ("README", "README", "default"),
            ("src/main.rs", "main.rs", "warning"),
        ] {
            let mut expected = files.row(line(path, name, LineKind::File));
            assert_eq!(
                (expected.str("tone"), expected.str("icon_tone")),
                ("default", tone)
            );
            assert!(!expected.bool("selected"));
            expected["selected"] = json!(true);
            assert_eq!(
                files.row_selected(line(path, name, LineKind::File), Some(path)),
                expected
            );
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
