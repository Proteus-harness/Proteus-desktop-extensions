use std::{borrow::Cow, collections::HashMap, sync::LazyLock};

use proteus_extension::ui::{Node, badge_preview_with, picker_from, stack};
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, json, run};

#[derive(Default)]
struct Mode {
    previews: HashMap<String, DemoChoices>,
}

// Only the options offered by the demo can be retained by a preview view.
static DEMO_PERMISSIONS: LazyLock<Vec<Value>> = LazyLock::new(permission_preview);
static DEMO_BEHAVIORS: LazyLock<Vec<Value>> = LazyLock::new(behavior_preview);

// Indices into the immutable demo catalogs. Row zero is the authored default.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct DemoChoices {
    permission: usize,
    behavior: usize,
}

impl Mode {
    fn preview(&self, host: &Host, view: &str) -> Value {
        let choices = self.previews.get(view).copied().unwrap_or_default();
        let permission = DEMO_PERMISSIONS[choices.permission].at("value");
        let behavior = DEMO_BEHAVIORS[choices.behavior].at("value");
        let body = popup(
            &DEMO_PERMISSIONS,
            permission,
            Some((&DEMO_BEHAVIORS, behavior)),
        );
        badge_preview_with(host, body, || badge_face(label(&DEMO_BEHAVIORS, behavior)))
    }

    fn preview_choice(&mut self, view: &str, selector: Selector, value: &Value) {
        let options = match selector {
            Selector::Permission => &*DEMO_PERMISSIONS,
            Selector::Behavior => &*DEMO_BEHAVIORS,
        };
        let Some(index) = options.iter().position(|row| row.at("value") == value) else {
            return;
        };

        let mut choices = self.previews.get(view).copied().unwrap_or_default();
        match selector {
            Selector::Permission => choices.permission = index,
            Selector::Behavior => choices.behavior = index,
        }
        if choices == DemoChoices::default() {
            self.previews.remove(view);
        } else {
            self.previews.insert(view.to_owned(), choices);
        }
    }
}

impl Extension for Mode {
    fn project_session_state() -> Option<fn(&mut Value)> {
        Some(|state| {
            if let Some(state) = state.as_object_mut() {
                state.retain(|key, _| key == "config");
                if let Some(config) = state.get_mut("config").and_then(Value::as_object_mut) {
                    config.retain(|key, _| key == "session_settings");
                    // Keep the same selectors as render and action. Other packages'
                    // select lists must not pin a model catalog or invalidate this badge.
                    if let Some(Value::Array(rows)) = config.get_mut("session_settings") {
                        rows.retain(|row| {
                            row.at("control").str("type") != "select"
                                || Selector::for_action(row.str("id")).is_some()
                        });
                    }
                }
            }
        })
    }

    fn session_state_render_key() -> Option<fn(&Value) -> &Value> {
        // Only the configured selectors feed the live UI. Pending choices are
        // redrawn separately by the SDK on action and command acknowledgement.
        Some(|state| state.at("config").at("session_settings"))
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        if surface == Surface::Preview {
            host.show(view, self.preview(host, view));
            return Ok(());
        }
        // Rebinding a view ID does not require a close. Its demo choices
        // belong to the preview, not the real surface that replaced it.
        self.previews.remove(view);
        let (permission, behavior_setting) = controls(host);
        let options = permission.map_or(&[][..], |control| control.list("options"));
        let current = displayed_value(host, Selector::Permission.action(), permission);
        let behavior = behavior_control(host, behavior_setting);
        match surface {
            Surface::Badge => {
                let (title, text, lines) = match behavior {
                    Some((behavior_options, behavior_current)) => (
                        "Режим",
                        label(behavior_options, behavior_current),
                        vec![format!("Разрешения: {}", label(options, current))],
                    ),
                    None => ("Разрешения", label(options, current), Vec::new()),
                };
                let face = badge_face(text);
                host.send_badge(
                    view,
                    title,
                    lines,
                    Some(face),
                    permission.is_none() && behavior.is_none(),
                );
            }
            Surface::Popup => host.show(view, popup(options, current, behavior)),
            _ => {}
        }
        Ok(())
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.previews.remove(view);
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        let Some(selector) = Selector::for_action(action) else {
            return Ok(());
        };
        if host.surface(view) == Some(Surface::Preview) {
            self.preview_choice(view, selector, value);
            return Ok(());
        }
        if options_for(host, action)
            .iter()
            .any(|option| option.at("value") == value)
        {
            if host.setting_value_ref(action) != Some(value) {
                host.set_session(action, value.clone())?;
            }
            host.close_popup();
        }
        Ok(())
    }
}

