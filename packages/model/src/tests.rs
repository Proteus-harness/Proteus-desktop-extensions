use super::*;
use crate::settings::STEPS_STATE;

fn host(config: Value) -> Host {
    let mut host = Host::default();
    host.features.insert("session.settings.v1".to_owned());
    host.session = Some("/one".to_owned());
    host.state = Some(json!({"config": config}));
    host
}

fn select(id: &str, value: &str, options: &[&str]) -> Value {
    let options: Vec<Value> = options
        .iter()
        .map(|option| json!({"value": option, "name": option.replace("effort:", "")}))
        .collect();
    json!({"id": id, "name": id, "control": {"type": "select", "value": value, "options": options}})
}

fn fixture(effort: &str) -> Host {
    host(
        json!({"profile": "fixture", "model": {"provider": "fixture", "name": "astra"},
                "model_options": [{"provider": "fixture", "name": "astra", "default_reasoning_effort": "high"},
                                  {"provider": "fixture", "name": "nova"}],
                "session_settings": [select("model", "astra", &["astra", "nova"]),
                                     select("reasoning_effort", effort, &["_default", "effort:low", "effort:high"])]}),
    )
}

fn steps(root: &Value) -> &Value {
    root.list("children")
        .iter()
        .find(|child| child.str("type") == "steps")
        .unwrap()
}

#[test]
fn preview_choices_are_owned_by_the_view_and_discarded_on_close() {
    fn choose(model: &mut Model, view: &str, name: &str) {
        let sample = model.preview_for(view, true);
        let choice = preview_model(sample, &json!(name)).unwrap();
        sample.state.as_mut().unwrap()["config"]["session_settings"][0]["control"]["value"] =
            choice;
    }

    fn label(model: &mut Model, view: &str) -> String {
        let sample = model.preview_for(view, true);
        badge_label(sample, settings::selected_model(sample), false)
            .0
            .into_owned()
    }

    let mut model = Model::default();
    assert_eq!(label(&mut model, "preview@1"), "Модель A · high");
    assert_eq!(label(&mut model, "preview@2"), "Модель A · high");
    choose(&mut model, "preview@1", "Модель B");
    assert_eq!(label(&mut model, "preview@1"), "Модель B · low");
    assert_eq!(label(&mut model, "preview@2"), "Модель A · high");

    choose(&mut model, "preview@2", "Модель B");
    model.closed(&mut Host::default(), "preview@1");
    assert_eq!(label(&mut model, "preview@2"), "Модель B · low");
    assert_eq!(label(&mut model, "preview@1"), "Модель A · high");
}

#[test]
fn badge_applies_minimum_when_the_provider_has_no_default() {
    let mut host = fixture(settings::DEFAULT);
    host.features.insert(STEPS_STATE.into());
    let state = host.state.as_mut().unwrap();
    state["connected"] = true.into();
    state["config"]["model_options"][0]["default_reasoning_effort"] = Value::Null;
    state["config"]["model_options"][0]["reasoning_efforts"] = json!(["high", "none", "low"]);
    let initial = state.clone();
    let root = popup::render(&host, false);
    assert!(steps(&root)["selected"].is_null());
    assert!(root.to_string().contains("Уровень выбирает провайдер"));

    let mut extension = Model::default();
    extension
        .render(&mut host, "popup", Surface::Popup, None)
        .unwrap();
    extension.closed(&mut host, "popup");
    assert_eq!(host.state.as_ref(), Some(&initial));
    assert!(host.pending_setting("reasoning_effort").is_none());
    assert_eq!(
        host.setting_value("reasoning_effort"),
        Some(json!(settings::DEFAULT))
    );

    extension
        .render(&mut host, "badge", Surface::Badge, None)
        .unwrap();
    assert_eq!(
        host.pending_setting("reasoning_effort"),
        Some(
            &json!({"model": {"provider": "fixture", "model": "astra"}, "if_unset": "effort:low"})
        )
    );
    assert_eq!(steps(&popup::render(&host, false))["selected"], 0);

    let high = settings::unique_efforts(&host)
        .position(|option| option.str("value") == "effort:high")
        .unwrap();
    extension
        .action(&mut host, "popup", "effort", &json!(high))
        .unwrap();
    assert_eq!(
        host.pending_setting("reasoning_effort"),
        Some(&json!("effort:high"))
    );
}

