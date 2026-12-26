use super::*;
use crate::popup::STEPS_STATE;

#[test]
fn losing_a_model_menu_retires_child_navigation_until_explicitly_reopened() {
    let mut host = fixture("effort:low");
    let saved = host.state.clone();
    let mut child = true;
    assert_eq!(
        popup::render_view(&host, &mut child)["transition"],
        "models"
    );
    assert!(child);
    host.state = Some(json!({"config": {}}));
    let _ = popup::render_view(&host, &mut child);
    assert!(!child);
    host.state = saved;
    assert_eq!(
        popup::render_view(&host, &mut child)["transition"],
        "summary"
    );
    assert!(!child);
}

fn host(config: Value) -> Host {
    let mut host = Host::default();
    host.features.insert("session.settings.v1".to_owned());
    host.session = Some("/one".to_owned());
    host.state = Some(json!({"config": config}));
    host
}

#[test]
fn picker_keeps_busy_and_pending_edits_without_runs_or_chat_payloads() {
    let mut h = host(json!({"model": {"provider":"p", "name":"current"}}));
    let next = json!({"provider":"p", "model":"next"});
    h.set_session("model", next.clone()).unwrap();
    let state = h.state.as_mut().unwrap();
    state["connected"] = json!(true);
    state["activity"] = json!({"status":"running"});
    state["future"] = json!({"key":true});
    let mut expected = state.clone();
    expected.as_object_mut().unwrap().remove("activity");
    expected["model_run_active"] = true.into();
    state["execution"] = json!({"active":{"run_id":"r"},"last":{"error":"diagnostic"}});
    state["context"] = json!({"used":10,"max":20});
    state["pending"] = json!({"queued_user_messages":[{"text":"draft"}]});
    let project = Model::project_session_state().unwrap();
    project(state);
    project(state);
    assert_eq!(*state, expected);
    assert_eq!(h.pending_setting("model"), Some(&next));
}

#[test]
fn selector_keeps_model_catalog_settings_and_unknown_fields_on_mount() {
    let mut extension = Model::default();
    let mut h = host(json!({"model":{"provider":"p","name":"first"},
        "model_options":[{"provider":"p","name":"first"}], "session_settings":[],
        "registered_tools":[{"name":"other","description":"not a model"}],
        "tools_enabled":["other"], "modules":["m"], "components":["c"],
        "config_path":"config.toml", "config_files":["common.toml"], "cwd":"workspace",
        "session_dir":"other", "module_epoch":7, "permission_mode":"default",
        "activity":{"status":"idle"}, "reasoning":{"effort":"high","effort_options":["high"]},
        "future_config":{"key":true}, "profile":"work", "model_catalog_error":"offline"}));
    h.state.as_mut().unwrap()["activity"] = json!({"status":"running"});
    let expected = json!({
        "model_run_active":true,
        "config":{
            "model":{"provider":"p","name":"first"},
            "model_options":[{"provider":"p","name":"first"}], "session_settings":[],
            "future_config":{"key":true}, "profile":"work", "model_catalog_error":"offline"
        }
    });
    Model::project_session_state().unwrap()(h.state.as_mut().unwrap());
    for surface in [Surface::Preview, Surface::Badge, Surface::Popup] {
        extension.render(&mut h, "sample", surface, None).unwrap();
        assert_eq!(h.state.as_ref(), Some(&expected));
    }
}

#[test]
fn model_releases_mode_selectors_without_reordering_other_controls() {
    let first = select("org.example/mode", "a", &["a", "b"]);
    let second = select("org.example/mode", "b", &["b"]);
    let other = json!({"id":"mode","control":{"type":"future"}});
    let mut h = host(json!({"session_settings":[
        select("mode", "normal", &["normal"]), first,
        select("behavior_mode", "_default", &["_default", "review"]), other,
        select("mode", "plan", &["plan"]), second
    ]}));
    let before = popup::render(&h, false);
    let project = Model::project_session_state().unwrap();
    project(h.state.as_mut().unwrap());
    project(h.state.as_mut().unwrap());
    assert_eq!(
        settings::config(&h)["session_settings"],
        json!([first, other, second])
    );
    assert_eq!(popup::render(&h, false), before);
    assert!(settings::can_change_extra(
        &h,
        "org.example/mode",
        &Value::Null
    ));
    assert!(!settings::can_change_extra(&h, "mode", &Value::Null));
    assert!(!settings::can_change_extra(
        &h,
        "behavior_mode",
        &Value::Null
    ));
}

