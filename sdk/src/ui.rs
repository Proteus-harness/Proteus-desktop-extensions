//! Builders of declarative widgets (PROTOCOL.md, `src/declarative/widget.rs`
//! in the client). Optional fields go through [`Node::with`]:
//! `button("Обновить", "refresh").with("icon", "refresh-cw")`.

use crate::value::{compact, tight_string};
use crate::widget_primitives::text_node;
use serde_json::{Map, Value, json};

pub mod metric_badge;

pub use crate::widget_primitives::{Node, SharedColumn, button, row, text};

// Serde's value serializer copies owned strings. Preserve wire order and keep
// only a tight string in the retained widget, as the copied value used to do.

/// Native selectable rich text. HTML is interpreted by the native text widget,
/// without a browser; Markdown conversion belongs to the extension.
pub fn rich_text(id: &str, html: impl Into<String>) -> Value {
    json!({"type":"rich_text", "id":id}).with("html", tight_string(html.into()))
}

/// Retained child surface routed through enabled content language registrations.
pub fn content(id: &str, language: &str, source: impl Into<String>) -> Value {
    json!({"type":"content", "id":id, "language":language})
        .with("source", tight_string(source.into()))
}

pub fn muted(value: impl ToString) -> Value {
    text(value).with("tone", "muted")
}

/// Small muted text.
pub fn note(value: impl ToString) -> Value {
    muted(value).with("size", "small")
}

pub fn stack(children: Vec<Value>) -> Value {
    json!({"type": "stack", "direction": "column"}).with("children", Value::Array(children))
}

/// Prepend the compact native badge to a package's isolated preview body.
/// `face` uses the same presentation as [`crate::Host::badge`]. Older clients
/// keep the existing preview body.
pub fn badge_preview(host: &crate::Host, face: Value, body: Value) -> Value {
    badge_preview_with(host, body, || face)
}

/// Build the face only when the client can display it.
pub fn badge_preview_with(host: &crate::Host, body: Value, face: impl FnOnce() -> Value) -> Value {
    if !host.has_feature("widgets.badge_preview.v1") {
        return body;
    }
    stack(vec![
        row(vec![json!({"type":"badge_preview"}).with("face", face())]),
        body,
    ])
    .with("gap", "medium")
}

pub fn fill(children: Vec<Value>) -> Value {
    json!({"type": "fill"}).with("children", Value::Array(children))
}

/// Full-height columns; `None` widths share the rest.
pub fn split(children: Vec<Value>, widths: Vec<Option<f64>>) -> Value {
    json!({"type": "split"})
        .with("children", Value::Array(children))
        .with("widths", json!(widths))
}

pub fn card(title: Option<&str>, children: Vec<Value>) -> Value {
    json!({"type": "card"})
        .with("children", Value::Array(children))
        .maybe("title", title)
}

/// Native settings caption and one control. Options: `description` (hover
/// help), `below` (multiline content below its caption). Requires
/// `widgets.setting_row.v1`. Option `reset` uses [`setting_reset`] and requires
/// `widgets.setting_row.reset.v1`; shares the client's ordinary settings layout.
pub fn setting_row(id: &str, label: &str, control: Value) -> Value {
    Value::Object(Map::from_iter([
        ("type".into(), "setting_row".into()),
        ("id".into(), id.into()),
        ("label".into(), label.into()),
        ("control".into(), control),
    ]))
}

/// Optional reset of one setting. Add only when that setting differs from its
/// default/inherited value. Options: `hint` (up to 4096 UTF-8 bytes), `value`.
/// `action` must be non-blank and at most 256 UTF-8 bytes. This is an action
/// descriptor, not a widget; the client owns its icon, layout and tooltip.
pub fn setting_reset(action: &str) -> Value {
    json!({"action":action})
}

/// Native self-contained color SVG. Dimensions are logical pixels.
pub fn svg(source: impl Into<String>, width: f64, height: f64) -> Value {
    json!({"type":"svg"})
        .with("source", tight_string(source.into()))
        .with("width", width)
        .with("height", height)
}

