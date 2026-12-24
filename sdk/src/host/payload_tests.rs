use super::*;

#[derive(Default)]
struct Observe {
    observations: Vec<Value>,
}

impl Observe {
    fn record(&mut self, host: &Host, callback: &str) {
        self.observations.push(json!({
            "callback":callback, "session":host.session, "state":host.state,
            "entries":host.entries, "awaiting":host.awaiting_snapshot,
            "epochs":[host.session_event_epoch(), host.session_snapshot_epoch()],
            "mounted_snapshot":host.mounted_snapshot_epoch()
        }));
    }
}

impl Extension for Observe {
    fn render(&mut self, host: &mut Host, _: &str, _: Surface, _: Option<&str>) -> Result {
        self.record(host, "render");
        Ok(())
    }

    fn session_changed(&mut self, host: &mut Host) {
        self.record(host, "session_changed");
    }

    fn closed(&mut self, host: &mut Host, _: &str) {
        self.record(host, "closed");
    }
}

fn snapshot(session: &str, state: Value, entries: Value) -> Value {
    let mut message = json!({"type":"session_snapshot", "context":"fixture",
        "session_dir":session, "state":null, "entries":null});
    message["state"] = state;
    message["entries"] = entries;
    message
}

#[test]
fn projection_applies_to_unmounted_snapshots_silent_updates_and_config_replacements() {
    let mut host = Host {
        project_session_state: Some(|state| {
            if let Some(map) = state.as_object_mut() {
                map.retain(|k, _| k == "config");
                if let Some(config) = map.get_mut("config").and_then(Value::as_object_mut) {
                    config.retain(|k, _| k == "keep");
                }
            }
        }),
        session_state_render_key: Some(|s| s.at("config").at("keep")),
        ..Host::default()
    };
    let mut extension = Observe::default();
    host.handle(
        &mut extension,
        snapshot(
            "/one",
            json!({"config":{"keep":1,"ignored":"catalogue"},"other":"huge"}),
            json!([{"role":"user"}]),
        ),
    )
    .unwrap();
    assert_eq!(host.state, Some(json!({"config":{"keep":1}})));
    assert_eq!(host.entries.len(), 1);
    host.handle(&mut extension, json!({"type":"render","context":"fixture","session_dir":"/one","view":"one","surface":"page"})).unwrap();
    let previously = extension.observations.len();
    host.handle(
        &mut extension,
        json!({"type":"session_update","context":"fixture","session_dir":"/one","update":{
        "type":"state","state":{"config":{"keep":1,"ignored":"updated"},"extra":true}}}),
    )
    .unwrap();
    assert_eq!(extension.observations.len(), previously);
    assert_eq!(host.state, Some(json!({"config":{"keep":1}})));
    host.handle(
        &mut extension,
        json!({"type":"command_result","context":"fixture","session_dir":"/one",
        "id":"fixture","config":{"keep":2,"ignored":"updated again"}}),
    )
    .unwrap();
    assert_eq!(host.state, Some(json!({"config":{"keep":2}})));
    assert!(extension.observations.len() > previously);
}

#[test]
fn document_routes_move_owned_fields_and_keep_optional_text_semantics() {
    let (mut host, mut extension) = (Host::default(), Observe::default());
    let render = json!({"type":"render","surface":"document","context":"fixture",
        "view":"doc","session_dir":"/one","argument":"src/файл.rs"});
    let session = render.str("session_dir").as_ptr();
    let argument = render.str("argument").as_ptr();
    host.handle(&mut extension, render).unwrap();
    assert_eq!(host.session.as_deref().unwrap().as_ptr(), session);
    assert_eq!(host.argument("doc").unwrap().as_ptr(), argument);

    for value in [json!(""), json!(null), json!(false), json!(["text"])] {
        let mut frame = json!({"argument":value});
        let expected = frame.opt_str("argument").map(str::to_owned);
        assert_eq!(take_text(&mut frame, "argument"), expected);
    }
    assert_eq!(take_text(&mut json!({}), "argument"), None);
}