#[test]
fn model_releases_only_unused_text_in_both_picker_sources() {
    let mut h = host(json!({
        "model":{"provider":"p","name":"a"},
        "model_options":[
            {"provider":"p","name":"a","label":"A","description":"catalog"},
            {"provider":"p","name":"b","description":null},
            {"description":{"future":true}}, null
        ],
        "display_text":"Tool inventory",
        "session_settings":[
            {"id":"model","control":{"type":"select","value":"a","options":[
                {"value":"a","name":"A","description":"legacy"},
                {"value":{"description":"opaque"},"name":"B","description":1}
            ]}},
            {"id":"model","control":{"type":"future","options":[{"description":"opaque"}]}},
            {"id":"vendor/model","control":{"type":"select","options":[{"description":"custom"}]}}
        ]
    }));
    let mut expected = h.state.clone().unwrap();
    let config = &mut expected["config"];
    config.as_object_mut().unwrap().remove("display_text");
    config["model_options"][0]
        .as_object_mut()
        .unwrap()
        .remove("description");
    config["session_settings"][0]["control"]["options"][0]
        .as_object_mut()
        .unwrap()
        .remove("description");
    let legacy = popup::render(&h, true);
    h.features.insert(GROUPED_PICKER.into());
    let grouped = popup::render(&h, true);
    let project = Model::project_session_state().unwrap();
    project(h.state.as_mut().unwrap());
    project(h.state.as_mut().unwrap());
    assert_eq!(h.state.as_ref(), Some(&expected));
    assert_eq!(popup::render(&h, true), grouped);
    h.features.remove(GROUPED_PICKER);
    assert_eq!(popup::render(&h, true), legacy);
}

#[test]
fn catalog_yields_one_visible_offer_per_provider_and_model() {
    let mut host = host(json!({"model_options": [
        {"provider":"p", "name":"a", "label":"hidden first", "hidden":true},
        {"provider":"p", "name":"a", "label":"first visible"},
        {"provider":"p", "name":"b", "label":"B"},
        {"provider":"p", "name":"a", "label":"later"},
        {"provider":"q", "name":"a", "label":"same name, other provider"}
    ]}));
    host.features.insert(GROUPED_PICKER.into());
    for (selected, first_label) in [
        (None, "first visible"),
        (
            Some(settings::SelectedModel {
                provider: Some("p"),
                name: "a",
            }),
            "hidden first",
        ),
    ] {
        let rows: Vec<_> = settings::grouped_routes((&host).into(), selected.as_ref())
            .unwrap()
            .map(|(provider, route)| (provider, route.name, route.label()))
            .collect();
        assert_eq!(
            rows,
            [
                ("p", "a", first_label),
                ("p", "b", "B"),
                ("q", "a", "same name, other provider")
            ]
        );
    }
}

#[test]
fn badge_presence_respects_the_first_effort_select_and_pending_switch() {
    let effort = |values: &[&str]| select("reasoning_effort", "_default", values);
    let other = select("custom", "", &[]);
    let model = select("model", "", &[]);
    for (rows, visible, pending_visible) in [
        (
            vec![effort(&["_default"]), effort(&["effort:high"])],
            false,
            false,
        ),
        (vec![effort(&[""]), effort(&["_default"])], true, false),
        (vec![effort(&["_default"]), other], true, true),
        (vec![model], true, true),
    ] {
        let mut host = host(json!({"session_settings": rows}));
        assert_eq!(
            settings::has_badge_source(&settings::model_selection(&host)),
            visible
        );
        host.set_session("model", Value::Null).unwrap();
        assert_eq!(
            settings::has_badge_source(&settings::model_selection(&host)),
            pending_visible
        );
    }
}

fn select(id: &str, value: &str, options: &[&str]) -> Value {
    let options: Vec<Value> = options
        .iter()
        .map(|option| json!({"value": option, "name": option.replace("effort:", "")}))
        .collect();
    json!({"id": id, "name": id, "control": {"type": "select", "value": value, "options": options}})
}