pub fn divider() -> Value {
    json!({"type": "divider"})
}

/// Empty room in a row that pushes the following items to its end.
pub fn spacer() -> Value {
    json!({"type": "spacer"})
}

/// A compact strip at an edge of a panel with a line on top: what comes
/// before a [`spacer`] sits at the start, the rest at the end. Option:
/// `border` (false — no line, as a footer right under a list).
pub fn bar(children: Vec<Value>) -> Value {
    json!({"type": "bar"}).with("children", Value::Array(children))
}

/// The editor area at the bottom of a panel: a line on top and the editor
/// background behind a flush [`input`] and the [`bar`] under it.
pub fn panel_editor(children: Vec<Value>) -> Value {
    json!({"type": "panel_editor"}).with("children", Value::Array(children))
}

/// Shared delayed spinner; no custom animation is needed in a package.
pub fn loading(text: impl ToString) -> Value {
    text_node("loading", text.to_string())
}

/// A muted message centered in the room left, for an empty list.
pub fn empty(text: impl ToString) -> Value {
    text_node("empty", text.to_string())
}

/// A small Lucide icon; option `tone` (muted by default).
pub fn icon(name: &str) -> Value {
    json!({"type": "icon", "name": name})
}

pub fn badge(label: impl ToString) -> Value {
    json!({"type": "badge", "label": label.to_string()})
}

pub fn metric(label: &str, value: impl ToString) -> Value {
    json!({"type": "metric", "label": label}).with("value", tight_string(value.to_string()))
}

pub fn progress(value: f64, max: f64) -> Value {
    json!({"type": "progress", "value": value, "max": max})
}

fn table_rows(columns: &[&str], rows: Vec<Value>) -> Value {
    json!({"type": "table", "columns": columns}).with("rows", Value::Array(rows))
}

pub fn table(columns: &[&str], rows: Vec<Vec<String>>) -> Value {
    table_rows(
        columns,
        rows.into_iter()
            .map(|row| Value::Array(row.into_iter().map(tight_string).collect()))
            .collect(),
    )
}

/// Key/value pairs as a two-column table.
pub fn kv(rows: Vec<(&str, String)>) -> Value {
    table_rows(
        &["Параметр", "Значение"],
        rows.into_iter()
            .map(|(key, value)| Value::Array(vec![key.into(), tight_string(value)]))
            .collect(),
    )
}

/// Asks the user before a button or menu item sends its action.
pub fn confirm(title: &str) -> Value {
    json!({"title": title})
}

/// Asks for one line of text before a button or menu item sends its
/// action; the action gets `{value, text}`. Optional fields: `placeholder`,
/// `value` (initial text), `ok`, `stem` (select the name before the last dot).
pub fn prompt(title: &str) -> Value {
    json!({"title": title})
}

/// Moves an already-built menu into a compact retained value without
/// serializing its nested action descriptors and strings again.
pub fn compact_menu(items: Vec<Value>) -> Value {
    compact(Value::Array(items))
}

/// One entry of a `menu` node, a split button or a row's context menu.
/// Options: `checked`, `disabled`, `danger`, `separated`, `confirm`, `prompt`.
pub fn item(label: &str, action: &str) -> Value {
    json!({"label": label, "action": action})
}

/// A section label inside a menu; it cannot be picked.
pub fn menu_header(label: &str) -> Value {
    json!({"label": label, "header": true})
}

/// A button with a chevron part that opens `items`.
pub fn split_button(label: &str, action: &str, items: Vec<Value>) -> Value {
    button(label, action).with("menu", items)
}

pub fn menu(items: Vec<Value>) -> Value {
    json!({"type": "menu", "label": ""}).with("items", compact_menu(items))
}

pub fn checkbox(label: &str, checked: bool, action: &str) -> Value {
    json!({"type": "checkbox", "label": label, "checked": checked, "action": action})
}

