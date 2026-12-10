// Адаптировано из Zed: crates/git_ui/src/git_panel.rs, crates/git_ui/src/git_ui.rs
//! The panel (changes and history tabs) and the branch picker popup.

use std::rc::Rc;

use proteus_extension::ui::{
    Node, bar, button, compact_menu, confirm, empty, fill, icon, input, item, menu, menu_header,
    muted, note, panel_editor, prompt, spacer, split_button, stats, text, tree,
};
use proteus_extension::{Host, Result, Value, ValueExt, json};

use crate::model::{self, Counts, Group, Remote, Section, Staging};
use crate::{Git, branch_name, history};

pub fn danger(value: impl ToString) -> Value {
    text(value).with("tone", "danger")
}

pub fn status_label(status: &str) -> &str {
    match status {
        "conflict" => "конфликт",
        "deleted" => "удалён",
        "untracked" => "новый",
        "added" => "добавлен",
        "renamed" => "переименован",
        "modified" => "изменён",
        other => other,
    }
}

/// Zed's `GitStatusIcon`: icon and colour of a file status.
pub fn status_icon(status: &str) -> (&'static str, &'static str) {
    match status {
        "conflict" => ("triangle-alert", "warning"),
        "deleted" => ("square-minus", "danger"),
        "added" | "untracked" => ("square-plus", "success"),
        _ => ("square-dot", "warning"),
    }
}

/// Path of a file row; rows of the staging sections are prefixed by section
/// because a partially staged file is listed twice.
pub fn row_path(identity: &str) -> &str {
    match identity.split_once(':') {
        Some(("staged" | "unstaged" | "file", path)) => path,
        _ => identity,
    }
}

fn row_id(section: Section, path: &str) -> String {
    match section {
        Section::Staged | Section::Unstaged => format!("{}:{path}", section.key()),
        _ => format!("file:{path}"),
    }
}

/// Zed's entry context menu.
fn entry_menu(entry: &Value) -> Vec<Value> {
    let path = entry.str("path");
    let file = model::name(path);
    let created = model::untracked(entry);
    let stage_item = match model::staging(entry) {
        Staging::Staged => item("Unstage", "unstage")
            .with("value", json!([path]))
            .with("icon", "minus"),
        _ => item("Stage", "stage")
            .with("value", json!([path]))
            .with("icon", "plus"),
    };
    let (label, action, title) = if created {
        ("Удалить файл", "trash", format!("Удалить `{file}`?"))
    } else if entry.str("status") == "deleted" {
        (
            "Восстановить файл",
            "discard",
            format!("Восстановить `{file}`?"),
        )
    } else {
        (
            "Discard Changes",
            "discard",
            format!("Отменить изменения в `{file}`?"),
        )
    };
    let ask = confirm(&title)
        .with("message", "Это нельзя отменить.")
        .with("ok", label)
        .with("danger", true);
    vec![
        stage_item,
        item(label, action)
            .with("value", json!([path]))
            .with("icon", "undo-2")
            .with("danger", true)
            .with("confirm", ask),
        item("Копировать путь", "copy_path")
            .with("value", path)
            .with("icon", "copy")
            .with("separated", true),
        item("Копировать относительный путь", "copy").with("value", path),
        item("Add to .gitignore", "ignore")
            .with("value", json!([path]))
            .with("disabled", !created)
            .with("separated", true),
        item("Add to .git/info/exclude", "exclude")
            .with("value", json!([path]))
            .with("disabled", !created),
        item("Открыть diff", "diff")
            .with("value", path)
            .with("icon", "file-diff")
            .with("separated", true),
    ]
}