fn badge_face(text: Cow<'_, str>) -> Value {
    json!({"type":"text", "caret":true, "text":text, "tone":"muted"})
}

fn options_for<'a>(host: &'a Host, id: &str) -> &'a [Value] {
    host.setting(id)
        .map(|control| control.list("options"))
        .unwrap_or(&[])
}

/// Both display controls come from the first matching select, as in Host::setting.
fn controls(host: &Host) -> (Option<&Value>, Option<&Value>) {
    let mut permission = None;
    let mut behavior = None;
    for setting in host.iter_session_settings() {
        match Selector::for_action(setting.str("id")) {
            Some(Selector::Permission) => {
                permission.get_or_insert_with(|| setting.at("control"));
            }
            Some(Selector::Behavior) => {
                behavior.get_or_insert_with(|| setting.at("control"));
            }
            _ => {}
        }
        if permission.is_some() && behavior.is_some() {
            break;
        }
    }
    (permission, behavior)
}

fn displayed_value<'a>(host: &'a Host, id: &str, control: Option<&'a Value>) -> &'a Value {
    // Display treats absent and null alike, but a pending null still overrides
    // a configured choice.
    host.pending_setting(id)
        .or_else(|| control.map(|control| control.at("value")))
        .unwrap_or(&Value::Null)
}

/// A single baseline option needs no second selector. Clients expose no
/// package-specific behavior; this extension consumes the generic setting ID.
fn behavior_control<'a>(
    host: &'a Host,
    control: Option<&'a Value>,
) -> Option<(&'a [Value], &'a Value)> {
    let options = control?.list("options");
    options
        .iter()
        .any(|option| {
            option
                .at("value")
                .as_str()
                .is_some_and(|id| id != "_default")
        })
        .then(|| {
            (
                options,
                displayed_value(host, Selector::Behavior.action(), control),
            )
        })
}

#[derive(Clone, Copy)]
enum Selector {
    Permission,
    Behavior,
}

impl Selector {
    fn action(self) -> &'static str {
        match self {
            Self::Permission => "mode",
            Self::Behavior => "behavior_mode",
        }
    }

    fn for_action(action: &str) -> Option<Self> {
        [Self::Permission, Self::Behavior]
            .into_iter()
            .find(|selector| selector.action() == action)
    }

    fn picker(self, options: &[Value], current: &Value) -> Value {
        let (id, title) = match self {
            Self::Permission => ("permission-modes", "Разрешения"),
            Self::Behavior => ("behavior-modes", "Режим"),
        };
        let choices = options
            .iter()
            .map(|option| (option.at("value"), option_label(option)));
        picker_from(id, choices, current, self.action())
            .with("title", title)
            .with("search", false)
    }
}

fn popup(options: &[Value], current: &Value, behavior: Option<(&[Value], &Value)>) -> Value {
    let mut children = Vec::new();
    if let Some((options, current)) = behavior {
        children.push(Selector::Behavior.picker(options, current));
    }
    if !options.is_empty() {
        children.push(Selector::Permission.picker(options, current));
    }
    stack(children)
}
fn permission_preview() -> Vec<Value> {
    vec![
        json!({"value":"normal","name":"С подтверждением"}),
        json!({"value":"full_access","name":"Полный доступ"}),
        json!({"value":"plan","name":"Только чтение"}),
    ]
}
fn behavior_preview() -> Vec<Value> {
    vec![
        json!({"value":"_default","name":"По умолчанию"}),
        json!({"value":"review","name":"Ревью"}),
    ]
}

/// Keep the server's label when present; show the stable value rather than
/// leaving either the badge or a picker row blank for an unnamed option.
fn option_label(option: &Value) -> Cow<'_, str> {
    match option
        .opt_str("name")
        .filter(|name| !name.trim().is_empty())
    {
        Some(name) => Cow::Borrowed(name),
        None => raw_label(option.at("value")),
    }
}

