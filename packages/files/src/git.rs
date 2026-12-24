// Адаптировано из Zed: crates/editor/src/items.rs (entry_git_aware_label_color)
//! Git status of project entries and the label colour it gives them.

use std::{cell::OnceCell, collections::HashMap, sync::Arc};

use proteus_extension::{ApiError, Host, Result, Value, ValueExt};

use crate::paths;

/// Strength of a change; a folder shows the strongest one below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Added,
    Modified,
    Deleted,
    Conflict,
}

impl Status {
    pub fn parse(status: &str) -> Option<Self> {
        Some(match status {
            "conflict" => Self::Conflict,
            "deleted" => Self::Deleted,
            "modified" | "renamed" => Self::Modified,
            "added" | "untracked" => Self::Added,
            _ => return None,
        })
    }
    /// Conflicts and edits are yellow, deletions red, new files green.
    pub fn tone(self) -> &'static str {
        match self {
            Self::Conflict | Self::Modified => "warning",
            Self::Deleted => "danger",
            Self::Added => "success",
        }
    }
}

/// One projected Git state per row. A changed file can lack a known color,
/// and a folder with a color advertises no file operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowStatus {
    Clean,
    Folder(Status),
    Changed(Option<Status>),
}

impl RowStatus {
    pub fn color(self) -> Option<Status> {
        match self {
            Self::Clean => None,
            Self::Folder(color) => Some(color),
            Self::Changed(color) => color,
        }
    }

    pub fn changed(self) -> bool {
        matches!(self, Self::Changed(_))
    }

    pub fn restorable(self) -> bool {
        matches!(
            self,
            Self::Changed(Some(Status::Modified | Status::Deleted))
        )
    }
}

struct FileStatus {
    latest: Option<Status>,
    strongest: Option<Status>,
    // None means not yet seen in this refresh. Some(None) remembers an
    // existing entry that had no recognized color.
    previous: Option<Option<Status>>,
}

#[derive(Default)]
pub struct Git {
    pub repository: bool,
    pub truncated: bool,
    /// A changed path remains present even when its server status has no color.
    files: HashMap<Box<str>, FileStatus>,
    /// Derived only when a directory is displayed; `""` is the session folder.
    folders: OnceCell<HashMap<Box<str>, Status>>,
}

impl Git {
    pub fn poll(host: &Host, legacy: &mut bool) -> Result<Arc<Value>> {
        if !*legacy {
            match host.deferred_shared_api("/workspace/changes/paths", &[]) {
                Ok(changes) => return Ok(changes),
                Err(error)
                    if error.downcast_ref::<ApiError>().is_some_and(|error| {
                        error.status == 404 && error.message == "unknown app-server HTTP endpoint"
                    }) =>
                {
                    *legacy = true;
                }
                Err(error) => return Err(error),
            }
        }
        host.deferred_shared_api("/workspace/changes", &[])
    }

    #[cfg(test)]
    pub fn parse(changes: &Value) -> Self {
        let mut git = Self::default();
        git.apply_snapshot(changes);
        git
    }

    pub(super) fn apply_snapshot(&mut self, changes: &Value) {
        self.repository = changes.bool("repository");
        self.truncated = changes.bool("truncated");
        let mut changed_colors = false;
        for entry in changes.list("entries") {
            let path = entry.str("path");
            if path.is_empty() || path.starts_with("../") {
                continue;
            }
            let status = Status::parse(entry.str("status"));
            // Borrow the decoded path while refreshing an existing slot.
            // The last row owns file actions; all duplicates color folders.
            if let Some(file) = self.files.get_mut(path) {
                file.latest = status;
                if file.previous.is_none() {
                    file.previous = Some(file.strongest);
                    file.strongest = status;
                } else {
                    file.strongest = file.strongest.max(status);
                }
            } else {
                changed_colors = true;
                self.files.insert(
                    path.into(),
                    FileStatus {
                        latest: status,
                        strongest: status,
                        previous: Some(None),
                    },
                );
            }
        }
        self.files.retain(|_, file| match file.previous.take() {
            Some(previous) => {
                changed_colors |= previous != file.strongest;
                true
            }
            None => {
                changed_colors = true;
                false
            }
        });
        if changed_colors {
            self.release_folder_colors();
        }
        // In-place reconciliation must still return a large obsolete map
        // after a commit, branch switch, or empty report.
        if self.files.capacity() > 128 && self.files.len().saturating_mul(2) < self.files.capacity() {
            self.files.shrink_to_fit();
        }
    }