/// Header and file rows of the changes tree.
pub fn change_rows<'a>(
    entries: &'a [Value],
    group: Group,
    collapsed: &std::collections::HashSet<&'static str>,
    selected: Option<&str>,
) -> (Vec<Value>, Counts, Option<&'a Value>) {
    let (counts, candidate, sections) =
        model::panel_sections(entries, group, |section| !collapsed.contains(section.key()));
    let mut rows = Vec::new();
    for bucket in sections {
        let section = bucket.section;
        let checked = match bucket.checked {
            Staging::Staged => json!(true),
            Staging::Partial => json!("mixed"),
            Staging::Unstaged => json!(false),
        };
        rows.push(
            proteus_extension::ui::tree_header(
                &format!("section:{}", section.key()),
                section.title(),
                bucket.open,
            )
            .with("depth", 0)
            .with("count", bucket.count)
            .with("checked", checked),
        );
        for entry in bucket.items {
            let path = entry.str("path");
            let status = entry.str("status");
            let (icon, tone) = status_icon(status);
            let id = row_id(section, path);
            let checked = match section {
                Section::Staged => true.into(),
                Section::Unstaged => false.into(),
                _ => match model::staging(entry) {
                    Staging::Staged => true.into(),
                    Staging::Partial => "mixed".into(),
                    Staging::Unstaged => false.into(),
                },
            };
            let parent = model::parent(path);
            let detail = match entry.opt_str("original").filter(|o| !o.is_empty()) {
                Some(original) => format!("{parent} ← {}", model::name(original))
                    .trim()
                    .to_owned(),
                None => parent.to_owned(),
            };
            let hint = format!("{path} — {}", status_label(status));
            let is_selected = selected == Some(id.as_str()) || selected == Some(path);
            // Move owned projections and the menu directly into their wire slots.
            // Tighten formatted strings as the previous JSON conversion did.
            let fields = [
                ("id", id.into_boxed_str().into_string().into()),
                ("label", model::name(path).into()),
                ("detail", detail.into()),
                ("depth", 1.into()),
                ("expanded", Value::Null),
                ("icon", icon.into()),
                ("icon_tone", tone.into()),
                ("selected", is_selected.into()),
                ("checked", checked),
                ("strike", (status == "deleted").into()),
                ("menu", compact_menu(entry_menu(entry))),
                ("hint", hint.into_boxed_str().into_string().into()),
            ];
            let counts = entry
                .at("added")
                .as_u64()
                .zip(entry.at("deleted").as_u64())
                .map(|(added, deleted)| ("stats", stats(added, deleted)));
            rows.push(Value::Object(
                fields
                    .into_iter()
                    .chain(counts)
                    .map(|(key, value)| (key.into(), value))
                    .collect(),
            ));
        }
    }
    (rows, counts, candidate)
}

fn ask(title: &str, message: &str, ok: &str) -> Value {
    confirm(title)
        .with("message", message)
        .with("ok", ok)
        .with("danger", true)
}

/// Zed's panel context menu, opened by the chevron of «Добавить всё».
fn panel_menu(counts: Counts) -> Vec<Value> {
    let mut items = vec![
        item("Stage All", "stage_all")
            .with("icon", "plus")
            .with("disabled", counts.unstaged == 0),
        item("Unstage All", "unstage_all")
            .with("icon", "minus")
            .with("disabled", counts.staged == 0),
        item("Отменить все изменения", "discard_all")
            .with("icon", "undo-2")
            .with("danger", true)
            .with("disabled", counts.total == 0)
            .with(
                "confirm",
                ask(
                    "Отменить все изменения?",
                    "Изменённые файлы вернутся к HEAD, новые будут удалены. Это нельзя отменить.",
                    "Discard All",
                ),
            ),
        item("Stash All", "stash")
            .with("icon", "archive")
            .with("separated", true)
            .with("disabled", counts.total == 0),
    ];
    items.extend([
        item("Stash Staged", "stash_staged").with("disabled", counts.staged == 0),
        item("Stash Pop", "stash_pop").with("icon", "archive-restore"),
        item("Отменить изменения отслеживаемых", "discard_tracked")
            .with("separated", true)
            .with("danger", true)
            .with("disabled", counts.tracked == 0)
            .with(
                "confirm",
                ask(
                    "Отменить изменения отслеживаемых файлов?",
                    "Отслеживаемые файлы вернутся к HEAD. Это нельзя отменить.",
                    "Отменить",
                ),
            ),
        item("Удалить новые файлы", "trash_untracked")
            .with("danger", true)
            .with("disabled", counts.untracked == 0)
            .with(
                "confirm",
                ask(
                    "Удалить новые файлы?",
                    "Неотслеживаемые файлы будут удалены. Это нельзя отменить.",
                    "Удалить",
                ),
            ),
    ]);
    items
}