#[test]
fn badge_preserves_manual_and_provider_defaults() {
    for (status, selected, provider_default, efforts) in [
        ("idle", "effort:high", Value::Null, json!(["low", "high"])),
        (
            "idle",
            settings::DEFAULT,
            json!("high"),
            json!(["low", "high"]),
        ),
        ("idle", settings::DEFAULT, Value::Null, json!([])),
        (
            "running",
            settings::DEFAULT,
            Value::Null,
            json!(["low", "high"]),
        ),
    ] {
        let mut host = fixture(selected);
        let state = host.state.as_mut().unwrap();
        state["connected"] = true.into();
        state["activity"] = json!({"status":status});
        state["config"]["model_options"][0]["default_reasoning_effort"] = provider_default;
        state["config"]["model_options"][0]["reasoning_efforts"] = efforts;
        Model::default()
            .render(&mut host, "badge", Surface::Badge, None)
            .unwrap();
        assert!(host.pending_setting("reasoning_effort").is_none());
    }
}

#[test]
fn catalog_failure_keeps_the_active_model_and_replaces_the_empty_picker() {
    let error = "ChatGPT model catalog timed out: synthetic fixture";
    let host = host(json!({
        "profile": "fixture", "model": {"provider": "fixture", "name": "astra"},
        "model_catalog_error": error, "model_options": [],
        "session_settings": [select("mode", "normal", &["normal", "auto", "plan"])]
    }));
    assert!(!badge(&host).2);
    assert_eq!(badge(&host).0["text"], "astra");
    assert!(host.setting("model").is_none());
    for models_open in [false, true] {
        let root = popup::render(&host, models_open);
        let rows = root.list("children");
        assert_eq!(rows[0]["text"], "astra");
        assert_eq!(rows[1]["text"], "Каталог моделей недоступен");
        assert_eq!(rows[2]["type"], "disclosure");
        assert!(!rows[2].bool("open"));
        assert_eq!(rows[2].at("children")[0]["text"], error);
        let rendered = root.to_string();
        for absent in [
            "picker",
            "Поиск Model",
            "Подходящих Model нет",
            "effort_reset",
            "refresh",
        ] {
            assert!(!rendered.contains(absent), "{rendered}");
        }
    }
    assert!(settings::config(&host).list("model_options").is_empty());
}

#[test]
fn partial_catalog_keeps_advertised_choices_in_the_legacy_picker() {
    let mut host = host(json!({
        "model": {"provider": "fixture", "name": "a"},
        "model_catalog_error": "other provider unavailable",
        "session_settings": [select("model", "a", &["a", "b"])],
    }));
    host.features.insert("widgets.picker.v3".into());
    let root = popup::render(&host, false);
    let rows = root.list("children");
    assert_eq!(root["transition"], "models");
    assert_eq!(rows[0]["type"], "picker");
    assert_eq!(rows[0]["options"][1]["value"], "b");
    assert_eq!(rows[1]["type"], "disclosure");
    assert_eq!(badge(&host).1[1], "Часть моделей недоступна");
}

#[test]
fn empty_catalog_returns_the_other_controls_even_from_an_open_model_list() {
    for catalog_error in [Some("provider unavailable"), None] {
        let mut host = host(json!({
            "model_catalog_error": catalog_error,
            "session_settings": [
                select("model", "a", &[]),
                select("org.example/style", "short", &["short", "long"]),
            ],
        }));
        host.features.insert(GROUPED_PICKER.into());
        host.features.insert("widgets.popup_layout.v1".into());
        for open in [false, true] {
            let root = popup::render(&host, open);
            assert_eq!(root["transition"], "summary");
            assert_eq!(root["popup_layout"]["page"], "home");
            let rows = root.list("children");
            assert!(rows[0]["children"][0].get("action").is_none());
            assert!(
                rows.iter()
                    .any(|row| row.str("action") == "setting:org.example/style")
            );
            assert_eq!(
                rows.iter().any(|row| row.str("type") == "disclosure"),
                catalog_error.is_some(),
            );
        }
    }
}

