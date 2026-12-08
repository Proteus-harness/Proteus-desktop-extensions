mod document;
mod git;
mod icons;
mod menu;
mod operations;
mod paths;
mod tree;

use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Weak as WeakRoot};
use std::time::{Duration, Instant};

use proteus_extension::ui::{Node, compact_menu, fill, muted, text};
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, json, run};

use git::Git;
use tree::{Kind, Line, Project};

const POLL: Duration = Duration::from_secs(5);
/// Tree id of the session folder row; entry paths never equal it.
const ROOT: &str = ".";

#[derive(Default)]
struct Files {
    project: Project,
    git: Git,
    /// Absolute folder of the addressed session.
    cwd: Option<String>,
    selected: Option<String>,
    deadline: Option<Instant>,
    /// The next refresh lists every folder again, not only the open ones.
    stale: bool,
    /// Failure of the last file operation, shown above the tree.
    error: Option<String>,
    mutation: Option<(proteus_extension::PendingHttp, operations::Mutation)>,
    /// Fetched documents by path and mode (`file` or `diff`).
    documents: document::Documents,
    /// Live document views in this session, shared across its windows.
    document_views: HashMap<String, document::DocumentView>,
    panel_inputs: HashMap<String, Rc<PanelInputs>>,
    // Sibling panels of this session usually publish the same snapshot.
    // The hint never keeps rows alive after their views release them.
    last_panel_inputs: Weak<PanelInputs>,
    last_panel_root: WeakRoot<Value>,
    modes: HashMap<String, String>,
    legacy_git_status: bool,
    expanding_subtree: Option<String>,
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
    rows: Vec<(Line, (Option<git::Status>, bool, bool))>,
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
            self.changed();
        }
    }

    fn render(
        &mut self,
        host: &mut Host,
        view: &str,
        surface: Surface,
        argument: Option<&str>,
    ) -> Result {
        if surface == Surface::Preview {
            let mut load = |path: &str| {
                Ok(tree::Listing::parse(match path {
                    "" => {
                        json!({"entries":[{"name":"src","path":"src","kind":"directory"},{"name":"README.md","path":"README.md","kind":"file"}]})
                    }
                    "src" => {
                        json!({"entries":[{"name":"main.rs","path":"src/main.rs","kind":"file"},{"name":"ui.rs","path":"src/ui.rs","kind":"file"}]})
                    }
                    _ => json!({"entries":[]}),
                }))
            };
            self.project.expanded.insert("src".into());
            let rows = self.project_rows("Пример проекта", &mut load)?;
            host.show(view, Self::tree("files-preview", rows));
            return Ok(());
        }
        self.finish_mutation(host);
        self.continue_expansion(host);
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
                let refreshed = self.refresh(host);
                let inputs = match self.panel_inputs(host, refreshed) {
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
                self.selected = value.opt_str("id").map(str::to_owned);
            }
            return Ok(());
        }
        match action {
            "escape" => host.focus(view, None),
            "files" => self.file(host, value.str("id"), value.str("event")),
            _ => self.operation(host, action, value),
        }
        Ok(())
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.panel_inputs.remove(view);
        self.track_document_view(view, None);
    }
}

impl Files {
    /// Workspace changed outside the panel: list everything again.
    fn changed(&mut self) {
        self.deadline = None;
        self.stale = true;
    }

