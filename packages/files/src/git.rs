// Адаптировано из Zed: crates/editor/src/items.rs (entry_git_aware_label_color)
//! Git status of project entries and the label colour it gives them.

use std::{borrow::Cow, cell::OnceCell, collections::HashMap, sync::Arc};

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
}

#[derive(Default)]
pub struct Git {
    pub repository: bool,
    /// A changed path remains present even when its server status has no color.
    files: HashMap<Box<str>, FileStatus>,
    /// Derived only when a directory is displayed; `""` is the session folder.
    folders: OnceCell<HashMap<Box<str>, Status>>,
}

impl Git {
    pub fn poll(host: &Host, legacy: &mut bool) -> Result<Self> {
        if !*legacy {
            match host.deferred_shared_api("/workspace/changes/paths", &[]) {
                Ok(changes) => return Ok(Self::parse(changes)),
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
            .map(Self::parse)
    }

    pub fn parse(changes: impl Into<Arc<Value>>) -> Self {
        let changes = changes.into();
        let mut git = Self {
            repository: changes.bool("repository"),
            ..Self::default()
        };
        match Arc::try_unwrap(changes) {
            // The SDK may keep a read snapshot. Copy the retained keys only,
            // not the whole JSON reply (including any legacy metadata).
            Err(shared) => {
                for entry in shared.list("entries") {
                    git.record(entry.str("path").into(), entry.str("status"));
                }
            }
            Ok(mut owned) => {
                let Some(Value::Array(entries)) = owned.get_mut("entries").map(Value::take) else {
                    return git;
                };
                drop(owned);
                for mut entry in entries {
                    if let Some(Value::String(path)) = entry.get_mut("path").map(Value::take) {
                        git.record(path.into(), entry.str("status"));
                    }
                }
            }
        }
        git
    }

    fn record(&mut self, path: Cow<'_, str>, raw: &str) {
        if path.is_empty() || path.starts_with("../") {
            return;
        }
        let status = Status::parse(raw);
        // The last row owns file actions, but folder color uses every row.
        self.files
            .entry(path.into())
            .and_modify(|file| {
                file.latest = status;
                file.strongest = file.strongest.max(status);
            })
            .or_insert(FileStatus {
                latest: status,
                strongest: status,
            });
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

    pub(super) fn first_folder(&self, path: &str) -> RowStatus {
        // A second collapsed folder (or an earlier render) has already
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
    use super::*;
    use proteus_extension::json;

    fn observed(git: &Git, path: &str, directory: bool) -> (Option<Status>, bool, bool) {
        let row = git.row(path, directory);
        (row.color(), row.changed(), row.restorable())
    }

    #[test]
    fn folders_take_the_strongest_status_below() {
        let git = Git::parse(json!({"repository": true, "entries": [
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
            let git = Git::parse(json!({"repository": true, "entries": entries}));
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
    fn decoded_git_paths_reuse_exact_buffers_and_accept_spare_capacity() {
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

        let git = Git::parse(response);
        let (owned, status) = git.files.get_key_value("folder/файл.rs").unwrap();
        assert_eq!(owned.as_ptr(), exact_ptr);
        assert_eq!(status.latest, Some(Status::Modified));
        let status = git.files.get("folder/other.rs").unwrap();
        assert_eq!(status.latest, Some(Status::Deleted));
        assert_eq!(observed(&git, "folder", true).0, Some(Status::Deleted));
    }

    #[test]
    fn cached_and_owned_status_have_the_same_projection_without_pinning_the_reply() {
        let reply = Arc::new(json!({"repository": true, "entries": [
            {"path":"src/файл.rs","status":"conflict"},
            {"path":"src/файл.rs","status":"unknown"},
            {"path":"src/a.rs","status":"deleted"},
            {"path":"src/b.rs","status":false},
            {"path":"../outside","status":"modified"},
            {"path":7}, {}, null
        ]}));
        let cached = Git::parse(Arc::clone(&reply));
        assert_eq!(Arc::strong_count(&reply), 1);
        let owned = Git::parse(reply);
        assert!(cached.repository);
        assert_eq!(cached.files.len(), 3);
        for path in ["src/файл.rs", "src/a.rs", "src/b.rs", "../outside", ""] {
            assert_eq!(
                observed(&cached, path, false),
                observed(&owned, path, false)
            );
        }
        assert_eq!(cached.folder_colors(), owned.folder_colors());
        assert_eq!(observed(&cached, "src", true).0, Some(Status::Conflict));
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
        let git = Git::parse(json!({"repository":true,"entries":[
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