#[test]
fn grouped_catalog_warning_keeps_summary_and_child_picker() {
    let mut host = host(json!({
        "model_catalog_error": "other provider unavailable",
        "model_options": [{"provider":"fixture","name":"available"}],
        "session_settings": [select("org.example/style", "short", &["short", "long"])],
    }));
    host.features.insert(GROUPED_PICKER.into());
    host.features.insert("widgets.popup_layout.v1".into());
    let home = popup::render(&host, false);
    assert_eq!(home["popup_layout"]["page"], "home");
    assert_eq!(home["children"][0]["children"][0]["action"], "models");
    assert_eq!(home["children"][1]["type"], "disclosure");
    assert_eq!(home["children"][2]["action"], "setting:org.example/style");
    let child = popup::render(&host, true);
    assert_eq!(child["popup_layout"]["page"], "child");
    assert_eq!(child["children"][0]["back_action"], "back");
    assert_eq!(
        child["children"][0]["options"][0]["value"]["model"],
        "available"
    );
    assert_eq!(child["children"][1]["type"], "disclosure");
}

#[test]
fn selected_model_stays_visible_without_a_model_selector() {
    let host = host(json!({"model": {"name": "astra"}, "session_settings": []}));
    assert!(!badge(&host).2);
    let root = popup::render(&host, false);
    assert_eq!(root.at("children")[0]["text"], "astra");
    assert!(!root.to_string().contains("picker"));
}

#[test]
fn truly_absent_model_is_hidden_but_catalog_failure_is_visible() {
    let mut host =
        host(json!({"model": null, "session_settings": [select("mode", "normal", &["normal"])]}));
    assert!(badge(&host).2);
    host.state.as_mut().unwrap()["config"]["model_catalog_error"] = json!("synthetic failure");
    assert!(!badge(&host).2);
    assert_eq!(badge(&host).0["text"], "Model");
    host.state.as_mut().unwrap()["config"]["model_catalog_error"] = Value::Null;
    host.state.as_mut().unwrap()["config"]["model"] = json!({"name": ""});
    assert!(badge(&host).2);
}

#[test]
fn new_select_settings_need_no_native_client_change() {
    let mut host = host(json!({"session_settings": [
        {"id": "org.example/style", "name": "Style", "category": "future-category",
         "control": {"type": "select", "value": "short", "options": [{"value": "short", "name": "Short"}, {"value": "long", "name": "Long"}]}},
        {"id": "future-slider", "name": "Future", "control": {"type": "slider", "value": 1}},
        select("mode", "normal", &["normal"]),
        select("behavior_mode", "_default", &["_default", "review"]),
        select("org.example/layout", "wide", &["wide", "narrow"]),
    ]}));
    let root = popup::render(&host, false);
    assert_eq!(root["transition"], "summary");
    let actions: Vec<_> = root
        .list("children")
        .iter()
        .filter_map(|node| node.opt_str("action"))
        .collect();
    assert_eq!(
        actions,
        ["setting:org.example/style", "setting:org.example/layout"]
    );
    assert!(!badge(&host).2);
    let mut model = Model::default();
    model
        .action(
            &mut host,
            "popup",
            "setting:org.example/style",
            &json!("long"),
        )
        .unwrap();
    assert_eq!(host.setting_value("org.example/style"), Some(json!("long")));
    model
        .action(
            &mut host,
            "popup",
            "setting:behavior_mode",
            &json!("review"),
        )
        .unwrap();
    assert!(host.pending_setting("behavior_mode").is_none());
    host.features.clear();
    assert!(
        host.set_session("org.example/style", json!("short"))
            .is_err()
    );
}

#[test]
fn extra_select_preserves_non_string_values_and_option_order() {
    let opaque = json!({"preset":"wide","opts":[true,null,3]});
    let host = host(json!({"session_settings":[{
        "id":"org.example/layout",
        "name":"Оформление",
        "control":{"type":"select","value":opaque,"options":[
            {"value":null,"name":"Сбросить"},
            {"value":opaque,"name":"Широкое"},
            {"value":42}
        ]}
    }]}));
    let popup = popup::render(&host, false);
    let select = &popup["children"][1];
    assert_eq!(
        select,
        &json!({
            "type":"select","id":"org.example/layout","label":"Оформление",
            "action":"setting:org.example/layout","options":[
                {"label":"Сбросить","value":null,"selected":false},
                {"label":"Широкое","value":opaque,"selected":true},
                {"label":"","value":42,"selected":false}
            ]
        })
    );
}