/// A text field. Options: `lines`, `submit`, `flush` (no frame and no
/// background, for a [`panel_editor`]), `mono`. Reuse the id and control type
/// to retain the draft; action and submit bindings follow the current view.
pub fn input(id: &str, value: &str, placeholder: &str, action: &str) -> Value {
    json!({"type": "input", "id": id, "value": value, "placeholder": placeholder, "action": action})
}

/// A compact toolbar search. The native client owns its trigger, focus,
/// Ctrl+F/Esc and reveal; the process receives the ordinary input string.
pub fn search(id: &str, value: &str, placeholder: &str, action: &str) -> Value {
    input(id, value, placeholder, action).with("search", true)
}

/// A row of ghost buttons where the selected one is highlighted, like tabs.
pub fn segments(action: &str, choices: &[(Value, String)], selected: &Value) -> Value {
    row(choices
        .iter()
        .map(|(value, label)| {
            button(label, action)
                .with("value", value.clone())
                .with("variant", "ghost")
                .with("selected", value == selected)
        })
        .collect())
}

pub fn select(
    id: &str,
    label: &str,
    choices: &[(Value, String)],
    selected: &Value,
    action: &str,
) -> Value {
    let choices = choices
        .iter()
        .map(|(value, label)| (json!(value), label.clone()));
    select_owned(id, label, choices, selected, action)
}

/// Show a select taking ownership of its choice values and labels.
pub fn select_owned(
    id: &str,
    label: &str,
    choices: impl IntoIterator<Item = (Value, String)>,
    selected: &Value,
    action: &str,
) -> Value {
    let choices = choices.into_iter();
    let (lower, upper) = choices.size_hint();
    let exact = upper == Some(lower);
    let mut options = Vec::with_capacity(if exact { lower } else { 0 });
    for (value, label) in choices {
        let selected = &value == selected;
        options.push(select_option(value, label, selected));
    }
    compact_choice_slots(&mut options);
    select_options(id, label, options, action)
}

pub(crate) fn select_option(value: Value, label: String, selected: bool) -> Value {
    json!({})
        .with("label", label)
        .with("value", value)
        .with("selected", selected)
}

pub(crate) fn select_options(
    id: &str,
    label: impl Into<String>,
    options: Vec<Value>,
    action: &str,
) -> Value {
    json!({"type": "select", "id": id})
        .with("label", Value::String(label.into()))
        .with("action", action)
        .with("options", Value::Array(options))
}

/// Native search, virtualized rows and keyboard selection; value is sent directly.
/// Option `search: false` uses the same rows without a search field for short
/// lists and requires `widgets.picker.v2`.
/// `title` and `back_action` use the native header with compact Search and
/// an optional Back button; requires `widgets.picker.v3`.
pub fn picker(id: &str, options: &[(Value, String)], selected: &Value, action: &str) -> Value {
    let choices = options.iter().map(|(value, label)| (value, label));
    picker_from(id, choices, selected, action)
}

/// Build a native picker directly from borrowed choice values and their labels.
pub fn picker_from<'a, L: Into<String>>(
    id: &str,
    options: impl IntoIterator<Item = (&'a Value, L)>,
    selected: &Value,
    action: &str,
) -> Value {
    picker_from_matching(id, options, |value| value == selected, action)
}

/// Build a picker when the selected value is optional or has a domain-specific identity.
pub fn picker_from_matching<'a, L: Into<String>>(
    id: &str,
    options: impl IntoIterator<Item = (&'a Value, L)>,
    is_selected: impl Fn(&Value) -> bool,
    action: &str,
) -> Value {
    let options: Vec<_> = options
        .into_iter()
        .map(|(value, label)| picker_option(value, label, is_selected(value)))
        .collect();
    picker_options(id, options, action)
}

/// Picker whose string choices are both the displayed labels and sent values.
pub fn string_picker<'a>(
    id: &str,
    names: impl IntoIterator<Item = &'a str>,
    selected: Option<&str>,
    action: &str,
) -> Value {
    let options = names
        .into_iter()
        .map(|name| picker_option(name, name, Some(name) == selected))
        .collect();
    picker_options(id, options, action)
}

