// Адаптировано из Zed: crates/project_panel/src/project_panel.rs (deploy_context_menu)
//! Context menu of a project entry in Zed's order.

use crate::{git::RowStatus, paths, tight_text};
use proteus_extension::Value;

/// What the menu of one row may offer.
pub struct Target<'a> {
    pub path: &'a str,
    pub directory: bool,
    /// Absolute path, or the relative one when the session folder is unknown.
    pub absolute: &'a str,
    pub repository: bool,
    pub status: RowStatus,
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
    let restore = target.repository && !target.directory && target.status.restorable();
    let diff = target.repository && !target.directory && target.status.changed();
    let count = if root {
        4
    } else {
        6 + 2 * usize::from(target.repository)
            + usize::from(restore)
            + usize::from(diff)
            + 2 * usize::from(target.directory)
    };
    let mut items = Vec::with_capacity(count);
    let separated = || ("separated", true.into());
    let create = |title: &str, action: &str| {
        let prompt = object([
            ("title", title.into()),
            ("ok", "Создать".into()),
            ("placeholder", "имя или папка/имя".into()),
        ]);
        entry(title, action, folder, [("prompt", prompt)])
    };
    items.extend([
        create("Новый файл", "new-file"),
        create("Новая папка", "new-folder"),
        entry("Копировать путь", "copy", target.absolute, [separated()]),
    ]);
    if root {
        items.push(entry("Свернуть всё", "collapse-all", path, [separated()]));
        return items;
    }
    items.push(entry("Копировать относительный путь", "copy", path, []));
    if target.repository {
        if restore {
            let confirm = object([
                (
                    "title",
                    tight_text(format!("Отменить изменения в `{name}`?")),
                ),
                (
                    "message",
                    "Несохранённые в git изменения файла будут потеряны.".into(),
                ),
                ("ok", "Discard Changes".into()),
                ("danger", true.into()),
            ]);
            items.push(entry(
                "Discard Changes",
                "restore",
                path,
                [("confirm", confirm), separated()],
            ));
        }
        let ignore = |file: &str| Value::Array(vec![path.into(), file.into()]);
        items.push(entry(
            "Add to .gitignore",
            "ignore",
            ignore("gitignore"),
            (!restore).then(separated),
        ));
        items.push(entry(
            "Add to .git/info/exclude",
            "ignore",
            ignore("exclude"),
            [],
        ));
        if diff {
            items.push(entry("View Diff", "diff", path, []));
        }
    }
    let rename = object([
        ("title", "Переименовать".into()),
        ("ok", "Переименовать".into()),
        ("value", name.into()),
        ("stem", (!target.directory).into()),
    ]);
    let warning = target
        .directory
        .then(|| ("message", "Папка будет удалена со всем содержимым.".into()));
    let delete = object(
        [
            (
                "title",
                tight_text(format!("Удалить `{name}` безвозвратно?")),
            ),
            ("ok", "Удалить".into()),
            ("danger", true.into()),
        ]
        .into_iter()
        .chain(warning),
    );
    items.extend([
        entry(
            "Переименовать",
            "rename",
            path,
            [("prompt", rename), separated()],
        ),
        entry(
            "Удалить",
            "delete",
            path,
            [("danger", true.into()), ("confirm", delete)],
        ),
    ]);
    if target.directory {
        items.extend([
            entry("Развернуть всё", "expand-all", path, [separated()]),
            entry("Свернуть всё", "collapse-all", path, []),
        ]);
    }
    items
}

// Each menu stays in the shared panel tree. Collect its fields at their
// final size so retaining the row needs no second walk of nested actions.
fn object(fields: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn entry(
    label: &str,
    action: &str,
    value: impl Into<Value>,
    options: impl IntoIterator<Item = (&'static str, Value)>,
) -> Value {
    object(
        [
            ("label", label.into()),
            ("action", action.into()),
            ("value", value.into()),
        ]
        .into_iter()
        .chain(options),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::{ValueExt, json};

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
            status: RowStatus::Changed(Some(crate::git::Status::Modified)),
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
        file.status = RowStatus::Clean;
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