#[test]
fn profile_effort_follows_the_model_default() {
    let mut host = fixture("_default");
    assert_eq!(badge(&host).0["text"], "astra · high");
    let root = popup::render(&host, false);
    let text = root.to_string();
    assert!(!text.contains("Рассуждения") && !text.contains("effort_reset"));
    assert_eq!(root.list("children").len(), 2);
    assert_eq!(steps(&root)["selected"], json!(1));
    Model::default()
        .action(&mut host, "popup", "effort", &json!(0))
        .unwrap();
    assert_eq!(badge(&host).0["text"], "astra · low");
    let root = popup::render(&host, false);
    assert_eq!(root.list("children").len(), 2);
    let header = root.at("children")[0].list("children");
    assert_eq!(header.len(), 1);
    assert_eq!(steps(&root)["selected"], json!(0));
}

#[test]
fn repeated_effort_values_have_one_step_and_keep_action_indices() {
    let mut host = fixture("_default");
    let options =
        &mut host.state.as_mut().unwrap()["config"]["session_settings"][1]["control"]["options"];
    let low = options[1].clone();
    let high = options[2].clone();
    *options = json!([
        {"value": "_default", "name": "Default"},
        low,
        {"value": "effort:low", "name": "Duplicate low"},
        high,
        {"value": "effort:high", "name": "Duplicate high"}
    ]);
    let root = popup::render(&host, false);
    assert_eq!(steps(&root)["options"], json!(["low", "high"]));
    assert_eq!(steps(&root)["selected"], json!(1));
    Model::default()
        .action(&mut host, "popup", "effort", &json!(1))
        .unwrap();
    assert_eq!(
        host.setting_value("reasoning_effort"),
        Some(json!("effort:high"))
    );
    assert_eq!(badge(&host).0["text"], "astra · high");
}

#[test]
fn equal_effort_labels_do_not_merge_distinct_values() {
    let host = host(json!({"session_settings": [{
        "id": "reasoning_effort", "control": {"type": "select", "value": "effort:high", "options": [
            {"value": "effort:low", "name": "Custom"},
            {"value": "effort:high", "name": "Custom"}
        ]}
    }]}));
    let efforts: Vec<_> = settings::unique_efforts(&host).collect();
    assert_eq!(efforts.len(), 2);
    assert_eq!(
        settings::effort_position(&host, &efforts, settings::selected_model(&host).as_ref()),
        Some(1)
    );
}

#[test]
fn model_list_opens_and_closes() {
    let mut host = fixture("effort:low");
    let mut model = Model::default();
    model
        .action(&mut host, "popup", "models", &Value::Null)
        .unwrap();
    let root = popup::render(&host, model.models_open.contains("popup"));
    let chooser = &root.at("children")[0];
    assert_eq!(chooser["back_action"], "back");
    assert_eq!(chooser["title"], "Model · fixture");
    let choices: Vec<(&str, bool)> = chooser
        .list("options")
        .iter()
        .map(|choice| (choice.str("label"), choice.bool("selected")))
        .collect();
    assert_eq!(choices, [("astra", true), ("nova", false)]);
    model
        .action(&mut host, "popup", "escape", &Value::Null)
        .unwrap();
    assert!(!model.models_open.contains("popup"));
    model
        .action(&mut host, "popup", "models", &Value::Null)
        .unwrap();
    model
        .action(&mut host, "popup", "model", &json!("nova"))
        .unwrap();
    assert!(!model.models_open.contains("popup"));
    assert_eq!(
        settings::selected_model(&host).map(|model| model.name),
        Some("nova")
    );
}

#[test]
fn reopened_picker_starts_at_the_summary_without_resetting_other_views() {
    let mut host = fixture("effort:low");
    let mut model = Model::default();
    for view in ["popup@1", "preview@2"] {
        model
            .action(&mut host, view, "models", &Value::Null)
            .unwrap();
        assert!(model.models_open.contains(view));
    }
    model.closed(&mut host, "popup@1");
    assert!(!model.models_open.contains("popup@1"));
    let root = popup::render(&host, model.models_open.contains("popup@3"));
    assert_eq!(root["transition"], "summary");
    assert!(model.models_open.contains("preview@2"));
}

#[test]
fn several_providers_prefix_model_names() {
    let host = host(
        json!({"model_options": [{"provider": "a", "name": "x"}, {"provider": "b", "name": "y"}],
                           "session_settings": [select("model", "x", &["x", "y"])]}),
    );
    let root = popup::render(&host, false);
    let chooser = &root.at("children")[0];
    assert_eq!(chooser["title"], "Model");
    assert!(chooser["back_action"].is_null());
    assert_eq!(chooser.at("options")[1]["label"], "b/y");
}