    fn folder_colors(&self) -> &HashMap<Box<str>, Status> {
        self.folders.get_or_init(|| {
            let mut folders = HashMap::new();
            for (path, file) in &self.files {
                let Some(status) = file.strongest else {
                    continue;
                };
                for parent in paths::parents(path) {
                    match folders.get_mut(parent) {
                        // Ancestors already carry at least the status of this folder.
                        Some(strongest) if *strongest >= status => break,
                        Some(strongest) => *strongest = status,
                        None => {
                            folders.insert(parent.into(), status);
                        }
                    }
                }
            }
            folders
        })
    }

    pub(super) fn release_folder_colors(&mut self) {
        // File documents still need direct status, but only tree panels
        // need the ancestor rollup. Rebuild it lazily on the next panel.
        self.folders.take();
    }

    pub(super) fn first_folder(&self, path: &str) -> RowStatus {
        // A second visible folder (or an earlier render) has already
        // paid for the index. Otherwise answer just the one visible query.
        if self.folders.get().is_some() {
            return self.row(path, true);
        }
        self.files
            .iter()
            .filter_map(|(file, status)| {
                let color = status.strongest?;
                let file = file.trim_end_matches('/');
                (file != path && paths::within(file, path)).then_some(color)
            })
            .max()
            .map_or(RowStatus::Clean, RowStatus::Folder)
    }