fn view_options(group: Group) -> Value {
    menu(vec![
        menu_header("Группировать"),
        item("По статусу", "group")
            .with("value", "status")
            .with("selected", group == Group::Status),
        item("Staged / Unstaged", "group")
            .with("value", "staging")
            .with("selected", group == Group::Staging),
    ])
    .with("icon", "list-filter")
    .with("hint", "Вид")
}

fn remote_button(changes: &Value) -> Value {
    let (label, icon, action, hint) = Remote::of(changes).button();
    let force = ask(
        "Force Push?",
        "Коммиты на удалённом сервере, которых нет локально, будут потеряны.",
        "Push",
    );
    split_button(
        &label,
        action,
        vec![
            item("Fetch", "fetch").with("icon", "refresh-cw"),
            item("Pull", "pull").with("icon", "arrow-down"),
            item("Pull (Rebase)", "pull_rebase"),
            item("Push", "push")
                .with("icon", "arrow-up")
                .with("separated", true),
            item("Force Push", "force_push")
                .with("danger", true)
                .with("confirm", force),
        ],
    )
    .with("icon", icon)
    .with("variant", "default")
    .with("hint", hint)
}

/// The two tabs already contain widget trees; move them into the native layout.
fn panel_tabs(change_count: usize, changes: Vec<Value>, history: Vec<Value>) -> Value {
    let changes =
        json!({"label": "Changes", "count": change_count}).with("children", Value::Array(changes));
    let history = json!({"label": "History"}).with("children", Value::Array(history));
    let tabs =
        json!({"type": "tabs", "action": "tab"}).with("tabs", Value::Array(vec![changes, history]));
    fill(vec![tabs])
}

impl Git {
    pub(super) fn branch_menu(&mut self, host: &Host, changes: &Value) -> Result<Value> {
        let mut items = vec![menu_header("Branches")];
        let snapshot = self.branch_snapshot(host)?;
        let current = snapshot.current.as_deref();
        let branches = &snapshot.names;
        if let Some(label) = snapshot.inventory_note("Веток нет") {
            items.push(item(label, "noop").with("disabled", true));
        }
        for name in branches.iter().take(60).map(String::as_str) {
            items.push(
                item(name, "checkout")
                    .with("value", name)
                    .with("selected", Some(name) == current),
            );
        }
        let ask = prompt("Новая ветка")
            .with("placeholder", "Имя ветки")
            .with("ok", "Создать");
        items.push(
            item("New Branch…", "create_branch")
                .with("icon", "git-branch-plus")
                .with("separated", true)
                .with("prompt", ask),
        );
        // A detached checkout is not the previous symbolic branch. Display
        // its known short hash only when the detailed data is detached too.
        let label = current.unwrap_or_else(|| {
            if changes.str("branch").is_empty() {
                branch_name(changes)
            } else {
                "—"
            }
        });
        Ok(menu(items)
            .with("label", label)
            .with("hint", "Переключить ветку"))
    }

    pub fn branch_picker(&mut self, host: &Host) -> Result<Value> {
        let mut children = vec![note("Переключить ветку")];
        children.extend(self.error.as_ref().map(danger));
        let snapshot = self.branch_snapshot(host)?;
        if let Some(label) = snapshot.inventory_note("Веток нет.") {
            children.push(muted(label));
        }
        let choices: Vec<_> = snapshot
            .names
            .iter()
            .map(|name| (json!(name), name.clone()))
            .collect();
        children.push(
            proteus_extension::ui::picker(
                "branches",
                &choices,
                &json!(snapshot.current),
                "checkout",
            )
            .with("placeholder", "Поиск Branch")
            .with(
                "empty",
                if snapshot.truncated {
                    "Нет совпадений в загруженной части"
                } else {
                    "Подходящих Branch нет"
                },
            ),
        );
        let ask = prompt("Новая ветка")
            .with("placeholder", "Имя ветки")
            .with("ok", "Создать");
        children.push(
            button("New Branch…", "create_branch")
                .with("variant", "ghost")
                .with("icon", "git-branch-plus")
                .with("prompt", ask),
        );
        Ok(proteus_extension::ui::stack(children))
    }

