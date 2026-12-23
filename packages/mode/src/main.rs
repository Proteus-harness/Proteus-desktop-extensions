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
        let behavior = &DEMO_BEHAVIORS[choices.behavior];
        let body = popup(
            &DEMO_PERMISSIONS,
            DEMO_PERMISSIONS[choices.permission].at("value"),
            Some((&DEMO_BEHAVIORS, behavior.at("value"))),
        );
        badge_preview_with(host, body, || badge_face(option_label(behavior)))
    }

    fn preview_choice(&mut self, view: &str, selector: Selector, value: &Value) {
        let mut choices = self.previews.get(view).copied().unwrap_or_default();
        // Bind the catalog and its index together. The first matching row
        // owns both the visible value and its label.
        let (options, slot) = match selector {
            Selector::Permission => (&*DEMO_PERMISSIONS, &mut choices.permission),
            Selector::Behavior => (&*DEMO_BEHAVIORS, &mut choices.behavior),
        };
        let Some((index, _)) = offered(options, value) else {
            return;
        };
        *slot = index;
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
        let [(permission, current), behavior] = live_controls(host);
        let options = permission.unwrap_or_default();
        let current = current.unwrap_or(&Value::Null);
        let behavior = behavior_control(behavior);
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
        let (options, current) = selector.live(host);
        if offered(options.unwrap_or_default(), value).is_some() {
            if current != Some(value) {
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

fn offered<'a>(options: &'a [Value], value: &Value) -> Option<(usize, &'a Value)> {
    options
        .iter()
        .enumerate()
        .find(|(_, row)| row.at("value") == value)
}

type LiveControl<'a> = (Option<&'a [Value]>, Option<&'a Value>);

fn live_controls(host: &Host) -> [LiveControl<'_>; 2] {
    let mut permission = None;
    let mut behavior = None;
    // Only the first admitted select for each ID owns its saved value.
    // Stop when both controls are known; rows for other widgets are ignored.
    for row in host.iter_session_settings() {
        match Selector::for_action(row.str("id")) {
            Some(Selector::Permission) if permission.is_none() => {
                permission = Some(row.at("control"));
            }
            Some(Selector::Behavior) if behavior.is_none() => {
                behavior = Some(row.at("control"));
            }
            _ => {}
        }
        if permission.is_some() && behavior.is_some() {
            break;
        }
    }
    [
        Selector::Permission.resolve(host, permission),
        Selector::Behavior.resolve(host, behavior),
    ]
}

/// A single baseline option needs no second selector. Clients expose no
/// package-specific behavior; this extension consumes the generic setting ID.
fn behavior_control((options, current): LiveControl<'_>) -> Option<(&[Value], &Value)> {
    let options = options?;
    options
        .iter()
        .any(|option| {
            option
                .at("value")
                .as_str()
                .is_some_and(|id| id != "_default")
        })
        .then_some((options, current.unwrap_or(&Value::Null)))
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

    // Read exactly one control for display and clicks. Unlike a saved null,
    // a pending null is a value, including after its control disappears.
    fn live(self, host: &Host) -> LiveControl<'_> {
        self.resolve(host, host.setting(self.action()))
    }

    fn resolve<'a>(self, host: &'a Host, control: Option<&'a Value>) -> LiveControl<'a> {
        let current = host
            .pending_setting(self.action())
            .or_else(|| control?.get("value").filter(|value| !value.is_null()));
        (control.map(|control| control.list("options")), current)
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
    offered(options, current).map_or_else(|| raw_label(current), |(_, option)| option_label(option))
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
    fn paired_controls_match_single_reads_with_duplicates_pending_and_malformed_rows() {
        let kinds = [
            Value::Null,
            json!({"id":"mode","control":{"type":"other","value":"blocked"}}),
            json!({"id":"mode","control":{"type":"select","value":"first","options":[1]}}),
            json!({"id":"mode","control":{"type":"select","value":null,"options":[2]}}),
            json!({"id":"behavior_mode","control":{"type":"select","value":"review","options":[3]}}),
            json!({"id":"behavior_mode","control":{"type":"select","value":"plan","options":[4]}}),
            json!({"id":7,"control":{"type":"select","value":true}}),
        ];
        let mut host = Host::default();
        host.features.insert("session.settings.v1".into());
        host.session = Some("/fixture".into());
        for pending in [
            None,
            Some(("mode", Value::Null)),
            Some(("behavior_mode", json!("review"))),
        ] {
            if let Some((id, ref value)) = pending {
                host.set_session(id, value.clone()).unwrap();
            }
            for encoding in 0..7usize.pow(4) {
                let rows: Vec<_> = (0..4)
                    .map(|shift| kinds[encoding / 7usize.pow(shift) % kinds.len()].clone())
                    .collect();
                host.state = Some(json!({"config":{"session_settings": rows}}));
                let actual = live_controls(&host);
                let expected = [
                    Selector::Permission.live(&host),
                    Selector::Behavior.live(&host),
                ];
                assert_eq!(actual, expected, "{pending:?} layout={encoding}");
            }
        }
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
        assert_eq!(Selector::Permission.live(&h).1, Some(&json!("normal")));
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
        assert!(behavior_control(live_controls(&baseline)[1]).is_none());
        let host = host(behavior_preview());
        let behavior = behavior_control(live_controls(&host)[1]);
        let root = popup(
            Selector::Permission.live(&host).0.unwrap(),
            &json!("normal"),
            behavior,
        );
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
        for selector in [Selector::Permission, Selector::Behavior] {
            let id = selector.action();
            let (options, current) = selector.live(&host);
            assert!(std::ptr::eq(
                options.unwrap(),
                host.setting(id).unwrap().list("options")
            ));
            assert_eq!(current, host.setting_value_ref(id));
        }
        host.set_session("mode", Value::Null).unwrap();
        assert_eq!(Selector::Permission.live(&host).1, Some(&Value::Null));
        host.set_session("behavior_mode", json!("review")).unwrap();
        assert_eq!(
            behavior_control(live_controls(&host)[1]).unwrap().1,
            "review"
        );
        host.state = None;
        assert_eq!(
            Selector::Behavior.live(&host),
            (None, Some(&json!("review")))
        );
        assert!(behavior_control(live_controls(&host)[1]).is_none());
    }

    #[test]
    fn saved_null_and_pending_null_look_the_same_without_merging_click_state() {
        let mut host = host(behavior_preview());
        host.session = Some("/synthetic/current-chat".into());
        host.features.insert("session.settings.v1".into());
        let control = &mut host.state.as_mut().unwrap()["config"]["session_settings"][0]["control"];
        control["value"] = Value::Null;
        control["options"] = json!([{"name":"Сброс","value":null},{"name":"Второй","value":null}]);
        let mut mode = Mode::default();
        let (options, saved) = Selector::Permission.live(&host);
        assert_eq!(saved, None);
        assert_eq!(label(options.unwrap(), &Value::Null), "Сброс");
        mode.action(&mut host, "popup", "mode", &Value::Null)
            .unwrap();
        let (options, pending) = Selector::Permission.live(&host);
        assert_eq!(pending, Some(&Value::Null));
        assert_eq!(label(options.unwrap(), &Value::Null), "Сброс");
        host.state = None;
        assert_eq!(Selector::Permission.live(&host), (None, Some(&Value::Null)));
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
            label(Selector::Permission.live(&host).0.unwrap(), &json!("auto")),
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