#[test]
fn picker_labels_keep_first_catalog_match_and_unknown_model_names() {
    let host = host(json!({
        "model_options": [
            {"provider":"first", "name":"x"},
            {"provider":"second", "name":"x"},
            {"provider":"second", "name":"y"},
        ],
        "session_settings": [select("model", "y", &["y", "unknown", "x"])]
    }));
    let root = popup::render(&host, true);
    let chooser = &root.at("children")[0];
    assert_eq!(chooser["title"], "Model");
    let choices: Vec<_> = chooser
        .list("options")
        .iter()
        .map(|choice| (choice.str("label"), choice.bool("selected")))
        .collect();
    assert_eq!(
        choices,
        [("second/y", true), ("unknown", false), ("first/x", false)]
    );
}

#[test]
fn grouped_picker_keeps_provider_order_and_distinguishes_equal_model_ids() {
    let mut host = host(json!({
        "model": {"provider": "opencode", "name": "shared"},
        "model_options": [
            {"provider": "opencode", "name": "shared", "label": "Shared"},
            {"provider": "openai_codex", "name": "shared", "label": "Shared"},
            {"provider": "opencode", "name": "oc-only"},
            {"provider": "openai_codex", "name": "a-second"},
            {"provider": "openai_codex", "name": "archived", "hidden": true},
        ],
        "session_settings": [select("model", "shared", &["shared", "oc-only"])]
    }));
    host.features.insert(GROUPED_PICKER.into());
    let root = popup::render(&host, true);
    let rows = root.at("children")[0].list("options");
    let routes: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.str("group"),
                row.at("value").str("model"),
                row.bool("selected"),
            )
        })
        .collect();
    assert_eq!(
        routes,
        [
            ("ChatGPT", "shared", false),
            ("ChatGPT", "a-second", false),
            ("OpenCode", "shared", true),
            ("OpenCode", "oc-only", false),
        ]
    );

    let mut model = Model::default();
    model
        .action(&mut host, "popup", "model", rows[0].at("value"))
        .unwrap();
    assert_eq!(
        host.setting_value("model"),
        Some(json!({"provider": "openai_codex", "model": "shared"}))
    );
    let root = popup::render(&host, true);
    let rows = root.at("children")[0].list("options");
    assert!(rows[0].bool("selected"));
    assert!(!rows[2].bool("selected"));

    // A new choice can be queued while the first switch is still pending.
    // Selecting OpenCode here must also carry its exact provider.
    model
        .action(&mut host, "popup", "model", rows[3].at("value"))
        .unwrap();
    assert_eq!(
        host.setting_value("model"),
        Some(json!({"provider": "opencode", "model": "oc-only"}))
    );
    model
        .action(&mut host, "popup", "model", rows[2].at("value"))
        .unwrap();
    assert_eq!(
        host.setting_value("model"),
        Some(json!({"provider": "opencode", "model": "shared"}))
    );
}

#[test]
fn grouped_picker_uses_advertised_bare_value_for_the_current_provider() {
    let mut host = fixture("_default");
    host.features.insert(GROUPED_PICKER.into());
    let root = popup::render(&host, true);
    let rows = root.at("children")[0].list("options");
    let mut model = Model::default();
    model
        .action(&mut host, "popup", "model", rows[0].at("value"))
        .unwrap();
    assert_eq!(host.setting_value("model"), Some(json!("astra")));
    model
        .action(&mut host, "popup", "model", rows[1].at("value"))
        .unwrap();
    assert_eq!(host.setting_value("model"), Some(json!("nova")));
}

#[test]
fn usable_provider_remains_selectable_after_another_catalog_fails() {
    let mut host = host(json!({
        "model": {"provider": "openai_codex", "name": "shared"},
        "model_catalog_error": "synthetic failure",
        "model_options": [
            {"provider": "opencode", "name": "available"},
            {"provider": "opencode", "name": "shared", "hidden": true},
        ],
        "session_settings": []
    }));
    host.features.insert(GROUPED_PICKER.into());
    let root = popup::render(&host, false);
    let children = root.list("children");
    let rows = children[0].list("options");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["group"], "OpenCode");
    assert_eq!(rows[0]["value"]["model"], "available");
    assert_eq!(children[1]["type"], "disclosure");
    assert_eq!(children[1].at("children")[0]["text"], "synthetic failure");
}