#[test]
fn snapshot_moves_state_and_the_original_entry_allocation() {
    let (mut host, mut extension) = (Host::default(), Observe::default());
    let message = snapshot(
        "/one",
        json!({"nested":["owned state 🦀"]}),
        json!([{"text":"first owned entry"}, {"text":"second owned entry"}]),
    );
    let state_array = message["state"]["nested"].as_array().unwrap().as_ptr();
    let state_text = message["state"]["nested"][0].as_str().unwrap().as_ptr();
    let entries = message["entries"].as_array().unwrap().as_ptr();
    let entry_text = message["entries"][0]["text"].as_str().unwrap().as_ptr();
    host.handle(&mut extension, message).unwrap();
    let state = host.state.as_ref().unwrap();
    assert_eq!(state["nested"].as_array().unwrap().as_ptr(), state_array);
    assert_eq!(state["nested"][0].as_str().unwrap().as_ptr(), state_text);
    assert_eq!(host.entries.as_ptr(), entries);
    assert_eq!(
        host.entries[0]["text"].as_str().unwrap().as_ptr(),
        entry_text
    );
    assert_eq!(host.entries.len(), 2);
    assert_eq!(
        (host.session_event_epoch(), host.session_snapshot_epoch()),
        (1, 1)
    );
}

#[test]
fn state_updates_and_entry_splices_move_nested_payloads_and_keep_range_rules() {
    let (mut host, mut extension) = (Host::default(), Observe::default());
    host.handle(
        &mut extension,
        snapshot(
            "/one",
            json!({}),
            json!([{"text":"keep"}, {"text":"remove"}, {"text":"tail"}]),
        ),
    )
    .unwrap();
    let keep = host.entries[0]["text"].as_str().unwrap().as_ptr();
    let tail = host.entries[2]["text"].as_str().unwrap().as_ptr();
    let message = json!({"type":"session_update", "context":"fixture", "session_dir":"/one",
        "update":{"type":"state", "state":{"nested":["new owned state 🦀"]}}});
    let nested = message["update"]["state"]["nested"]
        .as_array()
        .unwrap()
        .as_ptr();
    let text = message["update"]["state"]["nested"][0]
        .as_str()
        .unwrap()
        .as_ptr();
    host.handle(&mut extension, message).unwrap();
    let state = host.state.as_ref().unwrap();
    assert_eq!(state["nested"].as_array().unwrap().as_ptr(), nested);
    assert_eq!(state["nested"][0].as_str().unwrap().as_ptr(), text);
    let message = json!({"type":"session_update", "context":"fixture", "session_dir":"/one",
        "update":{"type":"entries", "start":1, "removed":1,
            "entries":[{"text":"inserted owned value", "nested":["owned array"]}]}});
    let inserted = message["update"]["entries"][0]["text"]
        .as_str()
        .unwrap()
        .as_ptr();
    let inserted_array = message["update"]["entries"][0]["nested"]
        .as_array()
        .unwrap()
        .as_ptr();
    host.handle(&mut extension, message).unwrap();
    assert_eq!(host.entries[0]["text"].as_str().unwrap().as_ptr(), keep);
    assert_eq!(host.entries[1]["text"].as_str().unwrap().as_ptr(), inserted);
    assert_eq!(
        host.entries[1]["nested"].as_array().unwrap().as_ptr(),
        inserted_array
    );
    assert_eq!(host.entries[2]["text"].as_str().unwrap().as_ptr(), tail);
    // Out-of-range start appends; missing start removes from zero. Both
    // ranges clamp to the retained history, as before the move optimization.
    for update in [
        json!({"type":"entries", "start":99, "removed":99, "entries":["appended"]}),
        json!({"type":"entries", "removed":99, "entries":["replacement"]}),
    ] {
        host.handle(
            &mut extension,
            json!({"type":"session_update", "context":"fixture",
            "session_dir":"/one", "update":update}),
        )
        .unwrap();
    }
    assert_eq!(host.entries, [json!("replacement")]);
    assert_eq!(
        (host.session_event_epoch(), host.session_snapshot_epoch()),
        (5, 1)
    );
}