    pub fn row(&self, path: &str, directory: bool) -> RowStatus {
        if directory {
            return self
                .folder_colors()
                .get(path)
                .copied()
                .map_or(RowStatus::Clean, RowStatus::Folder);
        }
        self.files
            .get(path)
            .map_or(RowStatus::Clean, |entry| RowStatus::Changed(entry.latest))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use proteus_extension::json;

    fn observed(git: &Git, path: &str, directory: bool) -> (Option<Status>, bool, bool) {
        let row = git.row(path, directory);
        (row.color(), row.changed(), row.restorable())
    }

    #[test]
    fn only_mounted_tree_panels_own_the_derived_folder_colors() {
        use crate::{Files, PanelInputs};
        use proteus_extension::{Extension, Surface};

        let changes: Vec<_> = (0..1_000)
            .map(|index| {
                json!({
                    "path": format!("projects/item-{index}/src/file.rs"),
                    "status": if index == 0 { "conflict" } else { "modified" },
                })
            })
            .collect();
        let mut files = Files::default();
        files.git = Git::parse(&json!({"repository":true, "entries":changes}));
        let mut host = Host::default();
        let inputs = || PanelInputs {
            cwd: None,
            selected: None,
            error: None,
            repository: true,
            truncated: false,
            git_truncated: false,
            rows: Vec::new(),
        };
        files.panel_root("first", inputs(), false);
        files.panel_root("second", inputs(), false);
        assert_eq!(
            files.git.row("projects", true),
            RowStatus::Folder(Status::Conflict)
        );
        let parked = |files: &Files| files.git.folders.get().map_or(0, HashMap::len);
        assert_eq!(parked(&files), 2_002);

        // A surviving panel holds the index. A separate file tab needs
        // only direct status for its Changes button and does not hold it.
        let path = "projects/item-0/src/file.rs";
        files.track_document_view("file", Some(path));
        files.closed(&mut host, "first");
        assert_eq!(parked(&files), 2_002);
        files
            .render(&mut host, "second", Surface::Preview, None)
            .unwrap();
        assert_eq!(
            parked(&files),
            0,
            "the last tree panel released its mounted location, not its derived colors"
        );
        assert_eq!(
            files.git.row(path, false),
            RowStatus::Changed(Some(Status::Conflict))
        );
        assert_eq!(parked(&files), 0);
        assert!(files.git.repository);

        files.panel_root("reopened", inputs(), false);
        assert_eq!(
            files.git.row("projects", true),
            RowStatus::Folder(Status::Conflict)
        );
        assert_eq!(parked(&files), 2_002);
        files.closed(&mut host, "reopened");
        assert_eq!(parked(&files), 0);
    }

    #[test]
    fn failed_last_tree_publication_releases_the_derived_folder_index() {
        use crate::{Files, tree::Listing};
        use proteus_extension::{Extension, Surface};

        let changes: Vec<_> = (0..2048)
            .map(|i| json!({"path":format!("projects/item-{i}/src/file.rs"),"status":"modified"}))
            .collect();
        let mut files = Files {
            git: Git::parse(&json!({"repository":true,"entries":changes})),
            deadline: Some(std::time::Instant::now() + crate::POLL),
            ..Files::default()
        };
        // Start both real panel renders from a previously successful listing.
        files.project.lines("fixture", &mut |path: &str| {
            Ok(if path.is_empty() {
                Listing::parse(&json!({"workspace_path":"/fixture","entries":[
                    {"name":"docs","path":"docs","kind":"directory"},
                    {"name":"projects","path":"projects","kind":"directory"}
                ]}))
            } else {
                Listing::default()
            })
        }).unwrap();
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        for view in ["left", "right"] {
            files.render(&mut host, view, Surface::Panel, None).unwrap();
        }
        let count = |files: &Files| files.git.folders.get().map_or(0, HashMap::len);
        assert_eq!(count(&files), 4_098);

        // A fresh listing is not available. Each failed render retires its
        // snapshot, but an independently published sibling still owns colors.
        files.project.invalidate(true);
        assert!(files.render(&mut host, "left", Surface::Panel, None).is_err());
        assert_eq!(count(&files), 4_098);
        assert!(files.render(&mut host, "right", Surface::Panel, None).is_err());
        assert_eq!(count(&files), 0, "failed renders left folder colors without an owner");
        assert!(files.panel_inputs.is_empty());
        assert_eq!(files.git.row("projects/item-0/src/file.rs", false),
            RowStatus::Changed(Some(Status::Modified)));
    }

    #[test]
    fn repeated_git_refreshes_preserve_only_the_still_valid_folder_index() {
        use std::time::Instant;

        let mut files = crate::Files::default();
        let mut now = Instant::now();
        let entries: Vec<_> = (0..2048)
            .map(
                |index| json!({"path":format!("src/crate{index}/deep/data.rs"),"status":"deleted"}),
            )
            .collect();
        let mut response = json!({"repository":true,"entries":entries});
        let first_path = "src/crate0/deep/data.rs";
        let folder = "src/crate0/deep";
        let refresh = |files: &mut crate::Files, at, body: &Value| {
            files.refresh_with(at, |_| Ok(Arc::new(body.clone())));
        };
        refresh(&mut files, now, &response);
        assert!(files.git.folders.get().is_none(), "still lazy");
        assert_eq!(
            files.git.row(folder, true),
            RowStatus::Folder(Status::Deleted)
        );
        let index = files.git.folders.get().unwrap();
        // One root, src, and two ancestors per changed file.
        assert_eq!(index.len(), 4098);
        let token = index.get_key_value(folder).unwrap().0.as_ptr();
        let known_paths = files.git.files.len();
        let mut reused_names = 0;
        for round in 0..16 {
            let names: Vec<_> = files
                .git
                .files
                .keys()
                .map(|name| (name.to_string(), name.as_ptr()))
                .collect();
            let latest = if round % 2 == 0 { "added" } else { "modified" };
            if round == 0 {
                // A duplicate changes the file action but not the directory color.
                response["entries"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"path":first_path,"status":latest}));
            } else {
                response["entries"][2048]["status"] = json!(latest);
            }
            now += crate::POLL;
            refresh(&mut files, now, &response);
            reused_names += names
                .iter()
                .filter(|(name, original)| {
                    files.git.files.get_key_value(name.as_str()).unwrap().0.as_ptr() == *original
                })
                .count();
            assert_eq!(
                files.git.row(first_path, false),
                RowStatus::Changed(Status::parse(latest))
            );
            let index = files
                .git
                .folders
                .get()
                .expect("an unchanged folder projection was discarded at refresh");
            assert_eq!(index.get_key_value(folder).unwrap().0.as_ptr(), token);
            assert_eq!(
                files.git.row(folder, true),
                RowStatus::Folder(Status::Deleted)
            );
        }

