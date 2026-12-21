// Адаптировано из Zed: crates/git_ui/src/git_panel.rs, crates/git_ui/src/git_ui.rs
//! The panel (changes and history tabs) and the branch picker popup.

use std::sync::Arc;

use proteus_extension::ui::{
    Node, bar, button, confirm, empty, fill, icon, input, item, menu, menu_header, muted, note,
    panel_editor, prompt, spacer, split_button, stats, tree,
};
use proteus_extension::{Host, Result, Value, ValueExt, json};

use crate::model::{self, CollapsedSections, Counts, FileRow, Group, Staging};
use crate::widgets::{danger, file_status, stage_action};
use crate::{Git, branch_name, history};

/// Zed's entry context menu.
fn entry_menu((path, file): (&str, &str), status: &str, staging: Staging, created: bool) -> Value {
    // Each row owns seven actions. Allocate their final field count up front
    // instead of growing them and compacting the entire nested menu afterwards.
    fn action<const FIELDS: usize>(label: &str, name: &str) -> Value {
        let mut fields = serde_json::Map::with_capacity(FIELDS);
        fields.insert("label".into(), label.into());
        fields.insert("action".into(), name.into());
        Value::Object(fields)
    }

    let (label, undo, title) = if created {
        ("Удалить файл", "trash", format!("Удалить `{file}`?"))
    } else if status == "deleted" {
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
    let ask = Value::Object(serde_json::Map::from_iter([
        ("title".into(), title.into_boxed_str().into_string().into()),
        ("message".into(), "Это нельзя отменить.".into()),
        ("ok".into(), label.into()),
        ("danger".into(), true.into()),
    ]));
    Value::Array(vec![
        stage_action(action::<4>, path, staging),
        action::<6>(label, undo)
            .with("value", json!([path]))
            .with("icon", "undo-2")
            .with("danger", true)
            .with("confirm", ask),
        action::<5>("Копировать путь", "copy_path")
            .with("value", path)
            .with("icon", "copy")
            .with("separated", true),
        action::<3>("Копировать относительный путь", "copy").with("value", path),
        action::<5>("Add to .gitignore", "ignore")
            .with("value", json!([path]))
            .with("disabled", !created)
            .with("separated", true),
        action::<4>("Add to .git/info/exclude", "exclude")
            .with("value", json!([path]))
            .with("disabled", !created),
        action::<5>("Открыть diff", "diff")
            .with("value", path)
            .with("icon", "file-diff")
            .with("separated", true),
    ])
}

/// Header and file rows of the changes tree.
pub fn change_rows<'a>(
    entries: &'a [Value],
    group: Group,
    collapsed: &CollapsedSections,
    selected: Option<&str>,
) -> (Vec<Value>, Counts<'a>) {
    fn checked(staging: Staging) -> Value {
        match staging {
            Staging::Staged => true.into(),
            Staging::Partial => "mixed".into(),
            Staging::Unstaged => false.into(),
        }
    }

    let (counts, sections) =
        model::panel_sections(entries, group, |section| !collapsed[section.index()]);
    let mut rows = Vec::new();
    for bucket in sections {
        let (key, title) = bucket.section.heading();
        rows.push(
            proteus_extension::ui::tree_header(&format!("section:{key}"), title, bucket.open)
                .with("depth", 0)
                .with("count", bucket.count)
                .with("checked", checked(bucket.checked)),
        );
        let row = FileRow::in_section(bucket.section);
        for entry in bucket.items {
            let path = entry.str("path");
            let status = entry.str("status");
            let display = file_status(status);
            let id = row.id(path);
            let staging = model::staging(entry);
            let (parent, file) = path.rsplit_once('/').unwrap_or(("", path));
            let detail = match entry.opt_str("original").filter(|o| !o.is_empty()) {
                Some(original) => format!("{parent} ← {}", model::name(original))
                    .trim()
                    .to_owned(),
                None => parent.to_owned(),
            };
            let hint = format!("{path} — {}", display.label);
            let is_selected = selected == Some(id.as_str()) || selected == Some(path);
            // Move owned projections and the menu directly into their wire slots.
            // Tighten formatted strings as the previous JSON conversion did.
            let fields = [
                ("id", id.into_boxed_str().into_string().into()),
                ("label", file.into()),
                ("detail", detail.into()),
                ("depth", 1.into()),
                ("expanded", Value::Null),
                ("icon", display.icon.into()),
                ("icon_tone", display.tone.into()),
                ("selected", is_selected.into()),
                ("checked", checked(row.staging(|| staging))),
                ("strike", display.strike.into()),
                (
                    "menu",
                    entry_menu((path, file), status, staging, model::untracked(entry)),
                ),
                ("hint", hint.into_boxed_str().into_string().into()),
            ];
            let counts =
                model::line_counts(entry).map(|(added, deleted)| ("stats", stats(added, deleted)));
            rows.push(Value::from_iter(fields.into_iter().chain(counts)));
        }
    }
    (rows, counts)
}