#[test]
fn pending_model_switch_previews_only_the_target_providers_efforts() {
    let mut host = host(json!({
        "model": {"provider": "opencode", "name": "shared"},
        "model_options": [
            {"provider": "openai_codex", "name": "shared",
             "reasoning_efforts": ["minimal", "medium", "minimal"], "default_reasoning_effort": "medium"},
            {"provider": "opencode", "name": "shared", "default_reasoning_effort": "high"},
        ],
        "session_settings": [select("model", "shared", &["shared"]),
                             select("reasoning_effort", "_default", &["_default", "effort:low", "effort:high"])]
    }));
    host.features.insert(STEPS_STATE.into());
    let efforts: Vec<_> = settings::unique_efforts(&host).collect();
    assert_eq!(
        settings::effort_position(&host, &efforts, settings::selected_model(&host).as_ref()),
        Some(1)
    );
    host.state.as_mut().unwrap()["config"]["session_settings"][1]["control"]["value"] =
        json!("effort:high");
    let mut model = Model::default();
    model
        .action(
            &mut host,
            "popup",
            "model",
            &json!({"provider": "openai_codex", "model": "shared"}),
        )
        .unwrap();
    assert!(settings::unique_efforts(&host).next().is_none());
    let (face, lines, hidden) = badge(&host);
    assert_eq!(face["text"], "shared · medium");
    assert!(lines.iter().any(|line| line == "По умолчанию: medium"));
    assert!(!hidden);
    let tree = popup::render(&host, false);
    assert_eq!(tree.list("children").len(), 2);
    assert_eq!(steps(&tree)["options"], json!(["minimal", "medium"]));
    assert_eq!(steps(&tree)["selected"], 1);
    assert_eq!(steps(&tree)["disabled"], true);
    model
        .action(&mut host, "popup", "effort", &json!(1))
        .unwrap();
    assert!(host.pending_setting("reasoning_effort").is_none());
}

#[test]
fn pending_model_without_advertised_effort_has_no_guess_from_the_previous_provider() {
    let mut host = fixture("effort:high");
    host.state.as_mut().unwrap()["config"]["model_options"]
        .as_array_mut()
        .unwrap()
        .push(json!({"provider": "another", "name": "astra", "reasoning_efforts": []}));
    Model::default()
        .action(
            &mut host,
            "popup",
            "model",
            &json!({"provider": "another", "model": "astra"}),
        )
        .unwrap();
    assert_eq!(badge(&host).0["text"], "astra");
    let tree = popup::render(&host, false);
    assert_eq!(tree.list("children").len(), 1);
    let header = &tree.at("children")[0];
    assert_eq!(header["direction"], "row");
    assert_eq!(header.at("children")[0]["label"], "astra");
    assert!(!tree.to_string().contains("high"));
}

#[test]
fn switching_from_no_effort_keeps_the_target_default_on_the_badge_and_stepper() {
    let mut config = json!({
        "model": {"provider": "first", "name": "plain"},
        "model_options": [
            {"provider": "first", "name": "plain"},
            {"provider": "second", "name": "reasoner",
             "reasoning_efforts": ["low", "high"], "default_reasoning_effort": "high"}
        ],
        "session_settings": [select("model", "plain", &["plain"])]
    });
    let mut pending = host(config.clone());
    pending.features.insert(STEPS_STATE.into());
    assert_eq!(badge(&pending).0["text"], "plain");
    Model::default()
        .action(
            &mut pending,
            "popup",
            "model",
            &json!({"provider":"second", "model":"reasoner"}),
        )
        .unwrap();
    assert_eq!(badge(&pending).0["text"], "reasoner · high");
    assert_eq!(steps(&popup::render(&pending, false))["selected"], 1);

    config["model"] = json!({"provider":"second", "name":"reasoner"});
    config["session_settings"] = json!([
        select("model", "reasoner", &["reasoner"]),
        select(
            "reasoning_effort",
            "_default",
            &["_default", "effort:low", "effort:high"]
        )
    ]);
    let mut confirmed = host(config);
    confirmed.features.insert(STEPS_STATE.into());
    assert_eq!(badge(&confirmed).0["text"], "reasoner · high");
    let tree = popup::render(&confirmed, false);
    assert_eq!(steps(&tree)["selected"], 1);
    assert!(steps(&tree).get("disabled").is_none());

    confirmed.state.as_mut().unwrap()["config"]["model_options"][1]["default_reasoning_effort"] =
        Value::Null;
    assert_eq!(badge(&confirmed).0["text"], "reasoner");
    assert!(steps(&popup::render(&confirmed, false))["selected"].is_null());
}