    pub fn panel(&mut self, host: &Host, view: &str) -> Result<Value> {
        let changes = Rc::clone(&self.changes);
        if !changes.bool("repository") {
            return Ok(fill(vec![empty("Нет git-репозитория")]));
        }
        let entries = changes.list("entries");
        let (rows, counts, candidate) = change_rows(
            entries,
            self.group,
            &self.collapsed,
            self.selected.as_deref(),
        );
        let mut changes_tab = self.changes_tab(&changes, entries.is_empty(), counts, rows);
        changes_tab.extend(self.error.as_ref().map(danger));
        changes_tab.push(self.footer(host, &changes)?);
        changes_tab.push(self.commit_editor(&changes, counts, model::suggestion(candidate)));
        // If History is selected, its first page can also answer whether HEAD
        // has a parent. The hidden tab stays lazy and keeps the one-row lookup.
        let history_tab = self.history_tab(host, view, &changes);
        changes_tab.extend(self.last_commit(host, &changes));
        Ok(panel_tabs(entries.len(), changes_tab, history_tab))
    }

    fn changes_tab(
        &self,
        changes: &Value,
        empty_entries: bool,
        counts: Counts,
        rows: Vec<Value>,
    ) -> Vec<Value> {
        let stages = counts.total == 0 || counts.unstaged > 0;
        let (label, action) = if stages {
            ("Stage All", "stage_all")
        } else {
            ("Убрать всё", "unstage_all")
        };
        let mut header = vec![
            button("Diff", "diff_all")
                .with("variant", "ghost")
                .with("icon", "file-diff")
                .with("hint", "Показать diff")
                .with("disabled", counts.total == 0),
        ];
        let (added, deleted) = (
            changes.i64("added").unwrap_or(0),
            changes.i64("deleted").unwrap_or(0),
        );
        if added + deleted > 0 {
            header.push(note(format!("+{added} −{deleted}")).with("single_line", true));
        }
        header.extend([
            spacer(),
            view_options(self.group),
            split_button(label, action, panel_menu(counts)).with("disabled", counts.total == 0),
        ]);
        let mut children = vec![bar(header).with("border", false)];
        if empty_entries {
            children.push(empty("Нет изменений для коммита"));
            return children;
        }
        if changes.bool("truncated") {
            children.push(note("Список изменений обрезан"));
        }
        children.push(
            tree("changes", rows, "tree")
                .with("chevrons", false)
                .with("indent", 16),
        );
        children
    }

    /// Zed's history tab: placeholders while there is nothing to list.
    fn history_tab(&mut self, host: &Host, view: &str, changes: &Value) -> Vec<Value> {
        if self.tabs.get(view).copied().unwrap_or(0) != 1 {
            return vec![proteus_extension::ui::loading("Загрузка истории…")];
        }
        if let Err(error) = self.ensure_history(host, false) {
            if error.is::<proteus_extension::HttpPending>() {
                return vec![proteus_extension::ui::loading("Загрузка истории…")];
            }
            return vec![empty("Не удалось загрузить историю коммитов")];
        }
        let log = self.log.as_ref().expect("branch history was loaded");
        if log.entries.is_empty() {
            return vec![empty("Коммитов пока нет")];
        }
        let mut children = history::panel_contents(&log.entries, changes, history::now());
        if log.can_page_branch() {
            children.push(bar(vec![
                button("Загрузить ещё", "more").with("variant", "ghost"),
            ]));
        } else if log.more {
            children.push(note(
                "Показаны только загруженные коммиты: продолжение не подтверждено.",
            ));
        }
        children
    }

    /// Zed's `PanelRepoFooter`: the branch picker and the remote button.
    fn footer(&mut self, host: &Host, changes: &Value) -> Result<Value> {
        let branches = self.branch_menu(host, changes)?;
        Ok(bar(vec![
            icon("git-branch"),
            branches,
            spacer(),
            remote_button(changes),
        ])
        .with("border", false))
    }