fn ask(title: &str, message: &str, ok: &str) -> Value {
    confirm(title)
        .with("message", message)
        .with("ok", ok)
        .with("danger", true)
}

/// Zed's panel context menu, opened by the chevron of «Добавить всё».
fn panel_menu(counts: Counts<'_>) -> Vec<Value> {
    fn discard(entry: Value, count: usize, title: &str, message: &str, ok: &str) -> Value {
        entry
            .with("danger", true)
            .with("disabled", count == 0)
            .with("confirm", ask(title, message, ok))
    }

    vec![
        item("Stage All", "stage_all")
            .with("icon", "plus")
            .with("disabled", !counts.has_unstaged),
        item("Unstage All", "unstage_all")
            .with("icon", "minus")
            .with("disabled", counts.staged == 0),
        discard(
            item("Отменить все изменения", "discard_all").with("icon", "undo-2"),
            counts.total,
            "Отменить все изменения?",
            "Изменённые файлы вернутся к HEAD, новые будут удалены. Это нельзя отменить.",
            "Discard All",
        ),
        item("Stash All", "stash")
            .with("icon", "archive")
            .with("separated", true)
            .with("disabled", counts.total == 0),
        item("Stash Staged", "stash_staged").with("disabled", counts.staged == 0),
        item("Stash Pop", "stash_pop").with("icon", "archive-restore"),
        discard(
            item("Отменить изменения отслеживаемых", "discard_tracked").with("separated", true),
            counts.tracked,
            "Отменить изменения отслеживаемых файлов?",
            "Отслеживаемые файлы вернутся к HEAD. Это нельзя отменить.",
            "Отменить",
        ),
        discard(
            item("Удалить новые файлы", "trash_untracked"),
            counts.untracked,
            "Удалить новые файлы?",
            "Неотслеживаемые файлы будут удалены. Это нельзя отменить.",
            "Удалить",
        ),
    ]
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
    let count = |key| changes.i64(key).unwrap_or(0).max(0);
    let (label, icon, action, hint) =
        match (changes.str("upstream"), count("ahead"), count("behind")) {
            ("", ..) => (
                "Publish".into(),
                "cloud-upload",
                "publish",
                "Опубликовать ветку на удалённом сервере",
            ),
            (_, 0, 0) => (
                "Fetch".into(),
                "refresh-cw",
                "fetch",
                "Получить изменения с удалённого сервера",
            ),
            (_, ahead, 0) => (
                format!("{ahead} Push"),
                "arrow-up",
                "push",
                "Отправить коммиты на удалённый сервер",
            ),
            (_, ahead, behind) => {
                let label = if ahead > 0 {
                    format!("{behind} ↑{ahead} Pull")
                } else {
                    format!("{behind} Pull")
                };
                (
                    label,
                    "arrow-down",
                    "pull",
                    "Подтянуть изменения с удалённого сервера",
                )
            }
        };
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

fn new_branch_control(menu: bool) -> Value {
    let control: fn(&str, &str) -> Value = if menu { item } else { button };
    let form = prompt("Новая ветка")
        .with("placeholder", "Имя ветки")
        .with("ok", "Создать");
    control("New Branch…", "create_branch")
        .maybe("variant", (!menu).then_some("ghost"))
        .with("icon", "git-branch-plus")
        .maybe("separated", menu.then_some(true))
        .with("prompt", form)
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
        items.push(new_branch_control(/* menu */ true));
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

    pub fn branch_picker(&mut self, host: &Host, view: &str) -> Result<Option<Value>> {
        if let Err(error) = self.branch_snapshot(host) {
            // A pending timer read has not changed the mounted root. An
            // actual failure adds an overlay that a later success must clear.
            if !error.is::<proteus_extension::HttpPending>() {
                self.shown_branches.remove(view);
            }
            return Err(error);
        }
        if self.error.is_some() {
            self.shown_branches.remove(view);
        } else if self.shown_branches.contains(view) {
            if host.is_poll_render() && host.is_shown(view) {
                return Ok(None);
            }
        } else {
            self.shown_branches.insert(view.to_owned());
        }

        let snapshot = self.branches.as_ref().expect("branch catalogue was loaded");
        let mut children = vec![note("Переключить ветку")];
        children.extend(self.error.as_ref().map(danger));
        if let Some(label) = snapshot.inventory_note("Веток нет.") {
            children.push(muted(label));
        }
        children.push(
            proteus_extension::ui::string_picker(
                "branches",
                snapshot.names.iter().map(String::as_str),
                snapshot.current.as_deref(),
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
        children.push(new_branch_control(/* menu */ false));
        Ok(Some(proteus_extension::ui::stack(children)))
    }

    pub fn panel(&mut self, host: &Host, view: &str) -> Value {
        let selection = self.panels.get(view);
        let history = selection.is_some_and(|panel| panel.history);
        let changes = Arc::clone(&self.changes);
        if !changes.bool("repository") {
            return fill(vec![empty("Нет git-репозитория")]);
        }
        let entries = changes.list("entries");
        let (rows, counts) = if history {
            // The selected native tab alone is laid out. Keep the Changes
            // count and controls, but leave its file menus for the next tab action.
            (None, Counts::scan(entries))
        } else {
            let (rows, counts) = change_rows(
                entries,
                self.group,
                &self.collapsed,
                selection.and_then(|panel| panel.row.as_deref()),
            );
            (Some(rows), counts)
        };
        let mut changes_tab = self.changes_tab(&changes, counts, rows);
        changes_tab.extend(self.error.as_ref().map(danger));
        changes_tab.push(self.footer(host, &changes));
        let head = changes.at("head");
        let short = head.opt_str("short").filter(|short| !short.is_empty());
        changes_tab.push(self.commit_editor(short.is_some(), counts));
        // If History is selected, its first page can also answer whether HEAD
        // has a parent. The hidden tab stays lazy and keeps the one-row lookup.
        let history_tab = if history {
            self.history_tab(host, &changes)
        } else {
            vec![proteus_extension::ui::loading("Загрузка истории…")]
        };
        if let Some(short) = short {
            changes_tab.push(self.last_commit(host, short, head.str("summary")));
        }
        panel_tabs(counts.total, changes_tab, history_tab)
    }

    fn changes_tab(
        &self,
        changes: &Value,
        counts: Counts<'_>,
        rows: Option<Vec<Value>>,
    ) -> Vec<Value> {
        let clean = counts.total == 0;
        let stages = clean || counts.has_unstaged;
        let (label, action) = if stages {
            ("Stage All", "stage_all")
        } else {
            ("Убрать всё", "unstage_all")
        };
        let [added, deleted] = model::worktree_line_counts(changes);
        // Leave enough room for the split button even in a narrow sidebar.
        // Exact counts remain available on hover and in the full document.
        let show_stats = added > 0 || deleted > 0;
        let hint = if show_stats {
            format!("Все изменения · +{added} −{deleted}")
        } else {
            "Все изменения".to_owned()
        };
        let mut header = vec![
            crate::widgets::icon_button("file-diff", "diff_all", Value::Null, &hint)
                .with("disabled", clean),
        ];
        if show_stats {
            let compact = |n: i64| proteus_extension::tokens(Some(n as f64));
            header.push(
                note(format!("+{} −{}", compact(added), compact(deleted)))
                    .with("single_line", true),
            );
        }
        header.extend([
            spacer(),
            view_options(self.group),
            split_button(label, action, panel_menu(counts)).with("disabled", clean),
        ]);
        let mut children = vec![bar(header).with("border", false)];
        if clean {
            children.push(empty("Нет изменений для коммита"));
            return children;
        }
        if changes.bool("truncated") {
            children.push(note("Список изменений обрезан"));
        }
        children.push(match rows {
            Some(rows) => tree("changes", rows, "tree")
                .with("chevrons", false)
                .with("indent", 16),
            None => proteus_extension::ui::loading("Загрузка изменений…"),
        });
        children
    }

    /// Zed's history tab: placeholders while there is nothing to list.
    fn history_tab(&mut self, host: &Host, changes: &Value) -> Vec<Value> {
        if self.log.loaded.is_none() {
            self.branch_page_error = None;
        }
        // The visible History readers own admission and the wake. A badge,
        // Changes tab or another document cannot consume a pending branch page.
        if self.log.pending {
            self.log.request(host, &mut self.branch_page_error);
        }
        let log = match self.log.load(host) {
            Ok(log) => log,
            Err(error) if error.is::<proteus_extension::HttpPending>() => {
                return vec![proteus_extension::ui::loading("Загрузка истории…")];
            }
            Err(_) => return vec![empty("Не удалось загрузить историю коммитов")],
        };
        if log.entries.is_empty() {
            return vec![empty("Коммитов пока нет")];
        }
        let mut children = history::panel_contents(&log.entries, changes, history::now());
        children.extend(self.branch_page_error.as_ref().map(danger));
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
    fn footer(&mut self, host: &Host, changes: &Value) -> Value {
        // Only checkout choices need the branch catalogue. Leave the rest of
        // the panel live, without presenting stale or guessed branch actions.
        let branches = match self.branch_menu(host, changes) {
            Ok(menu) => menu,
            Err(error) if error.is::<proteus_extension::HttpPending>() => {
                proteus_extension::ui::loading("Загрузка веток…")
            }
            Err(error) => proteus_extension::ui::row(vec![
                danger(error),
                button("Повторить", "refresh").with("icon", "refresh-cw"),
            ]),
        };
        bar(vec![
            icon("git-branch"),
            branches,
            spacer(),
            remote_button(changes),
        ])
        .with("border", false)
    }

    /// Zed's commit editor and the commit footer under it.
    fn commit_editor(&self, has_head: bool, counts: Counts<'_>) -> Value {
        let suggestion = counts.suggestion();
        let message = model::commit_request(
            || counts,
            self.draft,
            &self.message,
            |_| suggestion.as_deref().map(std::borrow::Cow::Borrowed),
        );
        let label = model::commit_label(counts, self.amend());
        let placeholder = self
            .draft
            .wait()
            .or(suggestion.as_deref())
            .unwrap_or("Введите сообщение коммита");
        let mut options = Vec::new();
        if has_head {
            options.push(item("Amend Commit", "amend").with("checked", self.amend()));
        }
        options.extend([
            item("Подпись (signoff)", "signoff").with("checked", self.signoff),
            item("Skip Hooks", "no_verify").with("checked", self.no_verify),
        ]);
        let flags: String = [
            (self.amend(), " --amend"),
            (self.signoff, " --signoff"),
            (self.no_verify, " --no-verify"),
        ]
        .into_iter()
        .filter_map(|(on, flag)| on.then_some(flag))
        .collect();
        let hint = match message {
            Err(reason) => reason.to_owned(),
            Ok(_) => format!("{label} · git commit{flags}"),
        };
        let commit = split_button(label, "commit", options)
            .with("variant", "default")
            .with("disabled", message.is_err())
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
                input("message", &self.message, placeholder, "message")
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
    fn last_commit(&mut self, host: &Host, short: &str, summary: &str) -> Value {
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
        bar(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_button_follows_the_upstream() {
        for (upstream, ahead, behind, label, action) in [
            (None, 3, 0, "Publish", "publish"),
            (Some(""), 2, 1, "Publish", "publish"),
            (Some("origin/main"), 0, 0, "Fetch", "fetch"),
            (Some("origin/main"), 2, 0, "2 Push", "push"),
            (Some("origin/main"), -1, 2, "2 Pull", "pull"),
            (Some("origin/main"), 1, 4, "4 ↑1 Pull", "pull"),
        ] {
            let button = remote_button(&json!({
                "upstream": upstream, "ahead": ahead, "behind": behind
            }));
            assert_eq!((button.str("label"), button.str("action")), (label, action));
        }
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