        eprintln!("{reused_names} unchanged path allocations reused across 16 status reads");
        assert_eq!(reused_names, 16 * known_paths);

        now += crate::POLL;
        response["entries"][0]["status"] = json!("conflict");
        refresh(&mut files, now, &response);
        assert!(files.git.folders.get().is_none(), "strongest color changed");
        assert_eq!(
            files.git.row(folder, true),
            RowStatus::Folder(Status::Conflict)
        );

        now += crate::POLL;
        response["entries"][0]["path"] = json!("src/other/deep/data.rs");
        refresh(&mut files, now, &response);
        assert!(files.git.folders.get().is_none(), "path moved");
        assert_eq!(
            files.git.row(folder, true),
            RowStatus::Folder(Status::Modified)
        );

        // An empty follow-up must not retain stale statuses or the large
        // table allocation after a commit clears the worktree.
        now += crate::POLL;
        refresh(&mut files, now, &json!({"repository":true,"entries":[]}));
        assert!(files.git.repository);
        assert!(files.git.files.is_empty());
        assert!(files.git.files.capacity() <= 128);
        assert!(files.git.folders.get().is_none());
        assert_eq!(files.git.row(first_path, false), RowStatus::Clean);
    }

    #[test]
    fn folders_take_the_strongest_status_below() {
        let git = Git::parse(&json!({"repository": true, "entries": [
            {"path": "src/a/x.py", "status": "untracked"},
            {"path": "src/b.rs", "status": "modified"},
            {"path": "lib/gone.c", "status": "deleted"},
            {"path": "lib/sub/both.c", "status": "conflict"},
            {"path": "../outside.rs", "status": "modified"},
        ]}));
        assert!(git.repository);
        assert_eq!(observed(&git, "src/a", true).0, Some(Status::Added));
        assert_eq!(observed(&git, "src", true).0, Some(Status::Modified));
        assert_eq!(observed(&git, "lib", true).0, Some(Status::Conflict));
        assert_eq!(observed(&git, "", true).0, Some(Status::Conflict));
        assert_eq!(observed(&git, "docs", true).0, None);
        assert_eq!(observed(&git, "lib/gone.c", false).0, Some(Status::Deleted));
        assert_eq!(observed(&git, "../outside.rs", false), (None, false, false));
        assert!(observed(&git, "src/b.rs", false).2 && !observed(&git, "src/a/x.py", false).2);
    }

    #[test]
    fn folder_rollup_matches_full_walk_for_shared_and_lexical_parents() {
        let rows = [
            ("src//папка/a.rs", "modified"),
            ("src//папка/b.rs", "added"),
            ("src/other/c.rs", "deleted"),
            ("src//папка/a.rs", "untracked"),
            ("src//папка/b.rs", "conflict"),
            ("src//папка/c.rs/", "renamed"),
            ("src/other/c.rs", "ignored"),
            ("src/other/no-status.rs", "unknown"),
            ("src/flat.rs", ""),
            ("root.rs", "untracked"),
            ("../skipped.rs", "conflict"),
            ("", "deleted"),
            ("///", "deleted"),
            ("/src/file.rs", "deleted"),
        ];
        for offset in 0..rows.len() {
            let mut expected_files = HashMap::new();
            let mut expected_folders = HashMap::new();
            let entries: Vec<_> = rows
                .iter()
                .cycle()
                .skip(offset)
                .take(rows.len())
                .map(|&(path, raw)| {
                    if !path.is_empty() && !path.starts_with("../") {
                        expected_files.insert(path.to_owned(), raw.to_owned());
                        if let Some(status) = Status::parse(raw) {
                            let mut parent = path.trim_end_matches('/');
                            while !parent.is_empty() {
                                parent = paths::parent(parent);
                                let strongest = expected_folders
                                    .entry(Box::<str>::from(parent))
                                    .or_insert(status);
                                *strongest = (*strongest).max(status);
                            }
                        }
                    }
                    json!({"path": path, "status": raw})
                })
                .collect();
            let git = Git::parse(&json!({"repository": true, "entries": entries}));
            assert_eq!(git.files.len(), expected_files.len(), "offset {offset}");
            for (path, raw) in expected_files {
                assert_eq!(
                    observed(&git, &path, false),
                    (
                        Status::parse(&raw),
                        true,
                        matches!(raw.as_str(), "modified" | "renamed" | "deleted"),
                    ),
                    "offset {offset}, path {path}"
                );
            }
            for (folder, color) in &expected_folders {
                assert_eq!(git.first_folder(folder), RowStatus::Folder(*color));
            }
            for path in ["sr", "src/flat.rs", "src//папка/a.rs", "absent"] {
                assert_eq!(git.first_folder(path), RowStatus::Clean);
            }
            assert!(git.folders.get().is_none());
            assert_eq!(git.folder_colors(), &expected_folders, "offset {offset}");
            for (folder, color) in &expected_folders {
                assert_eq!(git.first_folder(folder), RowStatus::Folder(*color));
            }
        }
    }

    #[test]
    fn decoded_git_paths_are_independent_of_tight_and_spare_buffers() {
        let exact = String::from("folder/файл.rs");
        assert_eq!(exact.capacity(), exact.len());
        let exact_ptr = exact.as_ptr();
        let mut spare = String::with_capacity(4096);
        spare.push_str("folder/other.rs");
        let mut response = json!({"repository": true, "entries": [
            {"path":null,"status":"renamed"},
            {"path":null,"status":"deleted"}
        ]});
        response["entries"][0]["path"] = Value::String(exact);
        response["entries"][1]["path"] = Value::String(spare);

        let git = Git::parse(&response);
        let (owned, status) = git.files.get_key_value("folder/файл.rs").unwrap();
        assert_ne!(owned.as_ptr(), exact_ptr);
        drop(response);
        assert_eq!(status.latest, Some(Status::Modified));
        let status = git.files.get("folder/other.rs").unwrap();
        assert_eq!(status.latest, Some(Status::Deleted));
        assert_eq!(observed(&git, "folder", true).0, Some(Status::Deleted));
    }

    #[test]
    fn cached_status_preserves_last_actions_and_strongest_folders_without_pinning_the_reply() {
        let reply = Arc::new(json!({"repository": true, "entries": [
            {"path":"src/файл.rs","status":"conflict"},
            {"path":"src/файл.rs","status":"unknown"},
            {"path":"src/a.rs","status":"deleted"},
            {"path":"src/b.rs","status":false},
            {"path":"../outside","status":"modified"},
            {"path":7}, {}, null
        ]}));
        let weak = Arc::downgrade(&reply);
        let cached = Git::parse(&reply);
        assert_eq!(Arc::strong_count(&reply), 1);
        drop(reply);
        assert!(weak.upgrade().is_none());
        assert!(cached.repository);
        assert_eq!(cached.files.len(), 3);
        for (path, expected) in [
            ("src/файл.rs", (None, true, false)),
            ("src/a.rs", (Some(Status::Deleted), true, true)),
            ("src/b.rs", (None, true, false)),
            ("../outside", (None, false, false)),
            ("", (None, false, false)),
        ] {
            assert_eq!(observed(&cached, path, false), expected);
        }
        assert_eq!(cached.folder_colors().len(), 2);
        for path in ["src", ""] {
            assert_eq!(
                observed(&cached, path, true),
                (Some(Status::Conflict), false, false)
            );
        }
    }

    #[test]
    fn tones_follow_zed_priority() {
        assert_eq!(Status::Conflict.tone(), "warning");
        assert_eq!(Status::Deleted.tone(), "danger");
        assert_eq!(Status::Modified.tone(), "warning");
        assert_eq!(Status::Added.tone(), "success");
        assert_eq!(Status::parse("renamed"), Some(Status::Modified));
        assert_eq!(Status::parse("ignored"), None);
    }

    #[test]
    fn changed_membership_survives_unknown_status_and_folder_rollup_sees_all_rows() {
        let git = Git::parse(&json!({"repository":true,"entries":[
            {"path":"edir/a","status":"conflict"},
            {"path":"edir/a","status":"unknown"},
            {"path":"edir/b","status":"ignored"},
            {"path":"edir/b","status":"deleted"},
            {"path":"edir/c","status":"modified"},
            {"path":"edir/c","status":false},
            {"path":"edir/d","status":"renamed"},
            {"path":"edir/e","status":""},
            {"path":"edir/f"},
            {"path":"other/g","status":"added"},
            {"path":"other/h","status":"untracked"},
            {"path":"other/i","status":"modified"},
            {"path":"other/j","status":"conflict"},
            {"path":"../out","status":"modified"},
            {"path":"","status":"deleted"}
        ]}));
        for path in ["edir/a", "edir/c", "edir/e", "edir/f"] {
            assert_eq!(observed(&git, path, false), (None, true, false));
        }
        for path in ["edir/z", "../out", ""] {
            assert_eq!(observed(&git, path, false), (None, false, false));
        }
        assert_eq!(
            observed(&git, "edir/b", false),
            (Some(Status::Deleted), true, true)
        );
        assert_eq!(
            observed(&git, "edir/d", false),
            (Some(Status::Modified), true, true)
        );
        assert_eq!(
            observed(&git, "other/g", false),
            (Some(Status::Added), true, false)
        );
        assert_eq!(
            observed(&git, "other/h", false),
            (Some(Status::Added), true, false)
        );
        assert_eq!(
            observed(&git, "other/i", false),
            (Some(Status::Modified), true, true)
        );
        assert_eq!(
            observed(&git, "other/j", false),
            (Some(Status::Conflict), true, false)
        );
        assert!(git.folders.get().is_none());
        assert_eq!(
            observed(&git, "edir", true),
            (Some(Status::Conflict), false, false)
        );
        assert_eq!(
            observed(&git, "", true),
            (Some(Status::Conflict), false, false)
        );
    }
}