#[test]
fn entry_projection_visits_only_the_new_rows_even_before_a_view_mounts() {
    let mut host = Host {
        project_session_entries: Some(|entries| {
            for entry in entries {
                let visits = entry["visits"].as_u64().unwrap_or_default();
                entry["visits"] = (visits + 1).into();
            }
        }),
        ..Host::default()
    };
    let mut extension = Observe::default();
    host.handle(
        &mut extension,
        snapshot(
            "/one",
            Value::Null,
            json!([{"row":"first"},{"row":"old"},{"row":"last"}]),
        ),
    )
    .unwrap();
    host.handle(
        &mut extension,
        json!({"type":"session_update", "context":"fixture", "session_dir":"/one",
               "update":{"type":"entries", "start":1, "removed":1,
                         "entries":[{"row":"a"}, {"row":"b"}]}}),
    )
    .unwrap();
    let expected = json!([
        {"row":"first","visits":1}, {"row":"a","visits":1},
        {"row":"b","visits":1}, {"row":"last","visits":1}
    ]);
    assert_eq!(host.entries, expected.as_array().unwrap().as_slice());
    // A later view and repeat render see that same already projected slice.
    for _ in 0..2 {
        host.handle(
            &mut extension,
            json!({"type":"render", "context":"fixture",
            "session_dir":"/one", "view":"view", "surface":"popup"}),
        )
        .unwrap();
        assert_eq!(extension.observations.last().unwrap()["entries"], expected);
    }
}

#[test]
fn replacing_all_entries_detaches_the_large_window_but_a_partial_update_keeps_its_rows() {
    let (mut host, mut extension) = (Host::default(), Observe::default());
    host.handle(&mut extension, snapshot("/one", Value::Null, json!([null])))
        .unwrap();
    host.entries.reserve(50_000);
    let update = json!({"type":"session_update", "context":"fixture", "session_dir":"/one",
        "update":{"type":"entries", "start":0, "removed":50_001,
                  "entries":[{"text":"replacement"}]}});
    let replacement = update["update"]["entries"].as_array().unwrap();
    let (data, capacity) = (replacement.as_ptr(), replacement.capacity());
    host.handle(&mut extension, update).unwrap();
    assert_eq!(host.entries.as_ptr(), data);
    assert_eq!(host.entries.capacity(), capacity);
    assert_eq!(host.entries[0]["text"], "replacement");
    host.handle(
        &mut extension,
        json!({"type":"session_update", "context":"fixture",
        "session_dir":"/one", "update":{"type":"entries", "removed":1}}),
    )
    .unwrap();
    assert!(host.entries.is_empty());
    assert_eq!(host.entries.capacity(), 0);
}

#[test]
fn partial_collapse_releases_spare_slots_without_shrinking_each_edit() {
    let (mut host, mut extension) = (Host::default(), Observe::default());
    let mut entries = vec![Value::Null; 4096];
    entries[0] = json!("prefix");
    entries[4095] = json!("suffix");
    host.handle(
        &mut extension,
        snapshot("/one", Value::Null, Value::Array(entries)),
    )
    .unwrap();
    let change = |removed| {
        json!({"type":"session_update", "context":"fixture", "session_dir":"/one",
        "update":{"type":"entries", "start":1, "removed":removed, "entries":["middle"]}})
    };
    let capacity = host.entries.capacity();
    host.handle(&mut extension, change(2)).unwrap();
    assert_eq!(host.entries.capacity(), capacity);
    host.handle(&mut extension, change(4093)).unwrap();
    assert_eq!(
        host.entries,
        vec![json!("prefix"), json!("middle"), json!("suffix")]
    );
    assert!(host.entries.capacity() < capacity);
    let slots = host.entries.as_ptr();
    host.handle(&mut extension, change(0)).unwrap();
    assert_eq!(host.entries.as_ptr(), slots);
}

