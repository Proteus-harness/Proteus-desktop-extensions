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
            let key = section.key();
            let open = match event {
                "check" => {
                    let (unstage, paths) = model::section_paths(entries, self.group, section);
                    return self.change_staging(host, unstage, &paths);
                }
                "expand" => true,
                "collapse" => false,
                "select" | "open" => self.collapsed.contains(key),
                _ => return,
            };
            if open {
                self.collapsed.remove(key);
            } else {
                self.collapsed.insert(key);
            }
            return;
        }
        let (row, path) = FileRow::parse(identity);
        let Some(entry) = entries.iter().find(|entry| entry.str("path") == path) else {
            return;
        };
        self.select_row(host, view, identity);
        match event {
            "check" => self.change_staging(
                host,
                row.staging(|| model::staging(entry)) == Staging::Staged,
                &[path],
            ),
            "select" | "preview" | "open" => {
                let argument = Document::Diff(path).argument();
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