#[test]
fn legacy_picker_does_not_treat_the_display_placeholder_as_a_model_id() {
    let mut config = json!({"session_settings": [{
        "id": "model", "control": {"type": "select", "options": [
            {"value": "Model", "name": "Literal Model"},
            {"value": null, "name": "Null option"},
            {"value": "", "name": "Empty option"},
            {"value": "other", "name": "Other"}
        ]}
    }]});
    for (name, expected) in [
        (None, None),
        (Some(""), None),
        (Some("Model"), Some(0)),
        (Some("other"), Some(3)),
    ] {
        config["model"] = json!({"name": name});
        let root = popup::render(&host(config.clone()), false);
        let picker = &root["children"][0];
        assert_eq!(picker["type"], "picker");
        let options = picker.list("options");
        assert_eq!(options.len(), 4);
        for (index, option) in options.iter().enumerate() {
            assert_eq!(
                option["selected"],
                Some(index) == expected,
                "{name:?} at row {index}"
            );
        }
    }
}

#[test]
fn an_absent_route_is_not_a_present_catalog_entry_with_no_declared_efforts() {
    let host = host(json!({"model_options":[
        {"provider":"p","name":"shared"},
        {"provider":"q","name":"shared","default_reasoning_effort":"high"},
        {"provider":"p","name":"shared","default_reasoning_effort":"low"}
    ]}));
    let row = |provider| {
        settings::catalog_efforts(
            &host,
            &settings::SelectedModel {
                provider,
                name: "shared",
            },
        )
    };
    assert!(row(None).is_none());
    assert!(row(Some("other")).is_none());
    assert_eq!(row(Some("p")).unwrap().default(), None);
    assert_eq!(row(Some("q")).unwrap().default(), Some("high"));
}