    fn refresh(&mut self, host: &Host) -> bool {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return false;
        }
        // Without Git (or when status fails) the tree simply stays uncoloured.
        match Git::poll(host, &mut self.legacy_git_status) {
            Ok(git) => self.git = git,
            Err(error) if error.is::<proteus_extension::HttpPending>() => return false,
            Err(_) => self.git = Git::default(),
        }
        self.project.invalidate(std::mem::take(&mut self.stale));
        self.deadline = Some(Instant::now() + POLL);
        true
    }

    fn root_label(folder: Option<&str>) -> String {
        match paths::name(folder.unwrap_or("")) {
            "" => "Проект".to_owned(),
            name => name.to_owned(),
        }
    }

    // Retained Core versions do not send the root in the listing.
    fn legacy_workspace_path(host: &Host) -> Option<String> {
        let sessions = host.deferred_api("/sessions/current", &[]).ok()?;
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

    fn panel_inputs(&mut self, host: &Host, refreshed: bool) -> Result<PanelInputs> {
        let mut load = workspace_listing(host);
        let cwd = &mut self.cwd;
        let git = &self.git;
        let mut rows = Vec::new();
        self.project.visit_lines(
            |workspace_path| {
                if cwd.is_none() {
                    *cwd = workspace_path.map(str::to_owned);
                    if cwd.is_none() && refreshed {
                        *cwd = Self::legacy_workspace_path(host);
                    }
                }
                Self::root_label(cwd.as_deref().or(host.workspace.as_deref()))
            },
            &mut load,
            |line| {
                let status = Self::row_status(git, &line);
                rows.push((line, status));
            },
        )?;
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
            truncated: self.project.truncated,
        })
    }

    fn panel_snapshot(
        &self,
        view: &str,
        inputs: PanelInputs,
        poll: bool,
    ) -> Option<Rc<PanelInputs>> {
        let previous = self.panel_inputs.get(view);
        if let Some(previous) = previous
            && previous.as_ref() == &inputs
        {
            return (!poll).then(|| Rc::clone(previous));
        }
        Some(
            self.last_panel_inputs
                .upgrade()
                // A pointer-identical snapshot just failed the comparison above.
                .filter(|last| previous.is_none_or(|seen| !Rc::ptr_eq(seen, last)))
                .filter(|last| last.as_ref() == &inputs)
                .unwrap_or_else(|| Rc::new(inputs)),
        )
    }

    fn share_panel(&mut self, view: &str, inputs: Rc<PanelInputs>) -> Arc<Value> {
        let hint = Rc::downgrade(&inputs);
        // Share only the root emitted from these exact inputs. The SDK owns
        // it while shown; close or rebind must not keep a hidden tree alive.
        let root = if hint.ptr_eq(&self.last_panel_inputs)
            && let Some(root) = self.last_panel_root.upgrade()
        {
            root
        } else {
            Arc::new(Self::panel(&inputs))
        };
        self.last_panel_inputs = hint;
        self.last_panel_root = Arc::downgrade(&root);
        self.panel_inputs.insert(view.to_owned(), inputs);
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
        if inputs.rows.len() == 1 && inputs.rows[0].0.expanded == Some(true) {
            children.push(muted("Папка пуста."));
        }
        let rows = inputs
            .rows
            .iter()
            .map(|(line, status)| {
                Self::project_row(
                    line.clone(),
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

    fn project_rows(&mut self, label: &str, load: &mut tree::Loader) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        let git = &self.git;
        let cwd = self.cwd.as_deref();
        let selected = self.selected.as_deref();
        self.project.visit_lines(
            |_| label.to_owned(),
            load,
            |line| {
                let status = Self::row_status(git, &line);
                rows.push(Self::project_row(
                    line,
                    status,
                    git.repository,
                    cwd,
                    selected,
                ));
            },
        )?;
        Ok(rows)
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
            line,
            status,
            self.git.repository,
            self.cwd.as_deref(),
            self.selected.as_deref(),
        )
    }

    fn row_status(git: &Git, line: &Line) -> (Option<git::Status>, bool, bool) {
        let directory = line.kind == Kind::Directory;
        // Open folders and the root use fixed tones, and folder menus do not
        // expose file diff/restore actions. Only a collapsed folder needs tint.
        if directory && (line.expanded == Some(true) || line.path.is_empty()) {
            (None, false, false)
        } else {
            git.row(&line.path, directory)
        }
    }

    fn project_row(
        line: Line,
        (status, changed, restorable): (Option<git::Status>, bool, bool),
        repository: bool,
        cwd: Option<&str>,
        selected: Option<&str>,
    ) -> Value {
        let path = line.path.as_str();
        let directory = line.kind == Kind::Directory;
        let selected = !directory && selected == Some(path);
        let absolute = Self::absolute(cwd, path);
        let items = menu::build(&menu::Target {
            path,
            directory,
            absolute: &absolute,
            repository,
            changed,
            restorable,
        });
        let icon = match line.expanded {
            Some(open) => icons::folder(open),
            None => icons::file(path, line.kind == Kind::Symlink),
        };
        let (tone, icon_tone) = match line.expanded {
            Some(true) => ("default", "default"),
            Some(false) if path.is_empty() => ("muted", "muted"),
            Some(false) => ("muted", status.map_or("muted", git::Status::tone)),
            None => ("default", status.map_or("default", git::Status::tone)),
        };
        // These strings already belong to the row. The menu needs the same
        // compact nested containers as the former JSON conversion, but its
        // keys and payloads do not need to be copied to achieve that.
        let id = if line.path.is_empty() {
            Value::from(ROOT)
        } else {
            tight_text(line.path)
        };
        Value::Object(serde_json::Map::from_iter([
            ("id".into(), id),
            ("label".into(), tight_text(line.label)),
            ("depth".into(), line.depth.into()),
            (
                "expanded".into(),
                line.expanded.map_or(Value::Null, Value::Bool),
            ),
            ("tone".into(), tone.into()),
            ("selected".into(), selected.into()),
            ("icon".into(), icon.into()),
            ("icon_tone".into(), icon_tone.into()),
            ("hint".into(), tight_text(absolute)),
            ("menu".into(), compact_menu(items)),
        ]))
    }

    fn file(&mut self, host: &Host, id: &str, event: &str) {
        let path = if id == ROOT { "" } else { id };
        self.selected = Some(path.to_owned());
        if matches!(event, "select" | "open") {
            self.error = None;
        }
        if self.project.kind(path) == Some(Kind::Directory) {
            let mut load = workspace_listing(host);
            let open = self.project.is_expanded(path);
            match event {
                // Zed toggles a folder on click and on Enter.
                "select" | "open" if open => self.project.collapse(path),
                "select" | "open" | "expand" => self.project.expand(path, &mut load),
                "collapse" => self.project.collapse(path),
                _ => {}
            }
        } else if matches!(event, "select" | "preview" | "open") && !path.is_empty() {
            self.modes.insert(path.to_owned(), "file".to_owned());
            host.browse_document(path, event);
        }
    }
}

fn workspace_listing(host: &Host) -> impl FnMut(&str) -> Result<tree::Listing> + '_ {
    |path| {
        host.deferred_api("/workspace/list", &[("path", path)])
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

    fn line(path: &str, label: &str, kind: Kind, expanded: Option<bool>) -> Line {
        Line {
            path: path.to_owned(),
            label: label.to_owned(),
            depth: 1,
            kind,
            expanded,
        }
    }

    #[test]
    fn sibling_panels_share_equal_rows_but_keep_independent_shown_state() {
        fn inputs(selected: Option<&str>) -> PanelInputs {
            PanelInputs {
                rows: (0..2048)
                    .map(|i| {
                        let label = format!("file-{i}");
                        (line(&label, &label, Kind::File, None), (None, false, false))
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
        ) -> Option<(Rc<PanelInputs>, Arc<Value>)> {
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
    fn poll_comparison_only_tracks_git_status_used_by_rows() {
        let git = |status| {
            Git::parse(json!({"repository": true, "entries": [
                {"path": "folder/a.rs", "status": status},
            ]}))
        };
        let modified = git("modified");
        let deleted = git("deleted");
        let status = |git, path, open| {
            let line = line(path, path, Kind::Directory, Some(open));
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
        let mut edited = line("src/main.rs", "main.rs", Kind::File, None);
        edited.path.reserve(256);
        edited.label.reserve(256);
        let row = files.row(edited);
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

        let folder = files.row(line("docs", "docs", Kind::Directory, Some(false)));
        assert_eq!(
            (folder.str("tone"), folder.str("icon")),
            ("muted", "folder")
        );
        for (expanded, tone) in [(false, "muted"), (true, "default")] {
            let clean = files.row(line("assets", "assets", Kind::Directory, Some(expanded)));
            assert_eq!((clean.str("tone"), clean.str("icon_tone")), (tone, tone));
            files.selected = Some("docs".to_owned());
            let changed = files.row(line("docs", "docs", Kind::Directory, Some(expanded)));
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
            let mut expected = files.row(line(path, name, Kind::File, None));
            assert_eq!(
                (expected.str("tone"), expected.str("icon_tone")),
                ("default", tone)
            );
            assert!(!expected.bool("selected"));
            expected["selected"] = json!(true);
            files.selected = Some(path.to_owned());
            assert_eq!(files.row(line(path, name, Kind::File, None)), expected);
        }

        let root = files.row(Line {
            depth: 0,
            ..line("", "proj", Kind::Directory, Some(true))
        });
        assert_eq!((root.str("id"), root.str("icon")), (ROOT, "folder-open"));
        assert_eq!(
            (root.str("tone"), root.str("icon_tone")),
            ("default", "default")
        );
        assert_eq!(root.str("hint"), "/w/proj");
        assert_eq!(root.list("menu").len(), 4);
        let closed_root = files.row(line("", "proj", Kind::Directory, Some(false)));
        assert_eq!(
            (closed_root.str("tone"), closed_root.str("icon_tone")),
            ("muted", "muted")
        );
    }
}