fn label<'a>(options: &'a [Value], current: &'a Value) -> Cow<'a, str> {
    options
        .iter()
        .find(|option| option.at("value") == current)
        .map_or_else(|| raw_label(current), option_label)
}

fn raw_label(value: &Value) -> Cow<'_, str> {
    match value {
        Value::Null => Cow::Borrowed("—"),
        Value::String(name) if name.is_empty() => Cow::Borrowed("—"),
        Value::String(name) => Cow::Borrowed(name),
        other => Cow::Owned(other.to_string()),
    }
}
fn main() {
    run(Mode::default());
}

#[cfg(test)]
mod tests {
    use super::*;
    fn host(behavior: Vec<Value>) -> Host {
        let mut host = Host::default();
        host.state = Some(json!({"config":{"session_settings":[
            {"id":"mode","control":{"type":"select","value":"normal","options":permission_preview()}},
            {"id":"behavior_mode","control":{"type":"select","value":"_default","options":behavior}}
        ]}}));
        host
    }
    #[test]
    fn parked_mode_state_keeps_its_controls_and_unknown_shapes_not_the_full_registry() {
        let project = Mode::project_session_state().unwrap();
        let mut state = json!({"config":{"registered_tools":[{"name":"read"}],
            "session_settings":[{"id":"mode","control":{"type":"select","future":true}},
                {"id":"future","custom":null}]}, "pending": {}, "execution": {}});
        let key = Mode::session_state_render_key().unwrap();
        let original = key(&state).clone();
        project(&mut state);
        assert_eq!(state, json!({"config":{"session_settings":original}}));
        assert_eq!(key(&state), &original);
        for mut state in [Value::Null, json!({}), json!({"config":null})] {
            let before = state.clone();
            project(&mut state);
            assert_eq!(state, before);
        }
    }

