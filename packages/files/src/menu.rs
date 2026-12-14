// Адаптировано из Zed: crates/project_panel/src/project_panel.rs (deploy_context_menu)
//! Context menu of a project entry in Zed's order.

use crate::{git::RowStatus, paths, tight_text, tree::Line};
use proteus_extension::Value;

// Use the actual entry path, not the row ID of a folded ancestor.
// Collect menu fields at their final size; the panel retains the whole tree.
pub fn build(line: &Line, absolute: &str, repository: bool, status: RowStatus) -> Vec<Value> {
    let path = line.path();
    let directory = line.kind.expanded().is_some();
    let root = path.is_empty();
    let name = paths::name(path);
    let folder = if directory { path } else { paths::parent(path) };
    let restore = repository && !directory && status.restorable();
    let diff = repository && !directory && status.changed();
    let count = if root {
        4
    } else {
        6 + 2 * usize::from(repository)
            + usize::from(restore)
            + usize::from(diff)
            + 2 * usize::from(directory)
    };
    let mut items = Vec::with_capacity(count);
    let separated = || ("separated", true.into());
    let create = |title: &str, action: &str| {
        let prompt = Value::from_iter([
            ("title", title),
            ("ok", "Создать"),
            ("placeholder", "имя или папка/имя"),
        ]);
        entry(title, action, folder, [("prompt", prompt)])
    };
    items.extend([
        create("Новый файл", "new-file"),
        create("Новая папка", "new-folder"),
        entry("Копировать путь", "copy", absolute, [separated()]),
    ]);
    if root {
        items.push(entry("Свернуть всё", "collapse-all", path, [separated()]));
        return items;
    }
    items.push(entry("Копировать относительный путь", "copy", path, []));
    if repository {
        if restore {
            let confirm = Value::from_iter([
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
    let rename = Value::from_iter([
        ("title", "Переименовать".into()),
        ("ok", "Переименовать".into()),
        ("value", name.into()),
        ("stem", Value::Bool(!directory)),
    ]);
    let warning = directory.then(|| ("message", "Папка будет удалена со всем содержимым.".into()));
    let delete = Value::from_iter(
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
    if directory {
        items.extend([
            entry("Развернуть всё", "expand-all", path, [separated()]),
            entry("Свернуть всё", "collapse-all", path, []),
        ]);
    }
    items
}

fn entry(
    label: &str,
    action: &str,
    value: impl Into<Value>,
    options: impl IntoIterator<Item = (&'static str, Value)>,
) -> Value {
    Value::from_iter(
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
    use crate::tree::LineKind;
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

    const MODIFIED: RowStatus = RowStatus::Changed(Some(crate::git::Status::Modified));

    fn line(path: &str, kind: LineKind) -> Line {
        Line::labelled(path.to_owned(), "alias".into(), 0, kind)
    }

    #[test]
    fn a_changed_file_gets_git_entries_in_zed_order() {
        let items = build(&line("src/a.rs", LineKind::File), "/w/x", true, MODIFIED);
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
        let folder = line("src", LineKind::Folder(false));
        let items = build(&folder, "/w/x", false, MODIFIED);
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

        let root = build(&line("", LineKind::Folder(true)), "/w/x", true, MODIFIED);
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
        let file = line("a.rs", LineKind::File);
        let items = build(&file, "/w/x", true, RowStatus::Clean);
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