#[test]
fn gradual_history_contraction_releases_the_old_window_high_water_mark() {
    let (mut host, mut extension) = (Host::default(), Observe::default());
    let entries = (0..32_768).map(|row| json!(row)).collect();
    host.handle(
        &mut extension,
        snapshot("/one", Value::Null, Value::Array(entries)),
    )
    .unwrap();
    let initial = host.entries.capacity();
    let tail_edit = |start, removed, entries: Vec<Value>| {
        json!({"type":"session_update", "context":"fixture", "session_dir":"/one",
            "update":{"type":"entries","start":start,"removed":removed,"entries":entries}})
    };
    for step in 1..=6 {
        let remaining = 32_768 - step * 4096;
        host.handle(&mut extension, tail_edit(remaining, 4096, vec![]))
            .unwrap();
        assert_eq!(host.entries.len(), remaining);
        if step < 6 {
            assert_eq!(host.entries.capacity(), initial);
        }
    }
    assert_eq!(host.entries[0], json!(0));
    assert_eq!(host.entries[8191], json!(8191));
    let slots = host.entries.capacity();
    assert!(slots <= 16_384, "old slots retained: {slots}");
    let head = host.entries.as_ptr();
    host.handle(&mut extension, tail_edit(8192, 0, vec![json!(8192)]))
        .unwrap();
    assert_eq!(host.entries.as_ptr(), head);
    assert_eq!(host.entries.capacity(), slots);
    assert_eq!(host.entries[8192], json!(8192));
}

#[test]
fn missing_and_mistyped_projections_keep_permissive_input_semantics() {
    let (mut host, mut extension) = (Host::default(), Observe::default());
    for state in [
        Value::Null,
        json!(false),
        json!(13),
        json!("state"),
        json!([1]),
    ] {
        for entries in [
            Value::Null,
            json!(false),
            json!(1),
            json!("entries"),
            json!({}),
        ] {
            host.handle(&mut extension, snapshot("/one", state.clone(), entries))
                .unwrap();
            assert_eq!(host.state, Some(state.clone()));
            assert!(host.entries.is_empty());
            host.handle(
                &mut extension,
                json!({"type":"session_update", "context":"fixture",
                "session_dir":"/one", "update":{"type":"state", "state":state}}),
            )
            .unwrap();
            assert_eq!(host.state, Some(state.clone()));
        }
    }
    host.handle(
        &mut extension,
        json!({"type":"session_snapshot", "context":"fixture",
        "session_dir":"/one"}),
    )
    .unwrap();
    assert_eq!(host.state, Some(Value::Null));
    assert!(host.entries.is_empty());
    for update in [
        json!({"type":"state"}),
        json!({"type":"entries", "removed":99}),
        json!({"type":"entries", "removed":99, "entries":false}),
        Value::Null,
        json!("unknown update"),
    ] {
        host.entries = vec![json!("old")];
        host.handle(
            &mut extension,
            json!({"type":"session_update", "context":"fixture",
            "session_dir":"/one", "update":update}),
        )
        .unwrap();
        assert_eq!(host.state, Some(Value::Null));
        if update["type"] == "entries" {
            assert!(host.entries.is_empty());
        } else {
            assert_eq!(host.entries, [json!("old")]);
        }
    }
}

