// Адаптировано из Zed: crates/editor/src/items.rs (entry_git_aware_label_color)
//! Git status of project entries and the label colour it gives them.

use std::{cell::OnceCell, collections::HashMap};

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

struct FileStatus {
    latest: Option<Status>,
    strongest: Option<Status>,
}

#[derive(Default)]
pub struct Git {
    pub repository: bool,
    /// A changed path remains present even when its server status has no color.
    files: HashMap<String, FileStatus>,
    /// Derived only when a directory is displayed; `""` is the session folder.
    folders: OnceCell<HashMap<String, Status>>,
}

impl Git {
    pub fn poll(host: &Host, legacy: &mut bool) -> Result<Self> {
        if !*legacy {
            match host.deferred_api("/workspace/changes/paths", &[]) {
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
        host.deferred_api("/workspace/changes", &[])
            .map(Self::parse)
    }

    pub fn parse(mut changes: Value) -> Self {
        let mut git = Self {
            repository: changes.bool("repository"),
            ..Self::default()
        };
        let Some(Value::Array(entries)) = changes.get_mut("entries").map(Value::take) else {
            return git;
        };
        // The legacy response can include unused metadata. Do not keep it
        // alive while constructing the retained Git decoration cache.
        drop(changes);
        for mut entry in entries {
            let Some(Value::String(path)) = entry.get_mut("path").map(Value::take) else {
                continue;
            };
            if path.is_empty() || path.starts_with("../") {
                continue;
            }
            let status = Status::parse(entry.str("status"));
            // Move exact-fit decoded keys, but keep the old compact capacity
            // when a caller's string owns more storage than its visible path.
            let path = if path.capacity() == path.len() {
                path
            } else {
                path.as_str().to_owned()
            };
            // The last row owns file actions, but folder color uses every row.
            git.files
                .entry(path)
                .and_modify(|file| {
                    file.latest = status;
                    file.strongest = file.strongest.max(status);
                })
                .or_insert(FileStatus {
                    latest: status,
                    strongest: status,
                });
        }
        git
    }

    fn folder_colors(&self) -> &HashMap<String, Status> {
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
                            folders.insert(parent.to_owned(), status);
                        }
                    }
                }
            }
            folders
        })
    }

    /// Returns the row color, presence of a diff, and restore availability.
    pub fn row(&self, path: &str, directory: bool) -> (Option<Status>, bool, bool) {
        if directory {
            return (self.folder_colors().get(path).copied(), false, false);
        }
        let entry = self.files.get(path);
        let status = entry.and_then(|entry| entry.latest);
        let restorable = matches!(status, Some(Status::Modified | Status::Deleted));
        (status, entry.is_some(), restorable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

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
        assert_eq!(git.row("src/a", true).0, Some(Status::Added));
        assert_eq!(git.row("src", true).0, Some(Status::Modified));
        assert_eq!(git.row("lib", true).0, Some(Status::Conflict));
        assert_eq!(git.row("", true).0, Some(Status::Conflict));
        assert_eq!(git.row("docs", true).0, None);
        assert_eq!(git.row("lib/gone.c", false).0, Some(Status::Deleted));
        assert_eq!(git.row("../outside.rs", false), (None, false, false));
        assert!(git.row("src/b.rs", false).2 && !git.row("src/a/x.py", false).2);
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
                                let strongest =
                                    expected_folders.entry(parent.to_owned()).or_insert(status);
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
                    git.row(&path, false),
                    (
                        Status::parse(&raw),
                        true,
                        matches!(raw.as_str(), "modified" | "renamed" | "deleted"),
                    ),
                    "offset {offset}, path {path}"
                );
            }
            assert_eq!(git.folder_colors(), &expected_folders, "offset {offset}");
        }
    }

    #[test]
    fn decoded_git_paths_reuse_their_allocation_without_retaining_spare_capacity() {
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
        let (owned, status) = git.files.get_key_value("folder/other.rs").unwrap();
        assert_eq!(owned.capacity(), owned.len());
        assert_eq!(status.latest, Some(Status::Deleted));
        assert_eq!(git.row("folder", true).0, Some(Status::Deleted));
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
            assert_eq!(git.row(path, false), (None, true, false));
        }
        for path in ["edir/z", "../out", ""] {
            assert_eq!(git.row(path, false), (None, false, false));
        }
        assert_eq!(
            git.row("edir/b", false),
            (Some(Status::Deleted), true, true)
        );
        assert_eq!(
            git.row("edir/d", false),
            (Some(Status::Modified), true, true)
        );
        assert_eq!(
            git.row("other/g", false),
            (Some(Status::Added), true, false)
        );
        assert_eq!(
            git.row("other/h", false),
            (Some(Status::Added), true, false)
        );
        assert_eq!(
            git.row("other/i", false),
            (Some(Status::Modified), true, true)
        );
        assert_eq!(
            git.row("other/j", false),
            (Some(Status::Conflict), true, false)
        );
        assert!(git.folders.get().is_none());
        assert_eq!(
            git.row("edir", true),
            (Some(Status::Conflict), false, false)
        );
        assert_eq!(git.row("", true), (Some(Status::Conflict), false, false));
    }
}