    /// Zed's commit editor and the commit footer under it.
    fn commit_editor(&self, changes: &Value, counts: Counts, suggestion: Option<String>) -> Value {
        let message = model::message(&self.message, suggestion.as_deref());
        let state = model::commit_button(counts, self.amend, message.is_some());
        let placeholder = suggestion.unwrap_or_else(|| "Введите сообщение коммита".to_owned());
        let mut options = Vec::new();
        if changes
            .at("head")
            .opt_str("short")
            .is_some_and(|short| !short.is_empty())
        {
            options.push(item("Amend Commit", "amend").with("checked", self.amend));
        }
        options.extend([
            item("Подпись (signoff)", "signoff").with("checked", self.signoff),
            item("Skip Hooks", "no_verify").with("checked", self.no_verify),
        ]);
        let flags: String = [
            (self.amend, " --amend"),
            (self.signoff, " --signoff"),
            (self.no_verify, " --no-verify"),
        ]
        .into_iter()
        .filter_map(|(on, flag)| on.then_some(flag))
        .collect();
        let hint = match state.blocked {
            Some(reason) => reason.to_owned(),
            None => format!("{} · git commit{flags}", state.label),
        };
        let commit = split_button(state.label, "commit", options)
            .with("variant", "default")
            .with("disabled", state.blocked.is_some())
            .with("hint", hint);
        let (toggle, label) = if self.editor_collapsed {
            ("chevron-up", "Показать редактор коммита")
        } else {
            ("chevron-down", "Скрыть редактор коммита")
        };
        let toggle = button("", "toggle_editor")
            .with("variant", "ghost")
            .with("icon", toggle)
            .with("hint", label);
        let mut children = Vec::new();
        if !self.editor_collapsed {
            children.push(
                input("message", &self.message, &placeholder, "message")
                    .with("lines", model::EDITOR_LINES)
                    .with("submit", "commit")
                    .with("flush", true)
                    .with("mono", true),
            );
        }
        children.push(bar(vec![toggle, spacer(), commit]));
        panel_editor(children)
    }

    /// Zed's `render_previous_commit`.
    fn last_commit(&mut self, host: &Host, changes: &Value) -> Option<Value> {
        let head = changes.at("head");
        let short = head.opt_str("short").filter(|short| !short.is_empty())?;
        let summary = head.str("summary");
        let mut items = vec![
            button(
                if summary.is_empty() { short } else { summary },
                "open_commit",
            )
            .with("value", short)
            .with("variant", "ghost")
            .with("hint", format!("Открыть коммит {short}")),
            spacer(),
        ];
        if self.head_has_parent(host, short) {
            items.push(
                button("", "uncommit")
                    .with("variant", "ghost")
                    .with("icon", "undo-2")
                    .with("hint", "Undo Commit"),
            );
        }
        items.push(
            button("", "graph")
                .with("variant", "ghost")
                .with("icon", "git-graph")
                .with("hint", "Открыть граф коммитов"),
        );
        Some(bar(items))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn danger_preserves_exact_wire_shape() {
        assert_eq!(
            danger("Ошибка").to_string(),
            r#"{"type":"text","text":"Ошибка","tone":"danger"}"#,
        );
    }

    #[test]
    fn panel_tabs_moves_both_prebuilt_trees_in_exact_wire_order() {
        let changes = vec![json!({"type":"tree", "rows":[{"z":"Пример", "a":false}]})];
        let history = vec![json!({"type":"list", "rows":[]})];
        let pointers = [changes.as_ptr(), history.as_ptr()];
        let expected = fill(vec![json!({"type": "tabs", "action": "tab", "tabs": [
            {"label": "Changes", "count": 3, "children": changes},
            {"label": "History", "children": history},
        ]})]);
        let panel = panel_tabs(3, changes, history);
        assert_eq!(panel.to_string(), expected.to_string());
        let tabs = panel["children"][0]["tabs"].as_array().unwrap();
        for (tab, ptr) in tabs.iter().zip(pointers) {
            assert_eq!(tab["children"].as_array().unwrap().as_ptr(), ptr);
        }

        let empty = panel_tabs(0, Vec::new(), Vec::new());
        assert_eq!(
            empty.to_string(),
            r#"{"type":"fill","children":[{"type":"tabs","action":"tab","tabs":[{"label":"Changes","count":0,"children":[]},{"label":"History","children":[]}]}]}"#
        );
    }
}
