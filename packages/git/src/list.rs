//! Clicks and checkboxes of the changes tree.

use proteus_extension::{Host, Surface, Value, ValueExt, json};

use crate::Git;
use crate::model::{self, Document, FileRow, Section, Staging};

impl Git {
    pub(super) fn select_row(&mut self, host: &Host, view: &str, row: &str) {
        if host.surface(view) == Some(Surface::Panel) {
            if let Some(previous) = self.selected_rows.get_mut(view) {
                row.clone_into(previous);
            } else {
                self.selected_rows.insert(view.to_owned(), row.to_owned());
            }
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
                "check" => return self.check_section(host, section, entries),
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
            "check" => {
                let path_name = if row.staging(|| model::staging(entry)) == Staging::Staged {
                    "unstage"
                } else {
                    "stage"
                };
                self.write(
                    host,
                    &format!("/workspace/{path_name}"),
                    json!({"paths": [path]}),
                );
            }
            "select" | "preview" | "open" => {
                let argument = Document::Diff(path).argument();
                host.browse_document(&argument, event);
            }
            _ => {}
        }
    }

    fn check_section(&mut self, host: &Host, section: Section, entries: &[Value]) {
        let (unstage, paths) = model::section_paths(entries, self.group, section);
        if !paths.is_empty() {
            let path = if unstage { "unstage" } else { "stage" };
            self.write(host, &format!("/workspace/{path}"), json!({"paths": paths}));
        }
    }
}
