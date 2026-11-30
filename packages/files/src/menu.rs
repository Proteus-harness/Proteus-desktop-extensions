// Адаптировано из Zed: crates/project_panel/src/project_panel.rs (deploy_context_menu)
//! Context menu of a project entry in Zed's order.

use proteus_extension::ui::{Node, confirm, item, prompt};
use proteus_extension::{Value, json};

use crate::paths;

/// What the menu of one row may offer.
pub struct Target<'a> {
    pub path: &'a str,
    pub directory: bool,
    /// Absolute path, or the relative one when the session folder is unknown.
    pub absolute: &'a str,
    pub repository: bool,
    /// The file has changes to show.
    pub changed: bool,
    /// Tracked edits that can be restored from HEAD.
    pub restorable: bool,
}

pub fn build(target: &Target) -> Vec<Value> {
    let path = target.path;
    let root = path.is_empty();
    let name = paths::name(path);
    let folder = if target.directory {
        path
    } else {
        paths::parent(path)
    };
    let restore = target.repository && !target.directory && target.restorable;
    let diff = target.repository && !target.directory && target.changed;
    let count = if root {
        4
    } else {
        6 + 2 * usize::from(target.repository)
            + usize::from(restore)
            + usize::from(diff)
            + 2 * usize::from(target.directory)
    };
    let mut items = Vec::with_capacity(count);
    items.extend([
        item("Новый файл", "new-file").with("value", folder).with(
            "prompt",
            ask("Новый файл", "Создать").with("placeholder", "имя или папка/имя"),
        ),
        item("Новая папка", "new-folder")
            .with("value", folder)
            .with(
                "prompt",
                ask("Новая папка", "Создать").with("placeholder", "имя или папка/имя"),
            ),
        item("Копировать путь", "copy")
            .with("value", target.absolute)
            .with("separated", true),
    ]);
    if root {
        items.push(
            item("Свернуть всё", "collapse-all")
                .with("value", path)
                .with("separated", true),
        );
        return items;
    }
    items.push(item("Копировать относительный путь", "copy").with("value", path));
    if target.repository {
        if restore {
            items.push(
                item("Discard Changes", "restore")
                    .with("value", path)
                    .with(
                        "confirm",
                        confirm(&format!("Отменить изменения в `{name}`?"))
                            .with(
                                "message",
                                "Несохранённые в git изменения файла будут потеряны.",
                            )
                            .with("ok", "Discard Changes")
                            .with("danger", true),
                    )
                    .with("separated", true),
            );
        }
        let ignore = item("Add to .gitignore", "ignore").with("value", json!([path, "gitignore"]));
        items.push(if restore {
            ignore
        } else {
            ignore.with("separated", true)
        });
        items.push(
            item("Add to .git/info/exclude", "ignore").with("value", json!([path, "exclude"])),
        );
        if diff {
            items.push(item("View Diff", "diff").with("value", path));
        }
    }
    items.extend([
        item("Переименовать", "rename")
            .with("value", path)
            .with(
                "prompt",
                ask("Переименовать", "Переименовать")
                    .with("value", name)
                    .with("stem", !target.directory),
            )
            .with("separated", true),
        item("Удалить", "delete")
            .with("value", path)
            .with("danger", true)
            .with("confirm", {
                let question = confirm(&format!("Удалить `{name}` безвозвратно?"))
                    .with("ok", "Удалить")
                    .with("danger", true);
                if target.directory {
                    question.with("message", "Папка будет удалена со всем содержимым.")
                } else {
                    question
                }
            }),
    ]);
    if target.directory {
        items.extend([
            item("Развернуть всё", "expand-all")
                .with("value", path)
                .with("separated", true),
            item("Свернуть всё", "collapse-all").with("value", path),
        ]);
    }
    items
}

fn ask(title: &str, ok: &str) -> Value {
    prompt(title).with("ok", ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::ValueExt;

    fn labels(items: &[Value]) -> Vec<String> {
        items
            .iter()
            .map(|item| {
                let mark = if item.bool("separated") { "| " } else { "" };
                format!("{mark}{}", item.str("label"))
            })
            .collect()
    }

    fn target(path: &str, directory: bool) -> Target<'_> {
        Target {
            path,
            directory,
            absolute: "/w/x",
            repository: true,
            changed: true,
            restorable: true,
        }
    }

    #[test]
    fn a_changed_file_gets_git_entries_in_zed_order() {
        let items = build(&target("src/a.rs", false));
        assert_eq!(
            labels(&items),
            [
                "Новый файл",
                "Новая папка",
                "| Копировать путь",
                "Копировать относительный путь",
                "| Discard Changes",
                "Add to .gitignore",
                "Add to .git/info/exclude",
                "View Diff",
                "| Переименовать",
                "Удалить",
            ]
        );
        assert_eq!(items[0].str("value"), "src");
        assert_eq!(items[2].str("value"), "/w/x");
        assert_eq!(items[3].str("value"), "src/a.rs");
        assert_eq!(items[5].at("value"), &json!(["src/a.rs", "gitignore"]));
        let rename = &items[8]["prompt"];
        assert_eq!((rename.str("value"), rename.bool("stem")), ("a.rs", true));
        assert_eq!(
            items[9]["confirm"].str("title"),
            "Удалить `a.rs` безвозвратно?"
        );
        assert!(items[4]["confirm"].bool("danger"));
    }

    #[test]
    fn folders_and_the_root_get_their_own_entries() {
        let mut folder = target("src", true);
        folder.repository = false;
        let items = build(&folder);
        assert_eq!(
            labels(&items),
            [
                "Новый файл",
                "Новая папка",
                "| Копировать путь",
                "Копировать относительный путь",
                "| Переименовать",
                "Удалить",
                "| Развернуть всё",
                "Свернуть всё",
            ]
        );
        assert_eq!(items[0].str("value"), "src");
        assert!(!items[4]["prompt"].bool("stem"));
        assert!(items[5]["confirm"].get("message").is_some());

        let root = build(&target("", true));
        assert_eq!(
            labels(&root),
            [
                "Новый файл",
                "Новая папка",
                "| Копировать путь",
                "| Свернуть всё"
            ]
        );
    }

    #[test]
    fn unchanged_files_offer_only_ignore_entries() {
        let mut file = target("a.rs", false);
        (file.changed, file.restorable) = (false, false);
        let items = build(&file);
        let actions: Vec<&str> = items.iter().map(|item| item.str("action")).collect();
        assert_eq!(
            actions,
            [
                "new-file",
                "new-folder",
                "copy",
                "copy",
                "ignore",
                "ignore",
                "rename",
                "delete"
            ]
        );
    }
}