#[test]
fn a_visible_stepper_needs_two_ids_and_preserves_the_action_order() {
    for (offers, expected) in [
        (vec!["_default"], None),
        (vec!["a", "a"], None),
        (
            vec!["a", "_default", "a", "b", "a", "c", "b"],
            Some(vec!["a", "b", "c"]),
        ),
        (vec!["", "b", ""], Some(vec!["", "b"])),
    ] {
        let host =
            host(json!({"session_settings":[select("reasoning_effort","_default",&offers)]}));
        let selection = settings::model_selection(&host);
        let visible = settings::adjustable_stepper(&selection).map(|build| {
            (0..build().0.len())
                .map(|i| {
                    settings::effort_choice(&host, &json!(i))
                        .unwrap()
                        .as_str()
                        .unwrap()
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(visible, expected);
    }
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

#[test]
fn old_provider_fallback_does_not_shadow_same_named_model() {
    let mut h = fixture("_default");
    h.set_session(
        "reasoning_effort",
        json!({"model":{"provider":"fixture","model":"astra"},"if_unset":"effort:low"}),
    )
    .unwrap();
    assert_eq!(steps(&popup::render(&h, false))["selected"], 0);
    let config = &mut h.state.as_mut().unwrap()["config"];
    config["model"]["provider"] = json!("other");
    config["session_settings"][1]["control"]["value"] = json!("effort:high");
    assert_eq!(steps(&popup::render(&h, false))["selected"], 1);
    assert_eq!(badge(&h).0.str("text"), "astra · high");
    assert!(h.pending_setting("reasoning_effort").is_some());
}

#[test]
fn pending_foreign_model_does_not_own_bare_legacy_choices() {
    let mut h = fixture("effort:high");
    h.set_session("model", json!({"provider":"other","model":"astra"}))
        .unwrap();
    let root = popup::render(&h, true);
    let row = &root["children"][0]["options"][0];
    assert_eq!(row["selected"], false);
    assert_eq!(row["value"], json!({"provider":"fixture","model":"astra"}));
    Model::default()
        .action(&mut h, "v", "model", &row["value"])
        .unwrap();
    assert_eq!(h.pending_setting("model"), Some(&row["value"]));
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
        model
            .views
            .get_mut(view)
            .unwrap()
            .edit_preview("model", &json!(name));
    }

    fn label(model: &mut Model, view: &str) -> String {
        let (sample, _) = model.view(view).preview(true);
        selected_badge(settings::model_selection(sample))
            .0
            .str("text")
            .to_owned()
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

    let high = {
        let (_, mut choices) = settings::efforts((&host).into()).unwrap();
        choices.position(|(id, _)| id == "effort:high").unwrap()
    };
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
        Model::project_session_state().unwrap()(state);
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
    assert_eq!(badge(&host).1[0], "Часть моделей недоступна");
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
fn duplicate_model_select_does_not_mix_value_and_advertised_options() {
    let mut host = Host::default();
    host.state = Some(json!({"config":{
        "model":{"provider":"p","name":"old"},
        "session_settings":[
            {"id":"model","control":{"type":"text","value":"z"}},
            {"id":"model","control":{"type":"select","value":"a","options":[{"value":"b"}]}},
            {"id":"model","control":{"type":"select","value":"b","options":[{"value":"z"}]}}
        ]
    }}));
    let click = |s: &str| json!({"provider":"p","model":s,"metadata":1});
    assert!(settings::changed_model_value(&host, &click("a")).is_none());
    assert_eq!(
        settings::changed_model_value(&host, &click("b")),
        Some(&click("b"))
    );
    assert_eq!(
        settings::changed_model_value(&host, &click("z")),
        Some(&click("z"))
    );
}

#[test]
fn extra_select_keeps_each_controls_own_caption_and_options() {
    let mut h = host(json!({"session_settings": [
        {"id":"x","name":"first","control":{"type":"select","value":1,"options":[{"name":"A","value":1}]}},
        {"id":"x","name":"second","control":{"type":"select","value":2,"options":[
            {"name":"B","value":2},{"name":"Unset","value":null}
        ]}}
    ]}));
    let rows = |host: &Host| settings::extra_rows(host).unwrap().collect::<Vec<_>>();
    let first = rows(&h);
    assert_eq!(first.len(), 2);
    assert_eq!(first[0]["id"], "x");
    assert_eq!(first[1]["action"], "setting:x");
    assert_eq!(first[0]["label"], "first");
    assert_eq!(first[1]["label"], "second");
    assert_eq!(
        first[0]["options"],
        json!([{"label":"A","value":1,"selected":true}])
    );
    assert_eq!(
        first[1]["options"],
        json!([{"label":"B","value":2,"selected":false},{"label":"Unset","value":null,"selected":false}])
    );
    h.set_session("x", Value::Null).unwrap();
    let pending = rows(&h);
    assert_eq!(pending[0]["options"][0]["selected"], false);
    assert_eq!(pending[1]["options"][0]["selected"], false);
    assert_eq!(pending[1]["options"][1]["selected"], true);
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
    let (_, choices) = settings::efforts((&host).into()).unwrap();
    let efforts: Vec<_> = choices.collect();
    assert_eq!(efforts.len(), 2);
    let model = settings::model_selection(&host);
    let build = settings::adjustable_stepper(&model).unwrap();
    assert_eq!(build().1, settings::EffortSelection::Selected(1));
}

#[test]
fn model_list_opens_and_closes() {
    let mut host = fixture("effort:low");
    let mut model = Model::default();
    model
        .action(&mut host, "popup", "models", &Value::Null)
        .unwrap();
    let root = popup::render(&host, model.models_open("popup"));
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
    assert!(!model.models_open("popup"));
    model
        .action(&mut host, "popup", "models", &Value::Null)
        .unwrap();
    model
        .action(&mut host, "popup", "model", &json!("nova"))
        .unwrap();
    assert!(!model.models_open("popup"));
    assert_eq!(
        settings::model_selection(&host)
            .current
            .map(|model| model.name),
        Some("nova")
    );
}

#[test]
fn session_notification_does_not_close_another_views_picker() {
    let mut host = fixture("effort:low");
    let mut model = Model::default();
    for view in ["staying", "moving"] {
        model
            .action(&mut host, view, "models", &Value::Null)
            .unwrap();
    }
    // SDK closes only the moving view at a real rebind, before forwarding the event.
    model.closed(&mut host, "moving");
    model.event(&mut host, "session_opened");
    assert!(model.models_open("staying"));
    assert!(!model.models_open("moving"));
}

#[test]
fn reopened_picker_starts_at_the_summary_without_resetting_other_views() {
    let mut host = fixture("effort:low");
    let mut model = Model::default();
    for view in ["popup@1", "preview@2"] {
        model
            .action(&mut host, view, "models", &Value::Null)
            .unwrap();
        assert!(model.models_open(view));
    }
    model.closed(&mut host, "popup@1");
    assert!(!model.models_open("popup@1"));
    let root = popup::render(&host, model.models_open("popup@3"));
    assert_eq!(root["transition"], "summary");
    assert!(model.models_open("preview@2"));
}

#[test]
fn an_unaddressed_select_is_not_the_explicit_empty_setting() {
    let mut h = host(json!({"session_settings":[
        {"name":"Missing","control":{"type":"select","value":"phantom"}},
        {"id":17,"name":"Numeric","control":{"type":"select","value":"number"}}
    ]}));
    let mut model = Model::default();
    assert!(badge(&h).2);
    assert_eq!(popup::render(&h, false)["transition"], "models");
    model
        .action(&mut h, "v", "setting:", &json!("ignored"))
        .unwrap();
    assert!(h.pending_setting("").is_none());

    h.state.as_mut().unwrap()["config"]["session_settings"]
        .as_array_mut()
        .unwrap()
        .push(select("", "real", &["real", "next"]));
    assert!(!badge(&h).2);
    let tree = popup::render(&h, false);
    let mut controls = tree
        .list("children")
        .iter()
        .filter(|r| r.str("action") == "setting:");
    let control = controls.next().unwrap();
    assert_eq!(control["options"][0]["selected"], true);
    assert!(controls.next().is_none());
    model
        .action(&mut h, "v", "setting:", &json!("next"))
        .unwrap();
    assert_eq!(h.pending_setting(""), Some(&json!("next")));
}

#[test]
fn legacy_model_choices_belong_to_the_confirmed_provider_not_first_catalog_hit() {
    let mut h = host(json!({
        "model":{"provider":"second","name":"current"},
        "model_options":[
            {"provider":"first","name":"shared"},
            {"provider":"second","name":"shared"},
            {"provider":"third","name":"unrelated"}
        ],
        "session_settings":[select("model","current",&["current","shared"])]
    }));
    let tree = popup::render(&h, true);
    let menu = &tree.at("children")[0];
    assert_eq!(menu["title"], "Model · second");
    assert_eq!(menu["options"][1]["label"], "shared");
    let mut ext = Model::default();
    ext.action(&mut h, "v", "model", &menu["options"][1]["value"])
        .unwrap();
    assert_eq!(h.pending_setting("model"), Some(&json!("shared")));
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
fn grouped_picker_keeps_distinct_provider_ids_when_friendly_names_collide() {
    let mut host = host(json!({"model":{"provider":"openai_codex","name":"shared"},
    "model_options":[
        {"provider":"openai_codex","name":"shared"},
        {"provider":"ChatGPT","name":"shared"},
        {"provider":"opencode","name":"shared"},
        {"provider":"OpenCode","name":"shared","hidden":true}
    ]}));
    host.features.insert(GROUPED_PICKER.into());
    let menu = popup::render(&host, true);
    let rows = menu["children"][0].list("options");
    let groups: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.str("group"),
                row.at("value").str("provider"),
                row.bool("selected"),
            )
        })
        .collect();
    assert_eq!(
        groups,
        [
            ("ChatGPT", "ChatGPT", false),
            ("openai_codex", "openai_codex", true),
            ("OpenCode", "opencode", false),
        ]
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
fn grouped_picker_keeps_the_current_provider_even_for_advertised_bare_values() {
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
    assert_eq!(
        host.setting_value("model"),
        Some(json!({"provider":"fixture", "model":"nova"}))
    );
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
    let model = settings::model_selection(&host);
    let build = settings::adjustable_stepper(&model).unwrap();
    assert_eq!(build().1, settings::EffortSelection::Selected(1));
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
    assert!(settings::efforts((&host).into()).is_none());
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
    let selection = settings::model_selection(&host);
    let selected = selection.current.as_ref().unwrap();
    let name = host.setting_value_ref("model").unwrap().as_str().unwrap();
    assert!(std::ptr::eq(selected.name, name));
    assert!(std::ptr::eq(
        selected.provider.unwrap(),
        confirmed.str("provider")
    ));
    let text = badge_label(Some(selected.name), selection.badge_effort());
    assert!(matches!(text, Cow::Borrowed(label) if std::ptr::eq(label, name)));

    host.set_session("model", json!({"provider":"second","model":"Юникод 🧪"}))
        .unwrap();
    let pending = host.pending_setting("model").unwrap();
    let selection = settings::model_selection(&host);
    let selected = selection.current.as_ref().unwrap();
    assert!(std::ptr::eq(selected.name, pending.str("model")));
    assert!(std::ptr::eq(
        selected.provider.unwrap(),
        pending.str("provider")
    ));
    let text = badge_label(Some(selected.name), selection.badge_effort());
    assert!(matches!(text, Cow::Borrowed(label) if std::ptr::eq(label, pending.str("model"))));
}

#[test]
fn pending_without_a_name_shadows_the_saved_select_but_not_the_confirmed_route() {
    let mut host = host(json!({
        "model": {"name":"confirmed","provider":"p"},
        "session_settings": [select("model","saved",&["saved"])]
    }));
    let selection = settings::model_selection(&host);
    assert!(!selection.pending());
    assert_eq!(selection.current.unwrap().name, "saved");
    for pending in [Value::Null, json!({}), json!(42)] {
        host.set_session("model", pending).unwrap();
        let selection = settings::model_selection(&host);
        assert!(selection.pending());
        assert_eq!(selection.current.unwrap().name, "confirmed");
    }
    host.state.as_mut().unwrap()["config"]["model"] = Value::Null;
    let selection = settings::model_selection(&host);
    assert!(selection.pending());
    assert!(selection.current.is_none());
}

#[test]
fn extra_rows_keep_visible_selects_and_efforts_borrow_only_first_unique_rows() {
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
    let (_, choices) = settings::efforts((&host).into()).unwrap();
    let efforts: Vec<_> = choices.collect();
    let options = raw[0].at("control").list("options");
    assert_eq!(efforts.len(), 2);
    assert!(std::ptr::eq(efforts[0].1, &options[1]));
    assert!(std::ptr::eq(efforts[1].1, &options[4]));
    let extra: Vec<_> = settings::extra_rows(&host).unwrap().collect();
    assert_eq!(extra.len(), 2);
    assert_eq!(extra[0]["id"], "style");
    assert_eq!(extra[1]["id"], "tone");
    assert!(extra.iter().all(|row| row["options"] == json!([])));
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
    assert!(model.models_open("moving"));
    model
        .render(&mut host, "moving", Surface::Popup, None)
        .unwrap();
    assert!(!model.views.contains_key("moving"));

    model
        .action(&mut host, "moving", "models", &Value::Null)
        .unwrap();
    model
        .render(&mut host, "moving", Surface::Preview, None)
        .unwrap();
    let moving = &model.views["moving"];
    assert!(moving.is_preview() && !moving.models_open);
    let sibling = &model.views["sibling"];
    assert!(sibling.is_preview() && sibling.models_open);
    assert_eq!(host.state, live_config);
}

#[test]
fn busy_provider_change_waits_for_idle_keeps_last_route_and_can_be_cancelled() {
    let mut h = fixture("_default");
    h.state.as_mut().unwrap()["connected"] = true.into();
    h.state.as_mut().unwrap()["model_run_active"] = true.into();
    let mut model = Model::default();
    let pick = |m: &mut Model, h: &mut Host, provider: &str, name: &str| {
        m.action(
            h,
            "popup",
            "model",
            &json!({"provider":provider,"model":name}),
        )
        .unwrap()
    };
    pick(&mut model, &mut h, "custom", "astra");
    assert!(model.queued.is_some());
    pick(&mut model, &mut h, "fixture", "astra");
    assert!(model.queued.is_none());
    pick(&mut model, &mut h, "custom", "sol");
    pick(&mut model, &mut h, "custom", "luna");
    model.closed(&mut h, "popup");
    model.submit_queued(&mut h).unwrap();
    assert!(h.pending_setting("model").is_none());
    let selection = settings::selection_with_queue(&h, model.queued.as_ref());
    assert_eq!(selected_badge(selection).0["text"], "→ luna");
    h.state.as_mut().unwrap()["model_run_active"] = false.into();
    model.submit_queued(&mut h).unwrap();
    assert_eq!(
        h.pending_setting("model"),
        Some(&json!({"provider":"custom","model":"luna"}))
    );
    assert!(model.queued.is_none());
}

#[test]
fn speed_buttons_use_wire_labels_and_session_keys_at_the_end_of_the_model_header() {
    let id = "model/subscription/service_tier";
    let mut h = host(
        json!({"profile":"default","model":{"provider":"subscription","name":"astra"},
        "session_settings":[select("model", "astra", &["astra","other"]), select(id, "_default", &["_default", "fast"])]}),
    );
    h.features.insert("widgets.controls.v1".into());
    let options =
        &mut h.state.as_mut().unwrap()["config"]["session_settings"][1]["control"]["options"];
    options[0]["name"] = json!("default");
    options[1]["name"] = json!("priority");
    let root = popup::render(&h, false);
    assert_eq!(root.list("children").len(), 1);
    let row = &root["children"][0];
    assert_eq!(row["type"], "bar");
    assert_eq!(row["children"][0]["action"], "models");
    assert!(row["children"][0].get("hint").is_none());
    assert_eq!(row["children"][1]["type"], "spacer");
    assert_eq!(row["children"][2]["label"], "default");
    assert_eq!(row["children"][2]["value"], "_default");
    assert_eq!(row["children"][2]["selected"], true);
    let fast = &row["children"][3];
    assert_eq!(fast["label"], "priority");
    assert_eq!(fast["selected"], false);
    assert_eq!(fast["action"], format!("setting:{id}"));
    assert_eq!(fast["value"], "fast");
    assert!(badge(&h).1.iter().all(|line| !line.contains("Профиль")));
    assert!(settings::can_change_extra(&h, id, &json!("fast")));
    assert!(!settings::can_change_extra(&h, id, &json!("flex")));
    assert!(!settings::can_change_extra(&h, id, &json!("_default")));
    h.set_session(id, json!("fast")).unwrap();
    let busy = popup::render(&h, false);
    assert_eq!(busy["children"][0]["children"][2]["disabled"], true);
    assert!(!settings::can_change_extra(&h, id, &json!("_default")));
    let mut h = host(
        json!({"session_settings":[select(id,"fast", &["_default","fast","flex"]), select("style","short", &["short","long"])]}),
    );
    h.state.as_mut().unwrap()["config"]["session_settings"][0]["control"]["options"][0]["name"] =
        json!("auto");
    let root = popup::render(&h, false);
    assert_eq!(root["children"][0]["direction"], "row");
    let options = &root["children"][0]["children"];
    assert_eq!(options[1]["value"], "_default");
    assert_eq!(options[1]["label"], "auto");
    assert_eq!(options[2]["selected"], true);
    assert_eq!(options[3]["value"], "flex");
    assert_eq!(root["children"][1]["id"], "style");
    assert!(settings::can_change_extra(&h, id, &json!("_default")));
}

#[test]
fn explicit_standard_stays_distinct_from_the_connection_default_and_does_not_leak_on_switch() {
    let id = "model/subscription/service_tier";
    let mut h = host(
        json!({"model":{"provider":"subscription","name":"astra"},"session_settings":[select(id, "_default", &["_default", "default", "fast", "ultrafast"])]}),
    );
    let root = popup::render(&h, false);
    let speed = &root["children"][0]["children"][1];
    assert_eq!(speed["label"], "default");
    assert_eq!(speed["options"][0]["label"], "default ↩");
    assert_eq!(speed["options"][1]["value"], "default");
    h.set_session("model", json!("other")).unwrap();
    assert!(
        !popup::render(&h, false)
            .to_string()
            .contains("service_tier")
    );
    assert!(settings::extra_rows(&host(json!({}))).is_none());
}