#[test]
fn stale_updates_do_not_touch_owned_state_epochs_or_render_callbacks() {
    let (mut host, mut extension) = (Host::default(), Observe::default());
    host.handle(
        &mut extension,
        snapshot("/one", json!(["kept state"]), json!(["kept entry"])),
    )
    .unwrap();
    host.handle(
        &mut extension,
        json!({"type":"render", "context":"fixture",
        "session_dir":"/one", "view":"page", "surface":"page"}),
    )
    .unwrap();
    extension.observations.clear();
    let state = host.state.as_ref().unwrap()[0].as_str().unwrap().as_ptr();
    let entries = host.entries.as_ptr();
    for update in [
        json!({"type":"state", "state":false}),
        json!({"type":"entries", "removed":99, "entries":["stale"]}),
    ] {
        host.handle(
            &mut extension,
            json!({"type":"session_update", "context":"fixture",
            "session_dir":"/old", "update":update}),
        )
        .unwrap();
    }
    assert_eq!(
        host.state.as_ref().unwrap()[0].as_str().unwrap().as_ptr(),
        state
    );
    assert_eq!(host.entries.as_ptr(), entries);
    assert_eq!(
        (host.session_event_epoch(), host.session_snapshot_epoch()),
        (1, 1)
    );
    assert!(extension.observations.is_empty());
}

#[test]
fn snapshot_switch_callbacks_see_old_then_empty_then_new_projection() {
    let (mut host, mut extension) = (Host::default(), Observe::default());
    host.handle(
        &mut extension,
        snapshot("/one", json!("old state"), json!(["old entry"])),
    )
    .unwrap();
    host.handle(
        &mut extension,
        json!({"type":"render", "context":"fixture",
        "session_dir":"/one", "view":"page", "surface":"page"}),
    )
    .unwrap();
    extension.observations.clear();
    host.handle(
        &mut extension,
        snapshot("/two", json!("new state"), json!(["new entry"])),
    )
    .unwrap();
    assert_eq!(
        extension.observations,
        [
            json!({"callback":"closed", "session":"/one", "state":"old state",
            "entries":["old entry"], "awaiting":false, "epochs":[2,2], "mounted_snapshot":1}),
            json!({"callback":"session_changed", "session":"/two", "state":null,
            "entries":[], "awaiting":true, "epochs":[2,2], "mounted_snapshot":0}),
            json!({"callback":"render", "session":"/two", "state":"new state",
            "entries":["new entry"], "awaiting":false, "epochs":[2,2], "mounted_snapshot":2}),
        ]
    );
}

#[test]
fn borrowed_view_sends_keep_exact_envelopes_owned_fallback_and_public_send() {
    let mut host = Host::default();
    host.session = Some("/fixture/🦀".into());
    // Exercise output before the first surface; do not fake a mounted page.
    let route = host.index_view("figure");
    route.context = "fixture".into();
    route.sequence = 17;
    assert_eq!(host.surface("figure"), None);
    let source = || Content {
        language: "figure".into(),
        source: "source".into(),
        context: Value::Null,
        source_revision: Some(42),
    };
    host.routes.get_mut("figure").unwrap().content = Some(Arc::new(source()));
    for titled in [false, true] {
        let root = json!({"type":"text", "text":"owned tree 🦀\n\"quoted\""});
        let text = root["text"].as_str().unwrap().as_ptr();
        let mut expected = json!({"type":"view", "session_dir":"/fixture/🦀", "view":"figure",
            "root":root, "sequence":17, "source_revision":42, "keys":{"Enter":"open"}});
        if titled {
            expected = json!({"type":"view", "session_dir":"/fixture/🦀", "view":"figure",
                "root":root, "title":"Caption 🦀", "sequence":17, "source_revision":42});
            host.show_with_title("figure", root, "Caption 🦀");
        } else {
            host.show_with_keys("figure", root, json!({"Enter":"open"}));
        }
        assert_eq!(
            host.sent.borrow().last().unwrap().to_string(),
            expected.to_string()
        );
        let Some(Shown::Owned(shown)) = host.last_root("figure") else {
            panic!("owned fixture");
        };
        assert_eq!(shown["text"].as_str().unwrap().as_ptr(), text);
        host.fixture_view("figure", Surface::Content);
        host.failed("figure", "failed content");
        assert_eq!(
            host.sent.borrow().last().unwrap(),
            &json!({"type":"content_error",
            "session_dir":"/fixture/🦀", "view":"figure", "error":"failed content",
            "sequence":17, "source_revision":42})
        );
        // Reuse the view ID for an ordinary page. Its failed replacement
        // still uses the last successful tree, even if Content failed first.
        host.fixture_view("figure", Surface::Page).content = None;
        host.failed("figure", "failed page");
        let sent = host.sent.borrow();
        let fallback = sent.last().unwrap();
        assert_eq!(fallback["sequence"], 17);
        assert_eq!(fallback["session_dir"], "/fixture/🦀");
        assert_eq!(fallback["keys"], json!({}));
        assert_eq!(fallback["root"]["children"][1], expected["root"]);
        let Some(Shown::Owned(shown)) = host.last_root("figure") else {
            panic!("owned fixture");
        };
        assert_eq!(shown["text"].as_str().unwrap().as_ptr(), text);
        drop(sent);
        host.routes.get_mut("figure").unwrap().content = Some(Arc::new(source()));
    }
    let public = json!({"type":"fixture", "custom":["unchanged"]});
    host.send(public.clone());
    assert_eq!(host.sent.borrow().last(), Some(&public));
}