#[test]
fn selected_identity_and_plain_badge_label_borrow_current_or_pending_state() {
    let mut host = fixture("_default");
    host.state.as_mut().unwrap()["config"]["model_options"][0]["default_reasoning_effort"] =
        Value::Null;
    let confirmed = settings::config(&host).at("model");
    let selected = settings::selected_model(&host).unwrap();
    let name = host.setting_value_ref("model").unwrap().as_str().unwrap();
    assert!(std::ptr::eq(selected.name, name));
    assert!(std::ptr::eq(
        selected.provider.unwrap(),
        confirmed.str("provider")
    ));
    let (text, _) = badge_label(&host, Some(selected), false);
    assert!(matches!(text, Cow::Borrowed(label) if std::ptr::eq(label, name)));

    host.set_session("model", json!({"provider":"second","model":"Юникод 🧪"}))
        .unwrap();
    let pending = host.pending_setting("model").unwrap();
    let selected = settings::selected_model(&host).unwrap();
    assert!(std::ptr::eq(selected.name, pending.str("model")));
    assert!(std::ptr::eq(
        selected.provider.unwrap(),
        pending.str("provider")
    ));
    let (text, _) = badge_label(&host, Some(selected), true);
    assert!(matches!(text, Cow::Borrowed(label) if std::ptr::eq(label, pending.str("model"))));
}

#[test]
fn projections_borrow_only_visible_settings_and_first_unique_efforts() {
    let host = host(json!({"session_settings": [
        {"id":"reasoning_effort","control":{"type":"select","value":"_default","options":[
            {"name":"Default","value":"_default"},
            {"name":"Low","value":"effort:low","opaque":{"fixture":[1,2,3]}},
            {"name":"Duplicate","value":"effort:low"},
            {"name":"Invalid","value":{"unsupported":true}},
            {"name":"High","value":"effort:high"}
        ]}},
        {"id":"style","control":{"type":"select","value":"short","options":[]}},
        {"id":"hidden","control":{"type":"slider","value":1}},
        {"id":"model","control":{"type":"select","value":"astra","options":[]}},
        {"id":"tone","control":{"type":"select","value":"dry","options":[]}}
    ]}));
    let raw = settings::config(&host).list("session_settings");
    let efforts: Vec<_> = settings::unique_efforts(&host).collect();
    let options = raw[0].at("control").list("options");
    assert_eq!(efforts.len(), 2);
    assert!(std::ptr::eq(efforts[0], &options[1]));
    assert!(std::ptr::eq(efforts[1], &options[4]));
    let mut extra = settings::extra(&host);
    assert!(std::ptr::eq(extra.next().unwrap(), &raw[1]));
    assert!(std::ptr::eq(extra.next().unwrap(), &raw[4]));
    assert!(extra.next().is_none());
}

#[test]
fn reusing_a_view_for_another_surface_releases_only_its_old_picker_state() {
    let mut host = fixture("effort:low");
    let live_config = host.state.clone();
    let mut model = Model::default();
    for view in ["moving", "sibling"] {
        model
            .render(&mut host, view, Surface::Preview, None)
            .unwrap();
        model
            .action(&mut host, view, "models", &Value::Null)
            .unwrap();
    }
    model
        .render(&mut host, "moving", Surface::Preview, None)
        .unwrap();
    assert!(model.models_open.contains("moving"));
    model
        .render(&mut host, "moving", Surface::Popup, None)
        .unwrap();
    assert!(!model.previews.contains_key("moving"));
    assert!(!model.models_open.contains("moving"));

    model
        .action(&mut host, "moving", "models", &Value::Null)
        .unwrap();
    model
        .render(&mut host, "moving", Surface::Preview, None)
        .unwrap();
    assert!(model.previews.contains_key("moving"));
    assert!(!model.models_open.contains("moving"));
    assert!(model.previews.contains_key("sibling") && model.models_open.contains("sibling"));
    assert_eq!(host.state, live_config);
}
