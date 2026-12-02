mod document;
mod git;
mod icons;
mod menu;
mod operations;
mod paths;
mod tree;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use proteus_extension::ui::{Node, fill, muted, text};
use proteus_extension::{Extension, Host, Map, Result, Surface, Value, ValueExt, json, run};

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
    /// Fetched documents by path and mode (`file` or `diff`).
    documents: HashMap<(String, String), document::SavedDocument>,
    /// Live document views in this session, shared across its windows.
    document_views: HashMap<String, String>,
    modes: HashMap<String, String>,
    legacy_git_status: bool,
}

impl Extension for Files {
    fn poll(&self) -> Option<Duration> {
        Some(POLL)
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
                let root = self.panel(host, refreshed)?;
                host.show_with_keys(view, root, json!({"escape": "escape"}));
            }
            Surface::Document => {
                let children = self.document(host, argument.unwrap_or(""));
                host.show_shared_fill(view, children);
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
        self.git = Git::poll(host, &mut self.legacy_git_status).unwrap_or_default();
        self.project.invalidate(std::mem::take(&mut self.stale));
        self.deadline = Some(Instant::now() + POLL);
        true
    }

    fn root_label(&self, host: &Host) -> String {
        let folder = self
            .cwd
            .as_deref()
            .or(host.workspace.as_deref())
            .unwrap_or("");
        match paths::name(folder) {
            "" => "Проект".to_owned(),
            name => name.to_owned(),
        }
    }

    fn absolute(cwd: Option<&str>, path: &str) -> String {
        match cwd {
            Some(cwd) => paths::absolute(cwd, path),
            None if path.is_empty() => ".".to_owned(),
            None => path.to_owned(),
        }
    }

    fn panel(&mut self, host: &Host, refreshed: bool) -> Result<Value> {
        let mut load = workspace_listing(host);
        let root = self.project.root_listing(&mut load)?;
        if self.cwd.is_none() {
            self.cwd = root.workspace_path.clone().or_else(|| {
                if !refreshed {
                    return None;
                }
                // Retained Core versions do not send the root in the listing.
                let sessions = host.api("/sessions/current", &[]).ok()?;
                sessions
                    .as_array()?
                    .iter()
                    .find(|summary| Some(summary.str("session_dir")) == host.session.as_deref())?
                    .opt_str("workspace_path")
                    .filter(|cwd| !cwd.is_empty())
                    .map(str::to_owned)
            });
        }
        let label = self.root_label(host);
        let mut rows = self.project_rows(&label, &mut load)?;
        if self
            .selected
            .as_deref()
            .is_some_and(|selected| !self.project.exists(selected))
        {
            self.selected = None;
            // Preserve the post-traversal selection check even for malformed
            // listings that return entries outside their declared parent.
            for row in &mut rows {
                if row.bool("selected") {
                    row["selected"] = Value::Bool(false);
                }
            }
        }
        let mut children = Vec::new();
        if let Some(error) = &self.error {
            children.push(text(error).with("tone", "danger"));
        }
        if self.project.truncated {
            children.push(muted(
                "Часть папок показана не полностью: слишком много файлов.",
            ));
        }
        if rows.len() == 1 && self.project.is_expanded("") {
            children.push(muted("Папка пуста."));
        }
        children.push(Self::tree("files", rows));
        Ok(fill(children))
    }

    fn project_rows(&mut self, label: &str, load: &mut tree::Loader) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        let git = &self.git;
        let cwd = self.cwd.as_deref();
        let selected = self.selected.as_deref();
        self.project.visit_lines(label, load, |line| {
            rows.push(Self::project_row(line, git, cwd, selected));
        })?;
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
        Self::project_row(line, &self.git, self.cwd.as_deref(), self.selected.as_deref())
    }

    fn project_row(line: Line, git: &Git, cwd: Option<&str>, selected: Option<&str>) -> Value {
        let path = line.path.as_str();
        let directory = line.kind == Kind::Directory;
        let selected = !directory && selected == Some(path);
        let (status, changed, restorable) = git.row(path, directory);
        let absolute = Self::absolute(cwd, path);
        let items = menu::build(&menu::Target {
            path,
            directory,
            absolute: &absolute,
            repository: git.repository,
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
        let mut row = json!({
            "id": null,
            "label": null,
            "depth": line.depth,
            "expanded": line.expanded,
            "tone": tone,
            "selected": selected,
            "icon": icon,
            "icon_tone": icon_tone,
            "hint": null,
            "menu": null,
        });
        row["id"] = if line.path.is_empty() {
            Value::from(ROOT)
        } else {
            tight_text(line.path)
        };
        row["label"] = tight_text(line.label);
        row["hint"] = tight_text(absolute);
        row["menu"] = compact_menu(Value::Array(items));
        row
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
        host.api("/workspace/list", &[("path", path)])
            .map(tree::Listing::parse)
    }
}

fn tight_text(value: String) -> Value {
    Value::String(String::from(value.into_boxed_str()))
}

fn compact_menu(value: Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut compact = Map::with_capacity(fields.len());
            for (key, value) in fields {
                compact.insert(key, compact_menu(value));
            }
            Value::Object(compact)
        }
        Value::Array(items) => {
            let mut items = items.into_boxed_slice();
            for value in &mut *items {
                *value = compact_menu(value.take());
            }
            Value::Array(items.into_vec())
        }
        Value::String(text) => tight_text(text),
        other => other,
    }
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