fn picker_option(
    value: &(impl serde::Serialize + ?Sized),
    label: impl Into<String>,
    selected: bool,
) -> Value {
    json!({"value":value})
        .with("label", tight_string(label.into()))
        .with("selected", selected)
}

fn compact_choice_slots(options: &mut Vec<Value>) {
    // Large filtered catalogs can leave geometric growth slack in a retained
    // widget. Keep the cheap path for small menus and already tight arrays.
    const MIN_UNUSED_CHOICES: usize = 256;
    if options.capacity() - options.len() >= MIN_UNUSED_CHOICES {
        options.shrink_to_fit();
    }
}

fn picker_options(id: &str, mut options: Vec<Value>, action: &str) -> Value {
    compact_choice_slots(&mut options);
    json!({"type":"picker","id":id})
        .with("options", Value::Array(options))
        .with("action", action)
}

pub fn code(id: &str, text: &str, language: &str) -> Value {
    json!({"type": "code", "id": id, "text": text, "language": language})
}

/// A native diff: the original Git unified or apply_patch envelope. Options:
/// `files` — supplemental `{path, status?, message?}` metadata, including
/// binary/oversized files; `height` — fixed height instead of filling a view.
/// Requires `widgets.diff.v1`.
pub fn diff(id: &str, patch: &str) -> Value {
    diff_owned(id, patch.to_owned())
}

/// Same native diff as [`diff`], moving an already assembled patch into the widget.
pub fn diff_owned(id: &str, patch: String) -> Value {
    json!({"type": "diff", "id": id}).with("patch", tight_string(patch))
}

pub fn tree(id: &str, rows: Vec<Value>, action: &str) -> Value {
    json!({"type": "tree", "id": id})
        .with("rows", Value::Array(rows))
        .with("action", action)
}

/// A tree section header: a click sends `expand`/`collapse`; the keyboard
/// skips it while there are item rows, and can reopen it in a header-only tree. Options: `count`, `checked`.
pub fn tree_header(id: &str, label: &str, expanded: bool) -> Value {
    json!({"id": id, "label": label, "kind": "header", "expanded": expanded})
}

/// Value of a row checkbox: `true`, `false` or `"mixed"` when only some of
/// `total` are checked.
pub fn check_state(checked: usize, total: usize) -> Value {
    match checked {
        0 => json!(false),
        _ if checked >= total => json!(true),
        _ => json!("mixed"),
    }
}

/// Added and deleted line counts for a tree row's `stats`.
pub fn stats(added: u64, deleted: u64) -> Value {
    json!({"added": added, "deleted": deleted})
}

/// A list with a lane column, such as a commit history; rows come from
/// [`lane_row`].
pub fn lanes(id: &str, columns: Vec<Value>, rows: Vec<Value>, action: &str) -> Value {
    json!({"type": "lanes", "id": id})
        .with("columns", Value::Array(columns))
        .with("rows", Value::Array(rows))
        .with("action", action)
}

/// A row of [`lanes`] with its dot on `lane`. Set the required `cells` with
/// [`Node::with`]: one string per column, in order, with `""` for the graph.
/// Optional: `up` and `down` (lists of [`lane_segment`]), `refs`, `selected`,
/// `menu`, `hint`.
///
/// ```
/// use proteus_extension::{json, ui::{lane_row, lanes, Node}};
///
/// let columns = vec![
///     json!({"label": "Graph", "weight": 2, "kind": "graph"}),
///     json!({"label": "Author", "weight": 1}),
/// ];
/// let row = lane_row("r1", "Release notes", 0, 0).with("cells", vec!["", "Ada"]);
/// let view = lanes("changes", columns, vec![row], "choose");
/// assert_eq!(view["rows"][0]["cells"][1], "Ada");
/// ```
pub fn lane_row(id: &str, label: &str, lane: usize, color: usize) -> Value {
    json!({"id": id, "label": label, "lane": lane, "color": color})
}

/// A line of a lanes row from lane `from` at its start edge to lane `to`.
pub fn lane_segment(from: usize, to: usize, color: usize) -> Value {
    json!({"from": from, "to": to, "color": color})
}