#[cfg(test)]
#[test]
fn the_live_file_tab_keeps_status_until_the_last_files_consumer_closes() {
    use crate::{Files, POLL, tree::Listing};
    use proteus_extension::{Extension, Surface, json};
    use std::time::Instant;

    let paths: Vec<_> = (0..1000)
        .map(|n| json!({"path":format!("generated-file-{n}.rs"),"status":"modified"}))
        .collect();
    let response = Arc::new(json!({"repository":true,"entries":paths}));
    let deadline = Instant::now() + POLL;
    let mut files = Files {
        git: Git::parse(&response),
        deadline: Some(deadline),
        ..Files::default()
    };
    files.project.lines("fixture", &mut |_: &str| Ok(Listing::default())).unwrap();
    let mut host = Host::default();
    host.session = Some("/fixture".into());
    files.render(&mut host, "tree", Surface::Panel, None).unwrap();
    files.render(&mut host, "file", Surface::Document, Some("generated-file-0.rs")).unwrap();
    files.closed(&mut host, "tree");
    assert_eq!(files.git.files.len(), 1000);
    assert!(files.git.row("generated-file-0.rs", false).changed());

    files.closed(&mut host, "file");
    eprintln!("{} direct Git paths retained with no Files consumer", files.git.files.len());
    assert!(files.git.files.is_empty());
    assert_eq!(files.deadline, Some(deadline), "tree polling is independent");

    let mut refreshed = false;
    files.refresh_with(Instant::now(), |_| {
        refreshed = true;
        Ok(Arc::clone(&response))
    });
    assert!(refreshed, "a reopened view must not wait for the tree timer");
    assert_eq!(files.git.files.len(), 1000);
}
