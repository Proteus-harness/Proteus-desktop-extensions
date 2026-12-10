use std::{borrow::Cow, collections::HashMap};

use proteus_extension::ui::{Node, badge_preview, picker_from, stack};
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, json, run};

#[derive(Default)]
struct Mode {
    previews: HashMap<String, DemoChoices>,
}

#[derive(Default)]
struct DemoChoices {
    permission: Option<Value>,
    behavior: Option<Value>,
}

impl Mode {
    fn preview(&self, host: &Host, view: &str) -> Value {
        let choices = self.previews.get(view);
        let permission_options = permission_preview();
        let behavior_options = behavior_preview();
        let default_permission = json!("normal");
        let default_behavior = json!("_default");
        let permission = choices
            .and_then(|choices| choices.permission.as_ref())
            .unwrap_or(&default_permission);
        let behavior = choices
            .and_then(|choices| choices.behavior.as_ref())
            .unwrap_or(&default_behavior);
        let face = badge_face(label(&behavior_options, behavior));
        let body = popup(
            &permission_options,
            permission,
            Some((&behavior_options, behavior)),
        );
        badge_preview(host, face, body)
    }

    fn preview_choice(&mut self, view: &str, action: &str, value: &Value) {
        if !matches!(action, "mode" | "behavior_mode") {
            return;
        }
        let choices = self.previews.entry(view.to_owned()).or_default();
        if action == "mode" {
            choices.permission = Some(value.clone());
        } else {
            choices.behavior = Some(value.clone());
        }
    }
}

impl Extension for Mode {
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
        let current = displayed_value(host, "mode", permission);
        let behavior = behavior_control(behavior_setting);
        let behavior_current = displayed_value(host, "behavior_mode", behavior_setting);
        match surface {
            Surface::Badge => {
                let (text, lines) = match behavior {
                    Some(behavior_options) => (
                        label(behavior_options, behavior_current),
                        vec![format!("Разрешения: {}", label(options, current))],
                    ),
                    None => (label(options, current), Vec::new()),
                };
                let face = badge_face(text);
                host.send_badge(
                    view,
                    if behavior.is_some() {
                        "Режим"
                    } else {
                        "Разрешения"
                    },
                    lines,
                    Some(face),
                    permission.is_none() && behavior.is_none(),
                );
            }
            Surface::Popup => host.show(
                view,
                popup(
                    options,
                    current,
                    behavior.map(|options| (options, behavior_current)),
                ),
            ),
            _ => {}
        }
        Ok(())
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.previews.remove(view);
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Preview) {
            self.preview_choice(view, action, value);
            return Ok(());
        }
        if matches!(action, "mode" | "behavior_mode")
            && options_for(host, action)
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
        match setting.str("id") {
            "mode" => {
                permission.get_or_insert_with(|| setting.at("control"));
            }
            "behavior_mode" => {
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
fn behavior_control(control: Option<&Value>) -> Option<&[Value]> {
    let options = control?.list("options");
    options
        .iter()
        .any(|option| {
            option
                .at("value")
                .as_str()
                .is_some_and(|id| id != "_default")
        })
        .then_some(options)
}

fn popup(options: &[Value], current: &Value, behavior: Option<(&[Value], &Value)>) -> Value {
    let mut children = Vec::new();
    if let Some((options, current)) = behavior {
        children.push(selector(
            "behavior-modes",
            "Режим",
            options,
            current,
            "behavior_mode",
        ));
    }
    if !options.is_empty() {
        children.push(selector(
            "permission-modes",
            "Разрешения",
            options,
            current,
            "mode",
        ));
    }
    stack(children)
}
fn selector(id: &str, title: &str, options: &[Value], current: &Value, action: &str) -> Value {
    let choices = options
        .iter()
        .map(|option| (option.at("value"), option_label(option)));
    picker_from(id, choices, current, action)
        .with("title", title)
        .with("search", false)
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

        mode.preview_choice("left", "behavior_mode", &json!("review"));
        mode.preview_choice("left", "mode", &json!("plan"));
        let chosen = mode.preview(&host, "left");
        assert_eq!(selected(&chosen, 0), "review");
        assert_eq!(selected(&chosen, 1), "plan");
        assert_eq!(
            chosen["children"][0]["children"][0]["face"]["text"],
            "Ревью"
        );
        assert_eq!(mode.preview(&host, "right"), initial);

        mode.preview_choice("right", "behavior_mode", &json!("review"));
        mode.closed(&mut host, "left");
        assert_eq!(mode.preview(&host, "left"), initial);
        let right = mode.preview(&host, "right");
        assert_eq!(selected(&right, 0), "review");
        assert_eq!(selected(&right, 1), "normal");
        assert_eq!(host.setting_value("mode"), Some(json!("normal")));
        assert_eq!(host.setting_value("behavior_mode"), Some(json!("_default")));
    }

    #[test]
    fn rebinding_one_demo_view_releases_its_choices_without_closing_the_sibling() {
        let mut host = host(behavior_preview());
        for surface in [Surface::Popup, Surface::Badge] {
            let mut mode = Mode::default();
            for view in ["moving", "sibling"] {
                mode.preview_choice(view, "behavior_mode", &json!("review"));
                mode.preview_choice(view, "mode", &json!("plan"));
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
        assert!(behavior_control(controls(&baseline).1).is_none());
        let host = host(behavior_preview());
        let options = behavior_control(controls(&host).1).unwrap();
        let root = popup(
            options_for(&host, "mode"),
            &json!("normal"),
            Some((options, &json!("_default"))),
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