#[test]
fn actions_borrow_nested_values_and_keep_null_sequence_and_error_behavior() {
    #[derive(Default)]
    struct Observer {
        source_buffer: Option<usize>,
        seen: Option<String>,
    }

    impl Extension for Observer {
        fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
            host.show(view, ui::text("fixture view"));
            Ok(())
        }

        fn action(&mut self, _: &mut Host, _: &str, action: &str, value: &Value) -> Result {
            self.source_buffer = value["z"][0].as_str().map(|text| text.as_ptr() as usize);
            self.seen = Some(value.to_string());
            if action == "reject" {
                bail!("fixture action error");
            }
            Ok(())
        }
    }

    let (mut host, mut extension) = (Host::default(), Observer::default());
    host.handle(
        &mut extension,
        json!({"type":"render","context":"fixture","view":"panel",
            "session_dir":"/action-fixture","surface":"panel"}),
    )
    .unwrap();

    let mut message = json!({"type":"action","view":"panel","action":"edit","sequence":41});
    message["value"] = json!({"z":["Синтетический текст λ".repeat(64),{"z":null,"a":false}],
        "a":[-0.0,u64::MAX]});
    let input = message["value"]["z"][0].as_str().unwrap().as_ptr() as usize;
    let expected = message["value"].to_string();
    host.handle(&mut extension, message).unwrap();
    assert_eq!(extension.source_buffer, Some(input));
    assert_eq!(extension.seen.as_deref(), Some(expected.as_str()));
    assert_eq!(host.sent.borrow().last().unwrap()["sequence"], 41);
    assert!(host.current_view().is_none());

    host.handle(
        &mut extension,
        json!({"type":"action","view":"panel","action":"edit","sequence":42,"value":null}),
    )
    .unwrap();
    assert_eq!(extension.seen.as_deref(), Some("null"));
    assert!(extension.source_buffer.is_none());
    assert_eq!(host.sent.borrow().last().unwrap()["sequence"], 42);

    host.handle(
        &mut extension,
        json!({"type":"action","view":"panel","action":"reject","sequence":43}),
    )
    .unwrap();
    assert_eq!(extension.seen.as_deref(), Some("null"));
    let sent = host.sent.borrow();
    let fallback = sent.last().unwrap();
    assert_eq!(fallback["sequence"], 43);
    assert_eq!(fallback["root"]["children"][1]["text"], "fixture view");
    assert!(fallback.to_string().contains("fixture action error"));
    assert!(host.current_view().is_none());
}
