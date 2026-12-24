//! Clicks and checkboxes of the changes tree.

use proteus_extension::{Host, Surface, Value, ValueExt};

use crate::Git;
use crate::model::{self, Document, FileRow, Section, Staging};

impl Git {
    pub(super) fn select_row(&mut self, host: &Host, view: &str, row: &str) {
        if host.surface(view) == Some(Surface::Panel) {
            self.edit_panel(view, |panel| {
                row.clone_into(panel.row.get_or_insert_default())
            });
        }
    }

    pub fn tree(
        &mut self,
        host: &Host,
        view: &str,
        identity: &str,
        event: &str,
        entries: &[Value],
    ) {
        if let Some(section) = identity.strip_prefix("section:").and_then(Section::parse) {
            let collapsed = &mut self.collapsed[section.index()];
            *collapsed = match event {
                "check" => {
                    let (unstage, paths) = model::section_paths(entries, self.group, section);
                    return self.change_staging(host, unstage, &paths);
                }
                "expand" => false,
                "collapse" => true,
                "select" | "open" => !*collapsed,
                _ => return,
            };
            return;
        }
        let (row, path) = FileRow::parse(identity);
        let Some(entry) = entries.iter().find(|entry| entry.str("path") == path) else {
            return;
        };
        // A status refresh can remove a split row before a queued event
        // reaches us. Don't select, open, or mutate the vanished half.
        // Conflicts are rendered separately, never in either split half.
        if match row {
            FileRow::Staged => model::conflict(entry) || !entry.at("staged").truthy(),
            FileRow::Unstaged => model::conflict(entry) || !entry.at("unstaged").truthy(),
            FileRow::File => false,
        } {
            return;
        }
        self.select_row(host, view, identity);
        match event {
            "check" => self.change_staging(
                host,
                row.staging(|| model::staging(entry)) == Staging::Staged,
                &[path],
            ),
            "select" | "preview" | "open" => {
                let argument = Document::diff_argument(path);
                host.browse_document(&argument, event);
            }
            _ => {}
        }
    }

    fn change_staging(&mut self, host: &Host, unstage: bool, paths: &[&str]) {
        let action = if unstage { "unstage" } else { "stage" };
        self.write_paths(host, action, paths);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn queued_split_check_does_not_submit_after_its_row_disappears() {
        let host = Host::default();
        for (id, entry) in [
            (
                "staged:a.rs",
                json!({"path":"a.rs","status":"modified","staged":false,"unstaged":true}),
            ),
            (
                "unstaged:a.rs",
                json!({"path":"a.rs","status":"modified","staged":true,"unstaged":false}),
            ),
            (
                "unstaged:a.rs",
                json!({"path":"a.rs","status":"conflict","staged":false,"unstaged":true}),
            ),
        ] {
            let mut git = Git::default();
            git.tree(&host, "panel", id, "check", &[entry]);
            assert!(
                git.error.is_none() && git.mutation.is_none(),
                "a retired split row still tried a Git mutation: {id}",
            );
        }

        let mut git = Git::default();
        git.tree(
            &host,
            "panel",
            "unstaged:a.rs",
            "check",
            &[json!({"path":"a.rs","status":"modified","staged":true,"unstaged":true})],
        );
        assert!(
            git.error.is_some(),
            "a visible partial row must still reach the missing-host error"
        );
    }
}