/// A disclosure animated and remembered by the native renderer.
pub fn disclosure(id: &str, label: &str, children: Vec<Value>) -> Value {
    json!({"type":"disclosure", "id":id, "label":label}).with("children", Value::Array(children))
}

/// A centered local avatar with the person's name and secondary line.
pub fn person(name: &str, detail: &str) -> Value {
    json!({"type":"person", "name":name, "detail":detail})
}

/// A list of two-line rows from [`list_row`], such as a commit history:
/// a single click sends `{id, event: "preview"}`; a double click or Enter
/// sends `{id, event: "open"}`. Navigation keys move the cursor without
/// sending a row event.
pub fn list(id: &str, rows: Vec<Value>, action: &str) -> Value {
    json!({"type": "list", "id": id})
        .with("rows", Value::Array(rows))
        .with("action", action)
}

/// A row of [`list`]. Options: `chips`, `mark` (an icon in a small frame
/// at the end of the first line), `avatar`, `meta` (parts of the second
/// line), `hint`, `hint_detail`, `menu`.
pub fn list_row(id: &str, label: &str) -> Value {
    json!({"id": id, "label": label})
}

/// Native whole-row hold-and-drag order. A confirmed drop sends
/// `{id, before: string|null}`; `null` means the end, cancellation sends nothing.
pub fn sortable(id: &str, items: Vec<Value>, action: &str) -> Value {
    json!({"type":"sortable","id":id})
        .with("items", Value::Array(items))
        .with("action", action)
}

/// A stable sortable identity, full-width drag label and arbitrary native
/// children. Nested controls keep their own ordinary input/keyboard behavior.
pub fn sortable_item(id: &str, label: &str, children: Vec<Value>) -> Value {
    json!({"id":id,"label":label}).with("children", Value::Array(children))
}