    #[test]
    fn other_selectors_neither_survive_projection_nor_refresh_mode() {
        let project = Mode::project_session_state().unwrap();
        let key = Mode::session_state_render_key().unwrap();
        let mut h = host(behavior_preview());
        let mut other = h.state.clone().unwrap();
        let rows = other["config"]["session_settings"].as_array_mut().unwrap();
        rows.insert(
            0,
            json!({"id":"model","control":{"type":"select","options":[{"name":"A"}]}}),
        );
        rows.push(json!({"id":"custom","control":{"type":"select","value":1}}));
        project(&mut other);
        project(&mut other);
        assert_eq!(key(&other), key(h.state.as_ref().unwrap()));

        let state = h.state.as_mut().unwrap();
        state["config"]["session_settings"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"mode","control":{"type":"select","value":"duplicate"}}));
        project(state);
        assert_ne!(key(&other), key(state));
        assert_eq!(controls(&h).0.unwrap().str("value"), "normal");
    }

    #[test]
    fn incremental_mode_input_tracks_settings_not_runtime_activity() {
        let key = Mode::session_state_render_key().unwrap();
        let mut state = json!({"config":{"session_settings":[
            {"id":"behavior_mode","control":{"type":"select","value":"review"}}
        ]}});
        let before = key(&state).clone();
        state["execution"] = json!({"active":{"run_id":"other"}});
        state["config"]["model"] = json!({"name":"other"});
        assert_eq!(key(&state), &before);
        state["config"]["session_settings"][0]["control"]["value"] = json!("changed");
        assert_ne!(key(&state), &before);
        assert_ne!(key(&Value::Null), &before);
    }

    #[test]
    fn each_mode_preview_owns_its_demo_choices_until_closed() {
        fn selected(root: &Value, picker: usize) -> &Value {
            root["children"][1]["children"][picker]
                .list("options")
                .iter()
                .find(|option| option.bool("selected"))
                .unwrap()
                .at("value")
        }

        let mut host = host(behavior_preview());
        host.features.insert("widgets.badge_preview.v1".into());
        let mut mode = Mode::default();
        let initial = mode.preview(&host, "left");
        assert_eq!(selected(&initial, 0), "_default");
        assert_eq!(selected(&initial, 1), "normal");

        mode.preview_choice("left", Selector::Behavior, &json!("review"));
        mode.preview_choice("left", Selector::Permission, &json!("plan"));
        let chosen = mode.preview(&host, "left");
        assert_eq!(selected(&chosen, 0), "review");
        assert_eq!(selected(&chosen, 1), "plan");
        assert_eq!(
            chosen["children"][0]["children"][0]["face"]["text"],
            "Ревью"
        );
        assert_eq!(mode.preview(&host, "right"), initial);

        mode.preview_choice("right", Selector::Behavior, &json!("review"));
        mode.closed(&mut host, "left");
        assert_eq!(mode.preview(&host, "left"), initial);
        let right = mode.preview(&host, "right");
        assert_eq!(selected(&right, 0), "review");
        assert_eq!(selected(&right, 1), "normal");
        assert_eq!(host.setting_value("mode"), Some(json!("normal")));
        assert_eq!(host.setting_value("behavior_mode"), Some(json!("_default")));
    }

    #[test]
    fn preview_only_retains_choices_that_differ_from_the_catalog_defaults() {
        let mut mode = Mode::default();
        mode.preview_choice("untouched", Selector::Behavior, &json!("_default"));
        assert!(mode.previews.is_empty());

        for view in ["left", "right"] {
            mode.preview_choice(view, Selector::Permission, &json!("plan"));
            mode.preview_choice(view, Selector::Behavior, &json!("review"));
        }
        mode.preview_choice("left", Selector::Permission, &json!("normal"));
        assert_eq!(
            DEMO_BEHAVIORS[mode.previews["left"].behavior].at("value"),
            "review"
        );
        mode.preview_choice("left", Selector::Behavior, &json!("_default"));
        assert!(!mode.previews.contains_key("left"));
        assert_eq!(mode.previews.len(), 1);
        assert_ne!(mode.previews["right"].permission, 0);
        assert_ne!(mode.previews["right"].behavior, 0);
    }

    #[test]
    fn preview_ignores_choices_not_offered_by_its_own_selector() {
        let mut host = host(behavior_preview());
        host.features.insert("widgets.badge_preview.v1".into());
        let mut mode = Mode::default();
        mode.preview_choice("left", Selector::Permission, &json!("plan"));
        mode.preview_choice("left", Selector::Behavior, &json!("review"));
        let expected = mode.preview(&host, "left");
        for value in [json!("removed"), Value::Null, json!({"name":"old choice"})] {
            mode.preview_choice("left", Selector::Permission, &value);
            mode.preview_choice("left", Selector::Behavior, &value);
        }
        mode.preview_choice("left", Selector::Permission, &json!("review"));
        mode.preview_choice("left", Selector::Behavior, &json!("plan"));
        assert_eq!(mode.preview(&host, "left"), expected);
    }

    #[test]
    fn rebinding_one_demo_view_releases_its_choices_without_closing_the_sibling() {
        let mut host = host(behavior_preview());
        for surface in [Surface::Popup, Surface::Badge] {
            let mut mode = Mode::default();
            for view in ["moving", "sibling"] {
                mode.preview_choice(view, Selector::Behavior, &json!("review"));
                mode.preview_choice(view, Selector::Permission, &json!("plan"));
            }
            let chosen = mode.preview(&host, "sibling");
            let initial = Mode::default().preview(&host, "moving");
            assert_ne!(initial, chosen);
            mode.render(&mut host, "moving", surface, None).unwrap();
            assert_eq!(mode.preview(&host, "moving"), initial);
            assert_eq!(mode.preview(&host, "sibling"), chosen);
        }
    }

    #[test]
    fn badge_names_the_current_mode_and_preserves_unknown_values() {
        assert_eq!(
            label(&permission_preview(), &json!("plan")),
            "Только чтение"
        );
        assert_eq!(label(&[], &json!("custom")), "custom");
        assert_eq!(label(&[], &Value::Null), "—");
        assert_eq!(label(&[], &json!("")), "—");
    }
    #[test]
    fn unnamed_behavior_uses_the_same_label_in_badge_and_picker() {
        let options = [
            json!({"value":"review"}),
            json!({"value":"notes","name":"  "}),
            json!({"value":"diff","name":null}),
            json!({"value":"write","name":"Draft"}),
        ];
        for (index, expected) in ["review", "notes", "diff", "Draft"].into_iter().enumerate() {
            let value = options[index].at("value");
            let picker = popup(&[], &Value::Null, Some((&options, value)));
            let row = &picker["children"][0]["options"][index];
            let badge = badge_face(label(&options, value));
            assert_eq!(row["label"], expected);
            assert_eq!(badge["text"], expected);
            assert_eq!(&row["value"], value);
            assert_eq!(row["selected"], true);
        }
    }

    #[test]
    fn baseline_only_hides_behavior_but_keeps_permission_and_named_modes_use_distinct_actions() {
        let baseline = host(vec![behavior_preview().remove(0)]);
        assert!(behavior_control(&baseline, controls(&baseline).1).is_none());
        let host = host(behavior_preview());
        let behavior = behavior_control(&host, controls(&host).1);
        let root = popup(options_for(&host, "mode"), &json!("normal"), behavior);
        let children = root.list("children");
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].str("action"), "behavior_mode");
        assert_eq!(children[1].str("action"), "mode");
    }
    #[test]
    fn display_controls_keep_first_select_and_pending_values() {
        let mut host = host(behavior_preview());
        host.session = Some("/synthetic/current-chat".into());
        host.features.insert("session.settings.v1".into());
        let settings = host.state.as_mut().unwrap()["config"]["session_settings"]
            .as_array_mut()
            .unwrap();
        settings.insert(
            0,
            json!({"id":"mode","control":{"type":"slider","value":9}}),
        );
        settings.push(json!({"id":"mode","control":{"type":"select","value":"duplicate"}}));
        for (id, control) in [
            ("mode", controls(&host).0),
            ("behavior_mode", controls(&host).1),
        ] {
            assert!(std::ptr::eq(control.unwrap(), host.setting(id).unwrap()));
            assert_eq!(
                displayed_value(&host, id, control),
                host.setting_value_ref(id).unwrap()
            );
        }
        host.set_session("mode", Value::Null).unwrap();
        assert_eq!(
            displayed_value(&host, "mode", controls(&host).0),
            &Value::Null
        );
        host.set_session("behavior_mode", json!("review")).unwrap();
        assert_eq!(
            displayed_value(&host, "behavior_mode", controls(&host).1),
            &json!("review")
        );
    }

    #[test]
    fn changing_behavior_updates_only_that_session_setting_and_rejects_stale_unknown_choices() {
        let mut host = host(behavior_preview());
        host.session = Some("/synthetic/current-chat".into());
        host.features.insert("session.settings.v1".into());
        let mut mode = Mode::default();
        mode.action(&mut host, "popup", "behavior_mode", &json!("review"))
            .unwrap();
        assert_eq!(host.setting_value("behavior_mode"), Some(json!("review")));
        assert_eq!(host.setting_value("mode"), Some(json!("normal")));
        mode.action(&mut host, "popup", "mode", &json!("plan"))
            .unwrap();
        assert_eq!(host.setting_value("mode"), Some(json!("plan")));
        assert_eq!(host.setting_value("behavior_mode"), Some(json!("review")));
        mode.action(&mut host, "popup", "behavior_mode", &json!("removed-mode"))
            .unwrap();
        assert_eq!(host.setting_value("behavior_mode"), Some(json!("review")));
    }

    #[test]
    fn legacy_permission_is_selectable_only_while_the_server_advertises_it() {
        let mut host = host(behavior_preview());
        host.session = Some("/synthetic/current-chat".into());
        host.features.insert("session.settings.v1".into());
        let options =
            host.state.as_mut().unwrap()["config"]["session_settings"][0]["control"]["options"]
                .as_array_mut()
                .unwrap();
        options.push(json!({"value":"auto","name":"Автоматически (legacy)"}));
        let mut mode = Mode::default();
        mode.action(&mut host, "popup", "mode", &json!("auto"))
            .unwrap();
        assert_eq!(host.setting_value("mode"), Some(json!("auto")));
        assert_eq!(
            label(options_for(&host, "mode"), &json!("auto")),
            "Автоматически (legacy)"
        );
        mode.action(&mut host, "popup", "mode", &json!("full_access"))
            .unwrap();
        assert_eq!(host.setting_value("mode"), Some(json!("full_access")));
        host.state.as_mut().unwrap()["config"]["session_settings"][0]["control"]["options"]
            .as_array_mut()
            .unwrap()
            .retain(|option| option.at("value") != &json!("auto"));
        mode.action(&mut host, "popup", "mode", &json!("auto"))
            .unwrap();
        assert_eq!(host.setting_value("mode"), Some(json!("full_access")));
    }
}