/// A context window map: segments of square cells with a legend.
pub fn cells(segments: Vec<Value>) -> Value {
    json!({"type": "cells"}).with("segments", Value::Array(segments))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_diff_preserves_wire_and_retains_only_the_patch_bytes() {
        let borrowed: fn(&str, &str) -> Value = diff;
        for source in ["", "+Ю\t\"\n", "  diff --git a/b b/b\n"] {
            let expected = json!({"type":"diff", "id":"changes", "patch":source}).to_string();
            assert_eq!(borrowed("changes", source).to_string(), expected);
            let tight = source.to_owned().into_boxed_str().into_string();
            let mut loose = String::with_capacity(source.len() + 128);
            loose.push_str(source);
            for input in [tight, loose] {
                let old = (input.capacity() == input.len() && !input.is_empty())
                    .then_some(input.as_ptr());
                let node = diff_owned("changes", input);
                assert_eq!(node.to_string(), expected);
                let Value::String(text) = &node["patch"] else {
                    unreachable!()
                };
                assert_eq!(text.capacity(), text.len());
                if let Some(ptr) = old {
                    assert_eq!(text.as_ptr(), ptr);
                }
            }
        }
    }

    #[test]
    fn status_widgets_move_the_already_formatted_text() {
        struct Formatted(std::cell::RefCell<Option<String>>);
        impl ToString for Formatted {
            fn to_string(&self) -> String {
                self.0.borrow_mut().take().unwrap()
            }
        }

        let cases: [(&str, fn(Formatted) -> Value); 3] =
            [("text", text), ("loading", loading), ("empty", empty)];
        for (kind, render) in cases {
            let label = String::from("Загрузка \"данных\"… 🧪\n");
            let expected = json!({"type":kind,"text":label}).to_string();
            let ptr = label.as_ptr();
            let node = render(Formatted(std::cell::RefCell::new(Some(label))));
            assert_eq!(node.to_string(), expected);
            assert_eq!(node["text"].as_str().unwrap().as_ptr(), ptr);
        }
    }

    #[test]
    fn cells_move_segments_and_keep_exact_wire_order() {
        let segments = vec![
            json!({"label":"Кэш 🧪","cells":20,"color":"#ff0044","value":"120","detail":"10%"}),
        ];
        let expected = json!({"type":"cells","segments":segments}).to_string();
        let ptr = segments.as_ptr();
        let node = cells(segments);
        assert_eq!(node.to_string(), expected);
        assert_eq!(node["segments"].as_array().unwrap().as_ptr(), ptr);
    }

    #[test]
    fn badge_preview_preserves_preview_body_without_host_capability() {
        let mut host = crate::Host::default();
        let face = json!({"type":"ring", "percent":42, "tone":"muted"});
        let body = text("Preview body");
        assert_eq!(badge_preview(&host, face.clone(), body.clone()), body);
        assert_eq!(
            badge_preview_with(&host, body.clone(), || panic!("unsupported badge rendered")),
            body
        );

        host.features.insert("widgets.badge_preview.v1".into());
        let preview = badge_preview(&host, face.clone(), body.clone());
        assert_eq!(
            preview["children"][0]["children"][0]["type"],
            "badge_preview"
        );
        assert_eq!(preview["children"][0]["children"][0]["face"], face);
        assert_eq!(preview["children"][1], body);

        let label = String::from("demo");
        let original = label.as_ptr();
        let preview = badge_preview_with(&host, body, || Value::String(label));
        let retained = &preview["children"][0]["children"][0]["face"];
        assert_eq!(retained.as_str().unwrap().as_ptr(), original);
    }

    #[test]
    fn string_picker_matches_general_picker_including_duplicate_and_empty_names() {
        let names = ["main", "", "тема/🧭", "main", "quote\"", "slash\\"];
        for current in [
            None,
            Some(""),
            Some("main"),
            Some("absent"),
            Some("тема/🧭"),
        ] {
            let choices = names.map(|name| (json!(name), name.to_owned()));
            let expected = picker("b", &choices, &json!(current), "select");
            assert_eq!(
                string_picker("b", names, current, "select").to_string(),
                expected.to_string()
            );
        }
        assert_eq!(
            string_picker("b", [], None, "select").to_string(),
            picker("b", &[], &Value::Null, "select").to_string()
        );
    }

    #[test]
    fn large_select_releases_unused_capacity_after_a_filtered_tail() {
        let common = (0..1500).map(|n| (Value::from(n), format!("Choice {n}")));
        let optional = (1500..1800)
            .filter(|_| false)
            .map(|n| (Value::from(n), format!("Choice {n}")));
        let choices = common.chain(optional);
        assert_eq!(choices.size_hint(), (1500, Some(1800)));

        let root = select_owned("model", "Model", choices, &Value::from(1234), "choose");
        let options = root["options"].as_array().unwrap();
        assert_eq!(options.len(), 1500);
        assert_eq!(options[0]["label"], "Choice 0");
        assert_eq!(options[1234]["selected"], true);
        assert_eq!(options[1499]["value"], 1499);
        assert_eq!(
            options.capacity(),
            options.len(),
            "unneeded choices retained in the widget"
        );
    }

    #[test]
    fn wide_native_picker_releases_unpublished_option_slots() {
        let names = (0..8192).map(|i| format!("ветка-{i}")).collect::<Vec<_>>();
        let chosen = names[8190].as_str();
        let visible = names
            .iter()
            .enumerate()
            .filter_map(|(i, name)| (i % 2 == 0 || i == 8191).then_some(name.as_str()));
        let widget = string_picker("branches", visible, Some(chosen), "checkout");
        let options = widget["options"].as_array().unwrap();
        assert_eq!(options.len(), 4097);
        assert_eq!(widget["id"], "branches");
        assert_eq!(widget["action"], "checkout");
        assert_eq!(options[0], json!({"value":"ветка-0","label":"ветка-0","selected":false}));
        assert_eq!(options[4095], json!({"value":chosen,"label":chosen,"selected":true}));
        assert_eq!(options[4096], json!({"value":"ветка-8191","label":"ветка-8191","selected":false}));
        assert_eq!(options.capacity(), options.len(), "unused option slots");
    }

    #[test]
    fn option_envelopes_keep_order_and_all_matching_identities() {
        let chosen = json!({"z": [null, -0.0, u64::MAX], "a": false});
        let choices = [
            (Value::Null, "Все".to_owned()),
            (chosen.clone(), "Первый".to_owned()),
            (chosen.clone(), "Второй".to_owned()),
        ];
        let selected = select("id", "", &choices, &chosen, "choose");
        let picked = picker("id", &choices, &chosen, "choose");

        assert_eq!(
            selected.to_string(),
            json!({"type":"select","id":"id","label":"","action":"choose","options":[
                {"label":"Все","value":null,"selected":false},
                {"label":"Первый","value":chosen,"selected":true},
                {"label":"Второй","value":chosen,"selected":true}
            ]})
            .to_string()
        );
        assert_eq!(
            picked.to_string(),
            json!({"type":"picker","id":"id","options":[
                {"value":null,"label":"Все","selected":false},
                {"value":chosen,"label":"Первый","selected":true},
                {"value":chosen,"label":"Второй","selected":true}
            ],"action":"choose"})
            .to_string()
        );
        assert_eq!(
            picker("id", &[], &Value::Null, "").to_string(),
            r#"{"type":"picker","id":"id","options":[],"action":""}"#
        );
        assert_eq!(
            select("id", "None", &choices, &Value::Null, "choose")["options"][0]["selected"],
            true
        );
    }

    #[test]
    fn setting_row_keeps_one_control_and_optional_help() {
        let row = setting_row("radius", "Радиус", input("r", "8", "0", "radius"))
            .with("description", "Enter сохраняет значение")
            .with("below", false);
        assert_eq!(row["type"], "setting_row");
        assert_eq!(row["control"]["id"], "r");
        assert_eq!(row["control"]["action"], "radius");
        assert_eq!(row["description"], "Enter сохраняет значение");
        assert!(row.get("children").is_none());
    }

    #[test]
    fn setting_reset_is_an_optional_action_and_preserves_its_payload() {
        let control = input("r", "12", "8", "radius");
        let plain = setting_row("radius", "Радиус", control.clone());
        assert!(plain.get("reset").is_none());
        let reset = setting_reset("reset-radius")
            .with("hint", "По умолчанию: 8 px")
            .with("value", json!({"radius":8}));
        let row = plain.with("reset", reset.clone());
        assert_eq!(row["control"], control);
        assert_eq!(row["reset"], reset);
        assert!(reset.get("type").is_none());
    }

    #[test]
    fn sortable_preserves_nested_control_contracts() {
        let root = sortable(
            "hooks",
            vec![sortable_item(
                "first",
                "First",
                vec![button("Configure", "configure").with("value", "first")],
            )],
            "move",
        );
        assert_eq!(root["items"][0]["id"], "first");
        assert_eq!(root["items"][0]["children"][0]["action"], "configure");
        assert_eq!(root["action"], "move");
    }

    #[test]
    fn history_widgets_move_owned_arrays_without_changing_the_wire() {
        let rows = || vec![json!({"id": "c1", "menu": [{"action": "open"}]})];
        let columns = vec![json!({"label": "Hash", "kind": "mono"})];

        let list_rows = rows();
        let list_buf = list_rows.as_ptr();
        let graph_rows = rows();
        let graph_buf = graph_rows.as_ptr();
        let cols_buf = columns.as_ptr();

        let expected_list = json!({"type": "list", "id": "l", "rows": list_rows, "action": "open"});
        let expected_graph = json!({
            "type": "lanes", "id": "g", "columns": columns, "rows": graph_rows, "action": "pick"
        });

        let list = list("l", list_rows, "open");
        let graph = lanes("g", columns, graph_rows, "pick");
        assert_eq!(list.to_string(), expected_list.to_string());
        assert_eq!(graph.to_string(), expected_graph.to_string());

        assert_eq!(list["rows"].as_array().unwrap().as_ptr(), list_buf);
        assert_eq!(graph["columns"].as_array().unwrap().as_ptr(), cols_buf);
        assert_eq!(graph["rows"].as_array().unwrap().as_ptr(), graph_buf);
    }

    #[test]
    fn builds_check_states_and_split_buttons() {
        assert_eq!(
            (check_state(0, 3), check_state(1, 3), check_state(3, 3)),
            (json!(false), json!("mixed"), json!(true))
        );
        let button = split_button("Commit", "commit", vec![menu_header("Mode")]);
        assert_eq!(button["menu"][0]["header"], json!(true));
        let row = lane_row("c1", "Fix", 0, 2).with("down", vec![lane_segment(0, 1, 3)]);
        assert_eq!(row["down"][0]["to"], json!(1));
        let strip = bar(vec![icon("git-branch"), spacer()]).with("border", false);
        assert_eq!(strip["children"][0]["name"], json!("git-branch"));
        let history = list(
            "log",
            vec![list_row("c1", "Fix").with("meta", vec!["Ann"])],
            "log",
        );
        assert_eq!(history["rows"][0]["meta"][0], json!("Ann"));
    }

    #[test]
    fn layout_wrappers_move_children_and_keep_exact_wire_order() {
        fn assert_layout(build: impl FnOnce(Vec<Value>) -> Value, expected: Value) {
            let mut children = Vec::with_capacity(12);
            children.push(json!({"z": [null, {"label": "Пример", "action": "pick"}], "a": false}));
            let ptr = children.as_ptr();
            let capacity = children.capacity();
            let expected = expected.with("children", Value::Array(children.clone()));
            let actual = build(children);
            assert_eq!(actual.to_string(), expected.to_string());
            let retained = actual["children"].as_array().unwrap();
            assert_eq!(retained.as_ptr(), ptr);
            assert_eq!(retained.capacity(), capacity);
        }

        assert_layout(
            stack,
            json!({"type":"stack","direction":"column","children":null}),
        );
        assert_layout(
            row,
            json!({"type":"stack","direction":"row","children":null}),
        );
        assert_layout(bar, json!({"type":"bar","children":null}));
        assert_layout(
            |children| {
                split(
                    children,
                    vec![
                        None,
                        Some(320.0),
                        Some(-0.0),
                        Some(f64::NAN),
                        Some(f64::INFINITY),
                        Some(f64::NEG_INFINITY),
                    ],
                )
            },
            json!({"type":"split","children":null,"widths":[null,320.0,-0.0,null,null,null]}),
        );
        assert_layout(
            |children| card(Some("Заголовок"), children),
            json!({"type":"card","children":null,"title":"Заголовок"}),
        );
        assert_layout(
            |children| card(Some(""), children),
            json!({"type":"card","children":null,"title":""}),
        );
        assert_layout(
            |children| card(None, children),
            json!({"type":"card","children":null}),
        );
        assert_layout(
            |children| disclosure("details", "Подробности", children),
            json!({"type":"disclosure","id":"details","label":"Подробности","children":null}),
        );
        assert_eq!(
            stack(Vec::new()).to_string(),
            r#"{"type":"stack","direction":"column","children":[]}"#
        );
    }
}

#[cfg(test)]
mod select_ownership_tests {
    use super::*;

    #[test]
    fn owned_choices_preserve_wire_and_move_owned_labels_and_values() {
        let choices = [
            (Value::String("форма 🧪".repeat(64)), "Весь чат".repeat(32)),
            (json!({"b": [false, "雪"], "a": 1}), "Проверка\n".to_owned()),
        ];
        let expected = select("id", "Title", &choices, &choices[1].0, "choose");
        let selected = choices[1].0.clone();
        let val = choices[0].0.as_str().unwrap().as_ptr();
        let label = choices[0].1.as_ptr();
        let result = select_owned("id", "Title", choices, &selected, "choose");
        assert_eq!(result.to_string(), expected.to_string());
        assert_eq!(
            result["options"][0]["value"].as_str().unwrap().as_ptr(),
            val
        );
        assert_eq!(
            result["options"][0]["label"].as_str().unwrap().as_ptr(),
            label
        );
    }
}
