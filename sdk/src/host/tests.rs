use super::*;

#[test]
fn readers_borrow_mounted_ids_and_release_only_on_a_real_last_close() {
    let mut host = Host::default();
    let mut readers = ViewReaders::default();
    for id in ["left", "right"] {
        host.fixture_view(id, Surface::Popup);
        readers.acquire(&host, id);
        readers.acquire(&host, id);
        assert!(Arc::ptr_eq(
            readers.0.get(id).unwrap(),
            host.routes.get_key_value(id).unwrap().0
        ));
    }
    assert!(!readers.release("other"));
    assert!(!readers.release("left"));
    assert!(!readers.release("left"));
    assert!(!readers.is_empty());
    assert!(readers.release("right"));
    assert!(readers.is_empty());
    assert!(!readers.release("right"));
}

#[test]
fn session_input_epochs_exclude_redraws_but_track_snapshot_and_metadata_updates() {
    let (mut host, mut extension) = (Host::default(), Flaky::default());
    host.handle(
        &mut extension,
        json!({"type":"session_snapshot","context":"fixture",
        "session_dir":"/one","state":{},"entries":[]}),
    )
    .unwrap();
    assert_eq!(
        (host.session_event_epoch(), host.session_snapshot_epoch()),
        (1, 1)
    );
    host.handle(
        &mut extension,
        json!({"type":"render","context":"fixture",
        "session_dir":"/one","view":"page","surface":"page"}),
    )
    .unwrap();
    assert_eq!(
        (host.session_event_epoch(), host.session_snapshot_epoch()),
        (1, 1)
    );
    host.handle(
        &mut extension,
        json!({"type":"session_update","context":"fixture",
        "session_dir":"/one","update":{"type":"state","state":{"connected":true}}}),
    )
    .unwrap();
    assert_eq!(
        (host.session_event_epoch(), host.session_snapshot_epoch()),
        (2, 1)
    );
    host.handle(
        &mut extension,
        json!({"type":"session_snapshot","context":"fixture",
        "session_dir":"/one","state":{},"entries":[]}),
    )
    .unwrap();
    assert_eq!(
        (host.session_event_epoch(), host.session_snapshot_epoch()),
        (3, 2)
    );
}

#[test]
fn mounted_entries_revision_tracks_splices_but_not_other_sessions_or_state() {
    let (mut host, mut extension) = (Host::default(), Flaky::default());
    let mut send = |message| {
        host.handle(&mut extension, message).unwrap();
        host.mounted_entries_epoch()
    };
    let a = send(
        json!({"type":"session_snapshot","context":"A","session_dir":"/a",
        "state":{},"entries":[{"role":"user"}]}),
    );
    let b = send(
        json!({"type":"session_snapshot","context":"B","session_dir":"/b",
        "state":{},"entries":[]}),
    );
    assert_ne!(a, b);
    assert_eq!(
        send(
            json!({"type":"session_update","context":"A","session_dir":"/a",
        "update":{"type":"state","state":{"connected":true}}})
        ),
        a
    );
    assert_eq!(
        send(
            json!({"type":"session_update","context":"A","session_dir":"/b",
        "update":{"type":"entries","start":0,"removed":1,"entries":[]}})
        ),
        a
    );
    assert_eq!(
        send(
            json!({"type":"session_update","context":"A","session_dir":"/a",
        "update":{"type":"entries","start":1,"removed":0,"entries":[]}})
        ),
        a
    );
    let changed = send(
        json!({"type":"session_update","context":"A","session_dir":"/a",
        "update":{"type":"entries","start":0,"removed":1,"entries":[{"role":"assistant"}]}}),
    );
    assert_ne!(a, changed);
    assert_eq!(
        send(
            json!({"type":"session_update","context":"B","session_dir":"/b",
        "update":{"type":"state","state":{}}})
        ),
        b
    );
    assert_ne!(
        send(
            json!({"type":"session_snapshot","context":"A","session_dir":"/a",
        "state":{},"entries":[{"role":"assistant"}]})
        ),
        changed
    );
}

#[test]
fn opt_in_state_render_key_skips_only_unchanged_incremental_state() {
    fn model(state: &Value) -> &Value {
        state.at("config").at("model")
    }

    for opt_in in [false, true] {
        let mut host = Host {
            session_state_render_key: opt_in.then_some(model as fn(&Value) -> &Value),
            ..Host::default()
        };
        let mut extension = Flaky::default();
        let snapshot = json!({"type":"session_snapshot","context":"fixture",
            "session_dir":"/one","state":{"config":{"model":"a"}},"entries":[]});
        let render = json!({"type":"render","context":"fixture","session_dir":"/one",
            "view":"page","surface":"page"});
        host.handle(&mut extension, snapshot.clone()).unwrap();
        host.handle(&mut extension, render.clone()).unwrap();
        host.sent.borrow_mut().clear();
        let next = json!({"config":{"model":"a"},"other":42});
        host.handle(
            &mut extension,
            json!({"type":"session_update","context":"fixture",
            "session_dir":"/one","update":{"type":"state","state":next}}),
        )
        .unwrap();
        assert_eq!(host.state.as_ref(), Some(&next));
        assert_eq!(host.session_event_epoch(), 2);
        assert_eq!(host.sent.borrow().len(), usize::from(!opt_in));

        host.sent.borrow_mut().clear();
        host.handle(&mut extension, snapshot).unwrap();
        host.handle(&mut extension, render).unwrap();
        host.handle(
            &mut extension,
            json!({"type":"session_update","context":"fixture",
            "session_dir":"/one","update":{"type":"state","state":{"config":{"model":"b"}}}}),
        )
        .unwrap();
        assert_eq!(host.sent.borrow().len(), 3);
    }
}

#[derive(Default)]
struct Flaky {
    broken: bool,
}

impl Extension for Flaky {
    fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
        if self.broken {
            bail!("fixture outage");
        }
        host.show(view, ui::text("ok"));
        Ok(())
    }

    fn action(&mut self, _: &mut Host, _: &str, action: &str, _: &Value) -> Result {
        if action == "panic" {
            panic!("fixture panic");
        }
        bail!("fixture action")
    }
}

fn last(host: &Host) -> Value {
    host.sent.borrow().last().cloned().unwrap_or_default()
}

#[test]
fn failure_fallback_belongs_to_the_same_surface_and_argument() {
    let (mut host, mut extension) = (Host::default(), Flaky::default());
    let render = |surface, argument| {
        json!({
            "type":"render", "context":"fixture", "view":"one", "session_dir":"/one",
            "surface":surface, "argument":argument
        })
    };
    for (surface, argument, keep_previous) in [
        ("document", "one", true),
        ("document", "two", false),
        ("page", "two", false),
    ] {
        extension.broken = false;
        host.handle(
            &mut extension,
            render("document", if surface == "page" { "two" } else { "one" }),
        )
        .unwrap();
        extension.broken = true;
        host.handle(&mut extension, render(surface, argument))
            .unwrap();
        let frame = last(&host);
        let children = frame["root"].list("children");
        assert!(children[0].to_string().contains("fixture outage"));
        assert_eq!(
            children.get(1),
            keep_previous.then(|| ui::text("ok")).as_ref()
        );
        assert_eq!(host.is_shown("one"), keep_previous);
    }
}

#[test]
fn failures_keep_the_last_view() {
    let (mut host, mut extension) = (Host::default(), Flaky::default());
    let render = json!({"type": "render", "context":"fixture", "view": "page", "surface": "page", "session_dir": "/one"});
    host.handle(&mut extension, render).unwrap();
    extension.broken = true;
    host.handle(
        &mut extension,
        json!({"type": "event", "context":"fixture", "event": "run_settled", "session_dir": "/one"}),
    )
    .unwrap();
    let children = last(&host)["root"]["children"].clone();
    assert!(children[0].to_string().contains("fixture outage"));
    assert_eq!(children[1], ui::text("ok"));
    for action in ["x", "panic"] {
        let message = json!({"type": "action", "view": "page", "sequence": 1, "action": action, "value": null});
        host.handle(&mut extension, message).unwrap();
        assert!(last(&host).to_string().contains("fixture"), "{action}");
    }
}

#[test]
fn select_settings_keep_bulk_order_and_first_valid_borrowed_control() {
    let mut host = Host::default();
    for state in [
        None,
        Some(Value::Null),
        Some(json!({"config":{"session_settings":{}}})),
    ] {
        host.state = state;
        assert!(host.session_settings().is_empty());
        assert!(host.iter_session_settings().next().is_none());
        assert!(host.setting("").is_none());
    }
    host.state = Some(json!({"config":{"session_settings":[
        {"id":"fixture","control":{"type":"button","value":"skip"}},
        {"id":"fixture","control":{"type":"select","value":"first"}},
        {"id":"fixture","control":{"type":"select","value":"second"}},
        {"id":false,"control":{"type":"select","value":42}},
        {"control":{"type":"select","value":"missing id"}},
        {"id":"last","control":{"type":"select","value":null}},
        {"id":"invalid","control":[]},
        null
    ]}}));
    let rows = host
        .state
        .as_ref()
        .unwrap()
        .at("config")
        .list("session_settings");
    let bulk = host.session_settings();
    assert_eq!(bulk.len(), 5);
    let mut streamed = host.iter_session_settings();
    for (row, expected) in bulk.into_iter().zip(&rows[1..6]) {
        assert!(std::ptr::eq(row, expected));
        assert!(std::ptr::eq(streamed.next().unwrap(), expected));
    }
    assert!(streamed.next().is_none());
    for (id, index) in [("fixture", 1), ("", 3), ("last", 5)] {
        assert!(std::ptr::eq(
            host.setting(id).unwrap(),
            rows[index].at("control")
        ));
    }
    assert!(host.setting("invalid").is_none());
    assert!(host.setting("missing").is_none());
    assert_eq!(host.setting_value_ref("last"), None);
    assert_eq!(host.setting_value("last"), None);
}

#[test]
fn newest_pending_null_is_distinct_from_absent_configured_value() {
    let mut host = Host::default();
    host.state = Some(json!({"config":{"session_settings":[
        {"id":"fixture","control":{"type":"select","value":"configured"}}
    ]}}));
    host.features.insert("session.settings.v1".into());
    host.session = Some("/fixture".into());
    host.set_session("fixture", json!("first pending")).unwrap();
    host.set_session("fixture", Value::Null).unwrap();
    host.set_session("unrelated", json!(true)).unwrap();
    assert!(std::ptr::eq(
        host.setting_value_ref("fixture").unwrap(),
        &host.pending.iter().nth(1).unwrap().2,
    ));
    assert_eq!(host.setting_value("fixture"), Some(Value::Null));
    host.acknowledge(Some("/fixture"), "setting-2");
    assert!(std::ptr::eq(
        host.setting_value_ref("fixture").unwrap(),
        &host.pending.iter().next().unwrap().2,
    ));
    assert_eq!(host.setting_value("fixture"), Some(json!("first pending")));
    host.pending = PendingSettings::default();
    assert!(std::ptr::eq(
        host.setting_value_ref("fixture").unwrap(),
        host.setting("fixture").unwrap().at("value"),
    ));
    assert_eq!(host.setting_value("fixture"), Some(json!("configured")));
}

#[test]
fn session_commands_acknowledge_errors_and_changes() {
    let (mut host, mut extension) = (Host::default(), Flaky::default());
    host.features.insert("session.settings.v1".into());
    host.session = Some("/one".into());
    host.state = Some(json!({"config": {"profile": "before"}}));
    host.current_context = Some("fixture".into());
    host.contexts.insert(
        "fixture".into(),
        Scope {
            session: host.session.clone(),
            ..Scope::default()
        },
    );
    host.set_session("reasoning_effort", json!("effort:high"))
        .unwrap();
    assert_eq!(
        host.setting_value("reasoning_effort"),
        Some(json!("effort:high"))
    );
    let id = last(&host)["id"].clone();
    let result = json!({"type": "command_result", "context":"fixture", "id": id, "session_dir": "/one", "config": null, "error": "fixture failure"});
    host.handle(&mut extension, result).unwrap();
    assert!(host.pending.is_empty());
    assert_eq!(host.command_error.as_deref(), Some("fixture failure"));
    host.set_session("mode", json!("plan")).unwrap();
    let id = last(&host)["id"].clone();
    let config = json!({"permission_mode": "plan"});
    let result = json!({"type": "command_result", "context":"fixture", "id": id, "session_dir": "/one", "config": config, "error": null});
    host.handle(&mut extension, result).unwrap();
    assert_eq!(
        host.state.as_ref().unwrap()["config"]["permission_mode"],
        "plan"
    );
    host.features.clear();
    assert!(host.set_session("mode", json!("auto")).is_err());
}

#[test]
fn a_new_chat_holds_badges_until_its_snapshot() {
    let (mut host, mut extension) = (Host::default(), Flaky::default());
    host.handle(
        &mut extension,
        json!({"type": "session_snapshot", "context":"fixture", "session_dir": "/one", "state": {}, "entries": []}),
    )
    .unwrap();
    host.handle(
        &mut extension,
        json!({"type": "render", "context":"fixture", "view": "badge", "surface": "badge", "session_dir": "/one"}),
    )
    .unwrap();
    let count = host.sent.borrow().len();
    host.handle(
        &mut extension,
        json!({"type": "event", "context":"fixture", "event": "session_opened", "session_dir": "/two"}),
    )
    .unwrap();
    assert_eq!(host.sent.borrow().len(), count);
    host.handle(
        &mut extension,
        json!({"type": "session_snapshot", "context":"fixture", "session_dir": "/two", "state": {}, "entries": []}),
    )
    .unwrap();
    assert_eq!(last(&host)["session_dir"], "/two");
}

#[test]
fn session_setting_admission_bounds_outstanding_requests_and_values() {
    let mut host = Host::default();
    host.features.insert("session.settings.v1".into());
    host.session = Some("/one".into());
    assert!(
        host.set_session("mode", json!("\n\\\"".repeat(400_000)))
            .is_err()
    );
    assert!(host.pending.is_empty());
    for _ in 0..128 {
        host.set_session("mode", json!("plan")).unwrap();
    }
    assert!(host.set_session("mode", json!("normal")).is_err());
    assert_eq!(host.pending.len(), 128);
    host.acknowledge(Some("/one"), "setting-1");
    host.set_session("mode", json!("normal")).unwrap();
}

#[test]
fn session_setting_sends_large_values_but_keeps_compact_pending_storage() {
    let mut host = Host::default();
    host.features.insert("session.settings.v1".into());
    host.session = Some("/fixture".into());
    let text = "Ж🦀".repeat(32_768);
    let mut reserved = String::with_capacity(2 * 1024 * 1024);
    reserved.push_str(&text);
    host.set_session("fixture", Value::String(reserved))
        .unwrap();
    assert_eq!(last(&host)["setting"], json!({"id":"fixture","value":text}));
    let Value::String(pending) = &host.pending.iter().next().unwrap().2 else {
        panic!("expected a string value");
    };
    assert_eq!(pending, &text);
    assert_eq!(pending.capacity(), pending.len());
}

#[test]
fn parked_sessions_share_the_pending_settings_budget() {
    let mut host = Host::default();
    host.features.insert("session.settings.v1".into());
    host.activate_session(Some("/one".into()));
    for _ in 0..64 {
        host.set_session("mode", json!("plan")).unwrap();
    }
    host.activate_session(Some("/two".into()));
    for _ in 0..64 {
        host.set_session("mode", json!("plan")).unwrap();
    }
    assert!(host.set_session("mode", json!("normal")).is_err());
    host.activate_session(Some("/one".into()));
    assert!(host.set_session("mode", json!("normal")).is_err());
}

#[derive(Default)]
struct Ordered {
    closes: Vec<(String, Option<String>, Surface, bool)>,
    renders: Vec<String>,
    sessions: Vec<Option<String>>,
    fail: bool,
    expect_panel_before_document: bool,
}

impl Extension for Ordered {
    fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
        self.renders.push(view.to_owned());
        if self.expect_panel_before_document && view.starts_with("document:") {
            // Check at entry to the synchronous document render, not after
            // all surfaces finish, when the order can no longer be enforced.
            let sent = host.sent.borrow();
            let panel = sent
                .first()
                .expect("panel response must precede document render");
            assert_eq!(panel["view"], "panel");
            assert_eq!(panel["sequence"], 9);
        }
        if self.fail {
            bail!("new-session fixture outage");
        }
        host.show(view, ui::text(format!("{view} {:?}", host.session)));
        Ok(())
    }

    fn closed(&mut self, host: &mut Host, view: &str) {
        self.closes.push((
            view.to_owned(),
            host.session.clone(),
            host.surface(view).unwrap(),
            host.is_shown(view),
        ));
    }

    fn session_changed(&mut self, host: &mut Host) {
        self.sessions.push(host.session.clone());
        assert!(host.state.is_none());
        assert!(host.entries.is_empty());
        assert!(host.pending.is_empty());
        assert!(host.command_error.is_none());
        assert!(
            host.unbound_roots.is_empty()
                && host
                    .routes
                    .values()
                    .all(|route| !route.publication.was_shown())
        );
    }
}

fn retained() -> (Host, Ordered) {
    let mut host = Host::default();
    host.session = Some("/one".into());
    for (view, surface) in [
        ("document:Changes", Surface::Document),
        ("panel", Surface::Panel),
        ("popup", Surface::Popup),
    ] {
        host.fixture_view(view, surface).context = "fixture".into();
    }
    host.current_context = Some("fixture".into());
    host.contexts.insert(
        "fixture".into(),
        Scope {
            session: host.session.clone(),
            ..Scope::default()
        },
    );
    (host, Ordered::default())
}

#[test]
fn a_render_request_never_reloads_other_retained_surfaces() {
    let (mut host, mut extension) = retained();
    host.handle(
        &mut extension,
        json!({"type":"render", "context":"fixture", "view":"panel", "surface":"panel", "session_dir":"/one"}),
    )
    .unwrap();
    assert_eq!(extension.renders, ["panel"]);
    assert!(extension.sessions.is_empty());
    assert_eq!(host.sent.borrow().len(), 1);
}

#[test]
fn action_returns_its_surface_before_rendering_documents_and_refreshes_the_rest() {
    let (mut host, mut extension) = retained();
    extension.expect_panel_before_document = true;
    host.handle(
        &mut extension,
        json!({"type":"action", "view":"panel", "action":"refresh", "sequence":9}),
    )
    .unwrap();
    assert_eq!(extension.renders, ["panel", "document:Changes", "popup"]);
    let sent = host.sent.borrow();
    assert_eq!(sent[0]["view"], "panel");
    assert_eq!(sent[0]["sequence"], 9);
    assert_eq!(sent[1]["sequence"], 0);
    assert_eq!(sent.len(), 3);
}

#[test]
fn a_session_switch_via_render_clears_stale_views_and_prioritizes_the_requester() {
    let (mut host, mut extension) = retained();
    host.state = Some(json!({"profile":"old"}));
    host.entries = vec![json!({"text":"old fixture entry"})];
    host.features.insert("session.settings.v1".into());
    host.set_session("model", json!("old")).unwrap();
    host.sent.borrow_mut().clear();
    host.command_error = Some("old command".into());
    host.show("panel", ui::text("old fixture view"));
    host.sent.borrow_mut().clear();
    extension.fail = true;
    host.handle(
        &mut extension,
        json!({"type":"render", "context":"fixture", "view":"panel", "surface":"panel", "session_dir":"/two"}),
    )
    .unwrap();
    // All old owners see their old bindings before the new session renders.
    assert_eq!(
        extension.closes,
        [
            (
                "document:Changes".into(),
                Some("/one".into()),
                Surface::Document,
                false
            ),
            ("panel".into(), Some("/one".into()), Surface::Panel, true),
            ("popup".into(), Some("/one".into()), Surface::Popup, false),
        ]
    );
    assert_eq!(extension.sessions, [Some("/two".into())]);
    assert_eq!(extension.renders, ["panel", "document:Changes", "popup"]);
    assert!(host.awaiting_snapshot);
    let sent = host.sent.borrow();
    assert_eq!(sent[0]["view"], "panel");
    assert!(sent.iter().all(|message| message["session_dir"] == "/two"));
    assert!(
        sent.iter()
            .all(|message| !message.to_string().contains("old fixture"))
    );
}

#[test]
fn snapshots_and_events_still_refresh_all_open_surfaces() {
    let (mut host, mut extension) = retained();
    host.handle(
        &mut extension,
        json!({"type":"session_snapshot", "context":"fixture", "session_dir":"/one", "state":{}, "entries":[]}),
    )
    .unwrap();
    assert_eq!(extension.renders.len(), 3);
    extension.renders.clear();
    host.handle(
        &mut extension,
        json!({"type":"event", "context":"fixture", "event":"document_changed", "session_dir":"/one"}),
    )
    .unwrap();
    assert_eq!(extension.renders.len(), 3);
}

#[test]
fn closing_a_surface_resets_its_action_sequence_before_reopening() {
    let (mut host, mut extension) = retained();
    host.routes.get_mut("panel").unwrap().sequence = 25;
    host.handle(&mut extension, json!({"type":"close", "view":"panel"}))
        .unwrap();
    host.handle(
        &mut extension,
        json!({"type":"render", "context":"fixture", "view":"panel", "surface":"panel", "session_dir":"/one"}),
    )
    .unwrap();
    assert_eq!(last(&host)["sequence"], 0);
    assert_eq!(extension.renders, ["panel"]);
}

#[derive(Default)]
struct ContentProbe {
    sources: Vec<(String, Content)>,
}

#[test]
fn preview_is_sessionless_demand_driven_and_releases_its_retained_source() {
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default)]
    struct PreviewProbe {
        closed: Rc<RefCell<Vec<String>>>,
    }
    impl Extension for PreviewProbe {
        fn poll(&self) -> Option<Duration> {
            Some(Duration::from_millis(1))
        }
        fn render(
            &mut self,
            host: &mut Host,
            view: &str,
            surface: Surface,
            _: Option<&str>,
        ) -> Result {
            assert!(matches!(surface, Surface::Preview | Surface::Content));
            assert!(host.server.is_none());
            assert!(host.session.is_none());
            assert!(host.state.is_none());
            assert!(host.entries.is_empty());
            assert_eq!(
                host.content(view).unwrap().context["theme"]["foreground"],
                "#abcdef"
            );
            host.show(view, ui::text("Synthetic preview"));
            Ok(())
        }
        fn closed(&mut self, _: &mut Host, view: &str) {
            self.closed.borrow_mut().push(view.into());
        }
    }
    let probe = PreviewProbe::default();
    let closed = probe.closed.clone();
    let mut extension = instances::Instances::new(probe);
    let mut host = Host::default();
    host.handle(
        &mut extension,
        json!({"type":"hello","protocol":1,"workspace":"","server":{"origin":"","token":""}}),
    )
    .unwrap();
    assert!(host.poll(&extension).is_none());
    host.handle(
        &mut extension,
        json!({"type":"context","context":"preview","workspace":""}),
    )
    .unwrap();
    host.handle(
        &mut extension,
        json!({"type":"render","context":"preview","view":"preview","surface":"preview",
        "content":{"language":"","source":"","context":{"theme":{"foreground":"#abcdef"}}}}),
    )
    .unwrap();
    assert_eq!(last(&host)["session_dir"], Value::Null);
    assert!(
        host.poll(&extension).is_none(),
        "production poll must not wake previews"
    );
    host.handle(&mut extension, json!({"type":"render","context":"preview","view":"nested-content","surface":"content",
        "content":{"language":"latex","source":"x+y","context":{"theme":{"foreground":"#abcdef"}}}})).unwrap();
    assert_eq!(last(&host)["session_dir"], Value::Null);
    assert!(
        host.poll(&extension).is_none(),
        "a nested Content surface must not enable production polling"
    );
    host.handle(
        &mut extension,
        json!({"type":"close","view":"nested-content"}),
    )
    .unwrap();
    assert!(host.content("nested-content").is_none());
    host.handle(&mut extension, json!({"type":"close","view":"preview"}))
        .unwrap();
    assert_eq!(closed.borrow().as_slice(), ["nested-content", "preview"]);
    assert!(host.content("preview").is_none());
    assert!(
        host.unbound_roots.is_empty()
            && host
                .routes
                .values()
                .all(|route| !route.publication.was_shown())
    );
    assert!(host.poll(&extension).is_none());
    // An ordinary retained surface still enables its existing production timer.
    host.fixture_view("badge", Surface::Badge);
    assert!(host.poll(&extension).is_none());
    host.server = Some(Server {
        origin: "http://fixture.invalid".into(),
        token: "fixture".into(),
    });
    assert_eq!(host.poll(&extension), Some(Duration::from_millis(1)));
}

impl Extension for ContentProbe {
    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        assert_eq!(surface, Surface::Content);
        let content = host.content(view).expect("typed source").clone();
        self.sources.push((view.into(), content.clone()));
        if content.source == "invalid" {
            bail!("invalid fixture source");
        }
        host.show(view, ui::text(content.source));
        Ok(())
    }
}

#[test]
fn shared_content_is_the_same_input_and_never_mutated_by_a_new_revision() {
    let (mut host, mut probe) = (Host::default(), ContentProbe::default());
    for (revision, source) in [(1, "first"), (2, "revised")] {
        let prior = host.share_content("content");
        let message = json!({"type":"render","context":"fixture","view":"content",
            "surface":"content","session_dir":"/one","content":{"source":source,
                "source_revision":revision,"language":"text/markdown"}});
        let bytes = message["content"]["source"].as_str().unwrap().as_ptr();
        host.handle(&mut probe, message).unwrap();
        let shared = host.share_content("content").unwrap();
        assert!(std::ptr::eq(
            host.content("content").unwrap(),
            shared.as_ref()
        ));
        assert_eq!(shared.source.as_ptr(), bytes);
        assert_eq!(shared.source_revision, Some(revision));
        assert_eq!(shared.source, source);
        assert!(host.share_content("other").is_none());
        if let Some(prior) = prior {
            assert_eq!(prior.source_revision, Some(1));
            assert_eq!(prior.source, "first");
            assert!(!Arc::ptr_eq(&prior, &shared));
        }
    }
    let input = host.share_content("content").unwrap();
    host.handle(&mut probe, json!({"type":"close","view":"content"}))
        .unwrap();
    assert!(host.share_content("content").is_none());
    assert_eq!(input.source, "revised");
}

#[test]
fn content_render_moves_owned_buffers_and_keeps_them_across_session_refresh() {
    let (mut host, mut extension) = (Host::default(), ContentProbe::default());
    for revision in [7, 8] {
        let source = format!("revision {revision}: Привет 🦀\r\n\"quoted\"\\\0").repeat(128);
        let message = json!({"type":"render", "context":"fixture", "surface":"content", "view":"content:moved",
            "session_dir":"/fixture/chat-one", "content":{"language":"future-figure", "source":source,
                "context":{"languages":["mermaid", "latex"], "theme":{"unknown":"owned context 🦀"}},
                "source_revision":revision, "future_field":{"ignored":true}}});
        let payload = &message["content"];
        let language_ptr = payload["language"].as_str().unwrap().as_ptr();
        let source_ptr = payload["source"].as_str().unwrap().as_ptr();
        let languages_ptr = payload["context"]["languages"].as_array().unwrap().as_ptr();
        let theme_ptr = payload["context"]["theme"]["unknown"]
            .as_str()
            .unwrap()
            .as_ptr();
        let expected_context = payload["context"].clone();
        host.handle(&mut extension, message).unwrap();
        let retained = host.content("content:moved").unwrap();
        assert_eq!(retained.language, "future-figure");
        assert_eq!(retained.source, source);
        assert_eq!(retained.context, expected_context);
        assert_eq!(retained.source_revision, Some(revision));
        assert_eq!(retained.language.as_ptr(), language_ptr);
        assert_eq!(retained.source.as_ptr(), source_ptr);
        assert_eq!(
            retained.context["languages"].as_array().unwrap().as_ptr(),
            languages_ptr
        );
        assert_eq!(
            retained.context["theme"]["unknown"]
                .as_str()
                .unwrap()
                .as_ptr(),
            theme_ptr
        );
        assert_eq!(last(&host)["source_revision"], revision);
        host.handle(
            &mut extension,
            json!({"type":"session_update", "context":"fixture", "session_dir":"/fixture/chat-one",
            "update":{"type":"state", "state":{"fixture":revision}}}),
        )
        .unwrap();
        assert_eq!(
            host.content("content:moved").unwrap().source.as_ptr(),
            source_ptr
        );
        assert_eq!(last(&host)["source_revision"], revision);
    }
    assert_eq!(extension.sources.len(), 4);
}

#[test]
fn malformed_content_preserves_validation_order_and_previous_payload() {
    let (mut host, mut extension) = (Host::default(), ContentProbe::default());
    host.handle(&mut extension, json!({"type":"render", "context":"fixture", "surface":"content", "view":"content:valid",
        "session_dir":"/fixture/chat-one", "content":{"language":"future-figure", "source":"kept", "source_revision":3}})).unwrap();
    let source_ptr = host.content("content:valid").unwrap().source.as_ptr();
    let previous = host.content("content:valid").unwrap().clone();
    let sent = host.sent.borrow().len();
    for (content, expected) in [
        (Value::Null, "content.language is required"),
        (json!([]), "content.language is required"),
        (json!("not an object"), "content.language is required"),
        (json!({}), "content.language is required"),
        (
            json!({"language":0, "source":false}),
            "content.language is required",
        ),
        (
            json!({"language":"future-figure"}),
            "content.source is required",
        ),
        (
            json!({"language":"future-figure", "source":null}),
            "content.source is required",
        ),
        (
            json!({"language":"future-figure", "source":[]}),
            "content.source is required",
        ),
    ] {
        let message = json!({"type":"render", "context":"fixture", "surface":"content", "view":"content:valid",
            "session_dir":"/fixture/chat-one", "content":content});
        assert_eq!(
            host.handle(&mut extension, message)
                .unwrap_err()
                .to_string(),
            expected
        );
        assert_eq!(host.content("content:valid"), Some(&previous));
        assert_eq!(
            host.content("content:valid").unwrap().source.as_ptr(),
            source_ptr
        );
        assert_eq!(host.sent.borrow().len(), sent);
        assert_eq!(extension.sources.len(), 1);
    }
    let missing = json!({"type":"render", "context":"fixture", "surface":"content", "view":"content:valid",
        "session_dir":"/fixture/chat-one"});
    assert_eq!(
        host.handle(&mut extension, missing)
            .unwrap_err()
            .to_string(),
        "content.language is required"
    );
    assert_eq!(host.content("content:valid"), Some(&previous));
}

#[test]
fn malformed_content_still_switches_session_after_the_old_close_callback() {
    let (mut host, mut extension) = (Host::default(), ScopedProbe::default());
    host.handle(&mut extension, json!({"type":"render", "context":"fixture", "surface":"content", "view":"changing",
        "session_dir":"/one", "content":{"language":"future-figure", "source":"kept", "source_revision":3}})).unwrap();
    let previous = host.content("changing").unwrap().clone();
    let source_ptr = host.content("changing").unwrap().source.as_ptr();
    let error = host
        .handle(
            &mut extension,
            json!({"type":"render", "context":"fixture", "surface":"content", "view":"changing",
        "session_dir":"/two", "content":{"language":"future-figure", "source":null}}),
        )
        .unwrap_err();
    assert_eq!(error.to_string(), "content.source is required");
    assert_eq!(host.session.as_deref(), Some("/two"));
    assert_eq!(last(&host)["type"], "closed_probe");
    assert_eq!(last(&host)["view"], "changing");
    assert_eq!(last(&host)["session"], "/one");
    assert_eq!(host.content("changing"), Some(&previous));
    assert_eq!(
        host.content("changing").unwrap().source.as_ptr(),
        source_ptr
    );
    assert!(!host.is_shown("changing"));
    assert_eq!(host.sent.borrow().len(), 2);
}

#[test]
fn moved_content_keeps_optional_metadata_and_empty_string_rules() {
    for (content, context, revision) in [
        (json!({"language":"", "source":""}), Value::Null, None),
        (
            json!({"language":"", "source":"", "context":false, "source_revision":0}),
            json!(false),
            Some(0),
        ),
        (
            json!({"language":"", "source":"", "context":["future"], "source_revision":u64::MAX}),
            json!(["future"]),
            Some(u64::MAX),
        ),
        (
            json!({"language":"", "source":"", "context":{"future":1}, "source_revision":-1}),
            json!({"future":1}),
            None,
        ),
        (
            json!({"language":"", "source":"", "source_revision":1.5}),
            Value::Null,
            None,
        ),
        (
            json!({"language":"", "source":"", "source_revision":"7"}),
            Value::Null,
            None,
        ),
    ] {
        let mut message = json!({"content":content});
        assert_eq!(
            Content::take_from(&mut message).unwrap(),
            Content {
                language: String::new(),
                source: String::new(),
                context,
                source_revision: revision,
            }
        );
    }
}

#[test]
fn non_content_render_ignores_payload_and_releases_retained_content() {
    let (mut host, mut extension) = (Host::default(), Flaky::default());
    host.handle(
        &mut extension,
        json!({"type":"render", "context":"fixture", "surface":"content", "view":"changing",
        "session_dir":"/fixture/chat-one", "content":{"language":"future-figure", "source":"old"}}),
    )
    .unwrap();
    assert!(host.content("changing").is_some());
    host.handle(
        &mut extension,
        json!({"type":"render", "context":"fixture", "surface":"page", "view":"changing",
        "session_dir":"/fixture/chat-one", "content":{"language":false, "source":null}}),
    )
    .unwrap();
    assert!(host.content("changing").is_none());
    assert_eq!(host.surface("changing"), Some(Surface::Page));
    assert_eq!(last(&host)["source_revision"], Value::Null);
}

#[test]
fn content_views_retain_independent_payloads_and_release_them_on_close() {
    let (mut host, mut extension) = (Host::default(), ContentProbe::default());
    for (view, source) in [("content:a", "one"), ("content:b", "two")] {
        host.handle(&mut extension, json!({"type":"render", "context":"fixture", "surface":"content", "view":view,
            "session_dir":"/fixture/chat-one", "content":{"language":"future-figure", "source":source}})).unwrap();
    }
    assert_eq!(host.content("content:a").unwrap().source, "one");
    assert_eq!(host.content("content:b").unwrap().source, "two");
    assert_eq!(extension.sources.len(), 2);
    // A declined replacement sends the explicit fallback message rather
    // than displaying the previous successful tree under an error card.
    host.handle(&mut extension, json!({"type":"render", "context":"fixture", "surface":"content", "view":"content:a",
        "session_dir":"/fixture/chat-one", "content":{"language":"future-figure", "source":"invalid"}})).unwrap();
    assert_eq!(last(&host)["type"], "content_error");
    assert!(last(&host).get("root").is_none());
    assert_eq!(host.content("content:b").unwrap().source, "two");
    host.handle(&mut extension, json!({"type":"close", "view":"content:a"}))
        .unwrap();
    assert!(host.content("content:a").is_none());
    assert!(!host.is_shown("content:a"));
    assert!(host.content("content:b").is_some());
}

#[test]
fn rehost_preserves_a_source_but_hidden_rebind_releases_it() {
    let (mut host, mut extension) = (Host::default(), ContentProbe::default());
    let mut send = |message| host.handle(&mut extension, message).unwrap();
    send(json!({"type":"context","context":"a","session_dir":"/one"}));
    send(json!({"type":"context","context":"b","session_dir":"/one"}));
    send(
        json!({"type":"render","context":"a","session_dir":"/one","surface":"content",
        "view":"same","content":{"language":"svg","source":"kept"}}),
    );
    send(json!({"type":"rehost","context":"b","view":"same"}));
    send(
        json!({"type":"render","context":"b","session_dir":"/one","view":"same",
        "surface":"panel","hidden":true}),
    );
    send(json!({"type":"rehost","context":"a","view":"same"}));
    assert_eq!(extension.sources.len(), 2);
    assert_eq!(extension.sources[0], extension.sources[1]);
    assert!(host.content("same").is_none());
    assert!(host.routes["same"].hidden);
}

#[derive(Default)]
struct ScopedProbe {
    draft: String,
}

impl Extension for ScopedProbe {
    fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
        host.show(
            view,
            ui::text(format!(
                "{}:{}:{}",
                host.session.as_deref().unwrap_or(""),
                self.draft,
                host.entries.len()
            )),
        );
        Ok(())
    }
    fn action(&mut self, host: &mut Host, _: &str, action: &str, value: &Value) -> Result {
        match action {
            "draft" => self.draft = value.as_str().unwrap_or_default().into(),
            "open" => host.open_document("next", false, true),
            "setting" => host.set_session("mode", value.clone())?,
            _ => {}
        }
        Ok(())
    }
    fn closed(&mut self, host: &mut Host, view: &str) {
        host.send(
            json!({"type":"closed_probe","view":view,"session":host.session,
            "context":host.current_context,"argument":host.argument(view)}),
        );
    }
}

fn scoped_message(host: &mut Host, extension: &mut dyn Extension, value: Value) {
    host.handle(extension, value).unwrap();
}

#[test]
fn rehost_releases_the_shown_root_only_when_the_session_changes() {
    assert_session_transfer(true);
}

#[test]
fn render_releases_the_shown_root_only_when_the_session_changes() {
    assert_session_transfer(false);
}

fn assert_session_transfer(explicit: bool) {
    let mut host = Host::default();
    let mut extension = instances::Instances::new(ScopedProbe::default());
    for (context, session) in [("a", "/one"), ("b", "/one"), ("c", "/two")] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"context","context":context,"session_dir":session}),
        );
    }
    // Neither kind of move immediately replaces a hidden panel root.
    for hidden in [false, true] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"render","context":"a","session_dir":"/one",
                "surface":"panel","view":"moving","argument":"before","hidden":hidden}),
        );
    }
    assert!(host.is_shown("moving"));
    host.routes.get_mut("moving").unwrap().sequence = 7;
    for (context, session, retained) in [("b", "/one", true), ("c", "/two", false)] {
        scoped_message(
            &mut host,
            &mut extension,
            if explicit {
                json!({"type":"rehost","context":context,"view":"moving"})
            } else {
                json!({"type":"render","context":context,"session_dir":session,
                    "surface":"panel","view":"moving","argument":"before","hidden":true})
            },
        );
        assert_eq!(host.is_shown("moving"), retained);
    }
    assert_eq!(host.sent.borrow().len(), 2);
    assert_eq!(last(&host)["type"], "closed_probe");
    assert_eq!(last(&host)["context"], "b");
    assert_eq!(last(&host)["session"], "/one");
    assert_eq!(last(&host)["argument"], "before");
    assert_eq!(host.sequence("moving"), 7);
    assert_eq!(host.surface("moving"), Some(Surface::Panel));
    assert_eq!(host.view_session("moving"), Some("/two"));
}

#[test]
fn render_move_closes_the_original_route_before_replacing_its_argument() {
    let mut host = Host::default();
    let mut extension = instances::Instances::new(ScopedProbe::default());
    for (context, session, argument) in [("a", "/one", "before"), ("b", "/two", "after")] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"render","context":context,"session_dir":session,
                "view":"moving","surface":"document","argument":argument}),
        );
    }
    let frames = host.sent.borrow();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[1]["type"], "closed_probe");
    assert_eq!(frames[1]["argument"], "before");
    assert_eq!(frames[1]["session"], "/one");
    assert_eq!(frames[2]["session_dir"], "/two");
    assert_eq!(host.argument("moving"), Some("after"));
}

#[test]
fn closing_the_last_window_discards_its_active_document() {
    let (mut host, mut ext) = (Host::default(), Flaky::default());
    for msg in [
        json!({"type":"render","context":"old","session_dir":"/one","view":"page","surface":"page"}),
        json!({"type":"event","context":"old","event":"navigation_changed","document":"old.rs"}),
        json!({"type":"close_context","context":"old"}),
    ] {
        scoped_message(&mut host, &mut ext, msg);
    }
    assert_eq!(host.active_document, Some(json!("old.rs"))); // Live view vetoed closing.
    for msg in [
        json!({"type":"close","view":"page"}),
        json!({"type":"close_context","context":"old"}),
        json!({"type":"context","context":"new","session_dir":"/one","workspace":"/new"}),
        json!({"type":"render","context":"new","session_dir":"/one","view":"page","surface":"page"}),
    ] {
        scoped_message(&mut host, &mut ext, msg);
    }
    assert_eq!(host.active_document, None);
}

#[test]
fn retained_render_fanout_preserves_scope_and_freezes_membership_before_callbacks() {
    #[derive(Default)]
    struct Probe(Vec<(String, Option<String>, Option<String>)>);

    impl Probe {
        fn rendered(&self) -> Vec<(&str, Option<&str>, Option<&str>)> {
            self.0
                .iter()
                .map(|(view, context, session)| {
                    (view.as_str(), context.as_deref(), session.as_deref())
                })
                .collect()
        }
    }

    impl Extension for Probe {
        fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
            self.0.push((
                view.into(),
                host.current_context.as_deref().map(str::to_owned),
                host.session.clone(),
            ));
            if self.0.len() == 1 {
                host.activate_context("e");
            }
            Ok(())
        }
    }

    let mut host = Host::default();
    let mut probe = Probe::default();
    for (context, session) in [("a", "/one"), ("b", "/one"), ("e", "/two")] {
        host.contexts.insert(
            context.into(),
            Scope {
                session: Some(session.into()),
                ..Scope::default()
            },
        );
    }
    for (view, context) in [("e", "e"), ("d", "a"), ("c", "b"), ("b", "b"), ("a", "a")] {
        host.fixture_view(view, Surface::Page).context = context.into();
    }

    host.activate_context("a");
    host.render_all_from(&mut probe, Some("c"));
    let a = ("a", Some("a"), Some("/one"));
    let b = ("b", Some("b"), Some("/one"));
    let c = ("c", Some("b"), Some("/one"));
    let d = ("d", Some("a"), Some("/one"));
    assert_eq!(probe.rendered(), [c, a, b, d]);

    probe.0.clear();
    host.activate_context("a");
    host.render_visual_context(&mut probe, "a", Some("c"));
    assert_eq!(probe.rendered(), [a, d]);
}

#[test]
fn state_redraw_does_not_snapshot_hidden_panel_addresses() {
    #[derive(Default)]
    struct Probe {
        frames: usize,
        hidden_refs: usize,
        inspect: bool,
    }
    impl Extension for Probe {
        fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
            if self.inspect {
                assert_eq!(view, "a-visible");
                self.frames += 1;
                self.hidden_refs += host.routes.iter()
                    .filter(|(_, route)| route.hidden)
                    .map(|(id, _)| Arc::strong_count(id) - 1)
                    .sum::<usize>();
            }
            Ok(())
        }
    }
    let mut host = Host::default();
    let mut probe = Probe::default();
    for index in 0..128 {
        scoped_message(&mut host, &mut probe, json!({"type":"render","context":"window",
            "session_dir":"/chat","surface":"panel","view":format!("z-hidden-{index:03}"),
            "hidden":true}));
    }
    scoped_message(&mut host, &mut probe, json!({"type":"render","context":"window",
        "session_dir":"/chat","surface":"panel","view":"a-visible"}));
    probe.inspect = true;
    for n in 0..64 {
        scoped_message(&mut host, &mut probe, json!({"type":"session_update","context":"window",
            "session_dir":"/chat","update":{"type":"state","state":{"turn":n}}}));
    }
    assert_eq!(probe.frames, 64);
    assert_eq!(probe.hidden_refs, 0, "redraw snapshotted hidden view IDs");
    assert_eq!(host.routes.len(), 129, "hidden routes must stay mounted");
}

#[test]
fn hidden_panel_keeps_its_route_and_sequence_while_other_views_poll() {
    #[derive(Default)]
    struct Probe;
    impl Extension for Probe {
        fn poll(&self) -> Option<Duration> {
            Some(Duration::from_secs(5))
        }
        fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
            host.show(view, json!({"poll":host.is_poll_render()}));
            Ok(())
        }
    }
    let mut host = Host::default();
    let mut extension = instances::Instances::new(Probe);
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"hello","protocol":1,"server":{"origin":"http://fixture.invalid"}}),
    );
    let panel = json!({"type":"render","context":"left","view":"tree","surface":"panel","session_dir":"/s"});
    scoped_message(&mut host, &mut extension, panel.clone());
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"action","view":"tree","sequence":7,"action":"select"}),
    );
    host.sent.borrow_mut().clear();
    let mut hidden = panel.clone();
    hidden["hidden"] = json!(true);
    scoped_message(&mut host, &mut extension, hidden);
    assert!(host.poll(&extension).is_none());
    assert!(host.sent.borrow().is_empty());
    for (view, surface) in [("other-tree", "panel"), ("file", "document")] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"render","context":"right","view":view,"surface":surface,"session_dir":"/s"}),
        );
    }
    host.sent.borrow_mut().clear();
    host.render_poll_ready(&mut extension);
    assert_eq!(host.sent.borrow().len(), 2);
    assert!(
        host.sent
            .borrow()
            .iter()
            .all(|m| m["view"] != "tree" && m["root"]["poll"] == true)
    );
    host.sent.borrow_mut().clear();
    scoped_message(&mut host, &mut extension, panel);
    assert_eq!(host.sent.borrow().len(), 1);
    assert_eq!(host.sent.borrow()[0]["sequence"], 7);
    assert_eq!(host.sent.borrow()[0]["root"]["poll"], false);
}

#[test]
fn timer_renders_only_ready_polling_sessions_and_freezes_all_their_windows() {
    #[derive(Default)]
    struct TimerProbe {
        mode: String,
        poll_checks: std::cell::Cell<usize>,
        ready_checks: std::cell::Cell<usize>,
    }
    impl Extension for TimerProbe {
        fn poll(&self) -> Option<Duration> {
            let prior = self.poll_checks.get();
            self.poll_checks.set(prior + 1);
            match self.mode.as_str() {
                "/off" => None,
                "/hidden" if prior == 0 => Some(Duration::ZERO),
                "/hidden" | "/preview" | "/parked" => Some(Duration::from_millis(50)),
                "/waiting" => Some(Duration::from_secs(60)),
                _ => Some(Duration::from_secs(30)),
            }
        }
        fn poll_ready(&self) -> bool {
            self.ready_checks.set(self.ready_checks.get() + 1);
            matches!(self.mode.as_str(), "/one" | "/preview")
        }
        fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
            self.mode = host.session.clone().unwrap_or_default();
            host.send(json!({"view": view, "session_dir": self.mode,
                             "poll_checks": self.poll_checks.get(),
                             "ready_checks": self.ready_checks.get()}));
            Ok(())
        }
    }

    let mut host = Host::default();
    let mut extension = instances::Instances::new(TimerProbe::default());
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"hello", "protocol":1, "server":{"origin":"http://fixture.invalid"}}),
    );
    for (view, session, surface) in [
        ("a", "/one", "page"),
        ("b", "/one", "panel"),
        ("waiting", "/waiting", "page"),
        ("off", "/off", "page"),
        ("hidden", "/hidden", "panel"),
        ("preview", "/preview", "preview"),
        ("parked", "/parked", "popup"),
    ] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({
                "type":"render", "context":view, "view":view, "surface":surface,
                "session_dir": session,
            }),
        );
    }

    let mut hidden = json!({"type":"render", "context":"hidden", "view":"hidden",
                            "surface":"panel", "session_dir":"/hidden", "hidden":true});
    scoped_message(&mut host, &mut extension, hidden.clone());
    // Closing just the popup keeps the session instance alive.
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"close", "view":"parked"}),
    );
    extension.prune(&host);
    assert_eq!(extension.count(), 6);

    assert_eq!(host.poll(&extension), Some(Duration::from_secs(30)));
    host.sent.borrow_mut().clear();
    host.render_poll_ready(&mut extension);
    assert_eq!(
        *host.sent.borrow(),
        [
            json!({"view":"a","session_dir":"/one","poll_checks":2,"ready_checks":1}),
            json!({"view":"b","session_dir":"/one","poll_checks":2,"ready_checks":1}),
        ]
    );

    hidden["hidden"] = json!(false);
    scoped_message(&mut host, &mut extension, hidden.clone());
    // The hidden session's one-shot wake wasn't consumed by another view.
    assert_eq!(host.poll(&extension), Some(Duration::ZERO));
    assert_eq!(host.poll(&extension), Some(Duration::from_millis(50)));
    hidden["hidden"] = json!(true);
    scoped_message(&mut host, &mut extension, hidden);
    for view in ["a", "b", "waiting", "off"] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"close", "view":view}),
        );
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"close_context", "context":view}),
        );
        extension.prune(&host);
    }
    assert_eq!(host.poll(&extension), None);
    host.sent.borrow_mut().clear();
    host.render_poll_ready(&mut extension);
    assert!(host.sent.borrow().is_empty());
}

#[test]
fn two_windows_keep_session_instances_and_move_the_original_entries_buffer() {
    let mut host = Host::default();
    let mut extension = instances::Instances::new(ScopedProbe::default());
    for (context, session, view) in [
        ("a", "/one", "document:moved@1"),
        ("b", "/two", "document:other@2"),
    ] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"context","context":context,"workspace":"/workspace","session_dir":session}),
        );
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"session_snapshot","context":context,"session_dir":session,"state":{},"entries":vec![json!({"fixture":session});1000]}),
        );
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"render","context":context,"surface":"document","argument":"same-path","view":view,"session_dir":session}),
        );
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"action","view":view,"action":"draft","value":session,"sequence":1}),
        );
    }
    host.activate_context("a");
    let entries = host.entries.as_ptr();
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"render","context":"a","surface":"panel","view":"panel@3","session_dir":"/one"}),
    );
    host.activate_context("b");
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"context","context":"c","workspace":"/workspace","session_dir":"/one"}),
    );
    assert_eq!(
        host.entries.as_ptr(),
        entries,
        "detach must move/reuse the existing session buffer"
    );
    let closed_before = host
        .sent
        .borrow()
        .iter()
        .filter(|message| message["type"] == "closed_probe")
        .count();
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"rehost","view":"document:moved@1","context":"c"}),
    );
    assert_eq!(
        host.sent
            .borrow()
            .iter()
            .filter(|message| message["type"] == "closed_probe")
            .count(),
        closed_before
    );
    for (view, context, session) in [
        ("document:moved@1", "c", "/one"),
        ("panel@3", "a", "/one"),
        ("document:other@2", "b", "/two"),
    ] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"action","view":view,"action":"open","sequence":2}),
        );
        let sent = host.sent.borrow();
        let open = sent
            .iter()
            .rev()
            .find(|message| message["type"] == "open_document")
            .unwrap();
        assert_eq!(open["context"], context);
        assert_eq!(open["view"], view);
        let tree = sent
            .iter()
            .rev()
            .find(|message| message["type"] == "view" && message["view"] == view)
            .unwrap();
        assert!(
            tree["root"]["text"]
                .as_str()
                .unwrap()
                .contains(&format!("{session}:{session}:1000"))
        );
    }
    assert_eq!(
        extension.count(),
        2,
        "surfaces and windows do not create extra session instances"
    );
    for (view, context) in [("document:moved@1", "c"), ("panel@3", "a")] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"close","view":view}),
        );
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"close_context","context":context}),
        );
    }
    extension.prune(&host);
    assert_eq!(extension.count(), 1);
    assert!(!host.sessions.contains_key(&Some("/one".into())));
}

#[test]
fn settings_failure_and_late_ack_cannot_rollback_another_window_session() {
    let mut host = Host::default();
    host.features.insert("session.settings.v1".into());
    let mut extension = instances::Instances::new(ScopedProbe::default());
    let mut ids = Vec::new();
    for (context, session, view) in [("a", "/one", "panel@1"), ("b", "/two", "panel@2")] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"render","context":context,"view":view,"surface":"panel","session_dir":session}),
        );
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"action","view":view,"action":"setting","value":context,"sequence":1}),
        );
        ids.push(
            host.sent
                .borrow()
                .iter()
                .rev()
                .find(|message| message["type"] == "set_session")
                .unwrap()["id"]
                .clone(),
        );
    }
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"context","context":"c","workspace":"/workspace","session_dir":"/one"}),
    );
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"rehost","view":"panel@1","context":"c"}),
    );
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"close_context","context":"a"}),
    );
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"command_result","context":"a","id":ids[0],"session_dir":"/one","error":"denied","config":null}),
    );
    assert_eq!(host.command_error.as_deref(), Some("denied"));
    assert!(!host.contexts.contains_key("a"));
    assert!(host.pending.is_empty());
    host.activate_context("b");
    assert!(host.command_error.is_none());
    assert_eq!(host.pending.len(), 1);
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"context","context":"c","workspace":"/workspace","session_dir":"/two"}),
    );
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"command_result","context":"c","id":ids[0],"session_dir":"/one","error":"late old response","config":{"permission_mode":"wrong"}}),
    );
    assert!(host.command_error.is_none());
    assert_eq!(host.pending.len(), 1);
    assert!(host.state.is_none());
}

#[test]
fn two_pending_settings_survive_rehost_while_the_source_opens_another_session() {
    let mut host = Host::default();
    host.features.insert("session.settings.v1".into());
    let mut extension = instances::Instances::new(ScopedProbe::default());
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"render","context":"source","view":"moved","surface":"panel","session_dir":"/one"}),
    );
    let mut ids = Vec::new();
    for mode in ["auto", "plan"] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"action","view":"moved","action":"setting","value":mode,"sequence":ids.len() + 1}),
        );
        let messages = host.sent.borrow();
        let request = messages
            .iter()
            .rev()
            .find(|message| message["type"] == "set_session")
            .unwrap();
        assert_eq!(request["view"], "moved");
        ids.push(request["id"].clone());
    }
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"context","context":"destination","workspace":"/workspace","session_dir":"/one"}),
    );
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"rehost","view":"moved","context":"destination"}),
    );
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"context","context":"source","workspace":"/workspace","session_dir":"/two"}),
    );
    for (index, mode) in ["auto", "plan"].into_iter().enumerate() {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"command_result","context":"destination","id":ids[index],"session_dir":"/one","config":{"permission_mode":mode},"error":null}),
        );
        assert_eq!(host.session.as_deref(), Some("/one"));
        assert_eq!(host.pending.len(), 1 - index);
        assert_eq!(
            host.state.as_ref().unwrap()["config"]["permission_mode"],
            mode
        );
        if index == 0 {
            assert_eq!(host.setting_value("mode"), Some(json!("plan")));
        }
        host.activate_context("source");
        assert_eq!(host.session.as_deref(), Some("/two"));
        assert!(host.pending.is_empty());
        assert!(host.state.is_none());
        assert!(host.command_error.is_none());
    }
}

#[test]
fn protocol_four_requires_context_and_echoes_content_source_revision() {
    let (mut host, mut extension) = (Host::default(), ContentProbe::default());
    assert!(
        host.handle(
            &mut extension,
            json!({"type":"render","view":"x","surface":"panel"})
        )
        .is_err()
    );
    for (source, revision, kind) in [("one", 7, "view"), ("invalid", 9, "content_error")] {
        scoped_message(
            &mut host,
            &mut extension,
            json!({"type":"render","context":"a","view":"content:opaque@1","surface":"content","session_dir":"/one","content":{"language":"fixture","source":source,"context":{"theme":{"foreground":"#fff"}},"source_revision":revision}}),
        );
        assert_eq!(last(&host)["type"], kind);
        assert_eq!(last(&host)["source_revision"], revision);
    }
}

#[test]
fn a_context_announcement_keeps_the_configured_instance_until_its_first_surface() {
    let mut host = Host::default();
    let mut extension = instances::Instances::new(ScopedProbe {
        draft: "configured".into(),
    });
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"context","context":"a","workspace":"/workspace","session_dir":"/one"}),
    );
    extension.prune(&host);
    scoped_message(
        &mut host,
        &mut extension,
        json!({"type":"render","context":"a","surface":"panel","view":"panel@1","session_dir":"/one"}),
    );
    assert!(
        last(&host)["root"]["text"]
            .as_str()
            .unwrap()
            .contains("configured")
    );
    assert!(
        host.handle(&mut extension, json!({"type":"hello","protocol":3}))
            .is_err()
    );
}
#[test]
fn shared_preference_invalidation_requires_host_support_and_sends_no_session_payload() {
    let mut host = super::Host::default();
    assert!(host.invalidate_content().is_err());
    assert!(host.sent.borrow().is_empty());
    host.features
        .insert("surfaces.content.invalidate.v1".into());
    host.invalidate_content().unwrap();
    assert_eq!(
        *host.sent.borrow(),
        vec![serde_json::json!({"type": "invalidate_content"})]
    );
}

#[test]
fn generic_surface_invalidation_is_explicit_and_independent_of_content_capability() {
    let host = Host::default();
    assert!(host.invalidate_surfaces().is_err());
    assert!(host.sent.borrow().is_empty());
    let mut host = host;
    host.features.insert("surfaces.invalidate.v1".into());
    host.invalidate_surfaces().unwrap();
    assert_eq!(
        *host.sent.borrow(),
        vec![json!({"type":"invalidate_surfaces"})]
    );
    assert!(host.invalidate_content().is_err());
}

#[test]
fn command_result_moves_the_addressed_config_and_keeps_existing_reply_semantics() {
    let (mut host, mut extension) = (Host::default(), Flaky::default());
    host.features.insert("session.settings.v1".into());
    host.session = Some("/one".into());
    host.state = Some(json!({"config":{"profile":"before"},"other":[1,2]}));
    host.current_context = Some("fixture".into());
    host.contexts.insert(
        "fixture".into(),
        Scope {
            session: host.session.clone(),
            ..Scope::default()
        },
    );

    let reply = |session: &str, id: &str, config: Option<Value>, error: Option<&str>| {
        let mut value = json!({"type":"command_result","context":"fixture","id":id,
                               "session_dir":session,"error":error});
        if let Some(config) = config {
            value["config"] = config;
        }
        value
    };
    host.set_session("mode", json!("plan")).unwrap();
    let accepted = last(&host).str("id").to_owned();
    host.set_session("model", json!("later")).unwrap();
    let waiting = last(&host).str("id").to_owned();
    host.command_error = Some("previous".into());
    let config = json!({
        "profile":"Пример λ",
        "model":{"provider":"fixture","name":"example"},
        "model_options":[{"provider":"fixture","name":"example","label":"Пример"}],
        "session_settings":[{"id":"fixture.unknown","control":{"type":"future",
            "z":[null,u64::MAX,-0.0],"a":false}}],
        "registered_tools":[{"name":"fixture","description":"Synthetic metadata"}],
        "permission_mode":"plan"
    });
    let expected = config.to_string();
    let profile = config["profile"].as_str().unwrap().as_ptr();
    host.handle(&mut extension, reply("/one", &accepted, Some(config), None))
        .unwrap();
    assert!(host.command_error.is_none());
    assert_eq!(host.pending.len(), 1);
    assert_eq!(host.pending.iter().next().unwrap().0, waiting);
    let active = host.state.as_ref().unwrap();
    assert_eq!(active["config"].to_string(), expected);
    assert_eq!(
        active["config"]["profile"].as_str().unwrap().as_ptr(),
        profile
    );
    assert_eq!(active["other"], json!([1, 2]));

    host.handle(
        &mut extension,
        reply(
            "/other",
            &waiting,
            Some(json!({"profile":"other"})),
            Some("foreign"),
        ),
    )
    .unwrap();
    assert!(host.command_error.is_none());
    assert_eq!(host.pending.len(), 1);
    assert_eq!(host.state.as_ref().unwrap()["config"].to_string(), expected);

    host.handle(
        &mut extension,
        reply("/one", &waiting, Some(Value::Null), Some("denied")),
    )
    .unwrap();
    assert!(host.pending.is_empty());
    assert_eq!(host.command_error.as_deref(), Some("denied"));
    assert_eq!(host.state.as_ref().unwrap()["config"].to_string(), expected);
    host.handle(&mut extension, reply("/one", "old-id", None, None))
        .unwrap();
    assert!(host.command_error.is_none());
    assert_eq!(host.state.as_ref().unwrap()["config"].to_string(), expected);

    // Existing SDK accepts any non-null value addressed to its current session.
    let opaque = json!(["fixture", {"z":null,"a":true}]);
    host.handle(
        &mut extension,
        reply("/one", "old-id", Some(opaque.clone()), None),
    )
    .unwrap();
    assert_eq!(
        host.state.as_ref().unwrap()["config"].to_string(),
        opaque.to_string()
    );
}

#[test]
fn render_and_close_share_a_scoped_address_and_restore_the_outer_action() {
    struct Failing;
    impl Extension for Failing {
        fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
            assert_eq!(host.current_view(), Some(view));
            assert_eq!(host.rendering_view(), Some(view));
            host.open_document("render.txt", false, false);
            panic!("fixture render failure");
        }

        fn closed(&mut self, host: &mut Host, view: &str) {
            assert_eq!(host.current_view(), Some(view));
            assert_eq!(host.rendering_view(), None);
            host.open_document("close.txt", false, false);
        }
    }

    let mut host = Host::default();
    host.contexts.insert("a".into(), Scope::default());
    host.contexts.insert("b".into(), Scope::default());
    host.activate_context("a");
    host.fixture_view("inner", Surface::Page).context = "b".into();
    let outer = Arc::<str>::from("outer");
    host.with_callback(
        Some(Callback::Action {
            view: Arc::clone(&outer),
            visual_write: true,
        }),
        |host| {
            host.render_view(&mut Failing, "inner");
            assert_eq!(host.current_view(), Some("outer"));
            assert_eq!(host.rendering_view(), None);
            // Render's route selection survives, even though the callback
            // address is restored to the outside action.
            assert_eq!(host.current_context.as_deref(), Some("b"));
            host.close_callback(&mut Failing, "inner");
            assert!(matches!(&host.callback,
                Some(Callback::Action { view, visual_write: true }) if Arc::ptr_eq(view, &outer)));
        },
    );
    assert!(host.current_view().is_none());
    let frames = host.sent.borrow();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["view"], "inner");
    assert_eq!(frames[0]["argument"], "render.txt");
    assert_eq!(frames[0]["context"], "b");
    assert_eq!(frames[1]["type"], "view");
    assert_eq!(frames[2]["view"], "inner");
    assert_eq!(frames[2]["argument"], "close.txt");
    assert_eq!(frames[2]["context"], "b");
}

#[test]
fn projected_null_to_null_splices_keep_the_mounted_entries_revision() {
    fn keep_tool_projection(_: &mut [Value]) {}
    let mut host = Host {
        // The stock Plan worker opts into an index-preserving projection
        // and Desktop sends null for updates of unrelated visible tools.
        project_session_entries: Some(keep_tool_projection),
        ..Host::default()
    };
    let mut extension = Flaky::default();
    host.handle(
        &mut extension,
        json!({"type":"session_snapshot","context":"window","session_dir":"/chat",
            "state":{},"entries":vec![Value::Null;50_000]}),
    )
    .unwrap();
    host.handle(
        &mut extension,
        json!({"type":"render","context":"window","session_dir":"/chat",
            "view":"plan","surface":"popup"}),
    )
    .unwrap();
    let update = |start, removed, entries| json!({
        "type":"session_update","context":"window","session_dir":"/chat",
        "update":{"type":"entries","start":start,"removed":removed,"entries":entries}
    });
    let installed = host.mounted_entries_epoch();
    let event = host.session_event_epoch();
    let draws = host.sent.borrow().len();
    let mut invalidations = 0;
    for index in 49_936..50_000 {
        let old = host.mounted_entries_epoch();
        host.handle(&mut extension, update(index, 1, json!([null]))).unwrap();
        invalidations += usize::from(old != host.mounted_entries_epoch());
    }
    eprintln!("{invalidations} projection revisions for 64 unchanged tool slots");
    assert_eq!(invalidations, 0);
    assert_eq!(host.mounted_entries_epoch(), installed);
    assert_eq!(
        host.session_event_epoch(),
        event + 64,
        "metadata still reaches retries"
    );
    assert_eq!(
        host.sent.borrow().len(),
        draws + 64,
        "package callbacks are preserved"
    );

    host.handle(&mut extension, update(49_999, 1, json!([{"role":"user"}])))
        .unwrap();
    let changed = host.mounted_entries_epoch();
    assert_ne!(changed, installed);
    host.handle(&mut extension, update(50_000, 0, json!([null]))).unwrap();
    assert_ne!(host.mounted_entries_epoch(), changed, "new slots are real edits");
    assert_eq!(host.entries.len(), 50_001);
}

#[test]
fn an_inert_projected_null_tail_keeps_entry_caches_and_advances_input() {
    let mut host = Host {
        project_session_entries: Some(|_| {}),
        ignores_projected_null_tail: true,
        ..Host::default()
    };
    let mut extension = Flaky::default();
    host.handle(
        &mut extension,
        json!({
            "type":"session_snapshot","context":"window","session_dir":"/chat",
            "state":{}, "entries":vec![Value::Null;50_000]
        }),
    )
    .unwrap();
    host.handle(
        &mut extension,
        json!({"type":"render","context":"window",
        "session_dir":"/chat","view":"plan","surface":"popup"}),
    )
    .unwrap();
    let update = |start, removed, entries| {
        json!({
            "type":"session_update","context":"window","session_dir":"/chat",
            "update":{"type":"entries","start":start,"removed":removed,"entries":entries}
        })
    };
    let installed = host.mounted_entries_epoch();
    let event = host.session_event_epoch();
    let draws = host.sent.borrow().len();
    let mut invalidations = 0;
    for n in 0..128 {
        let before = host.mounted_entries_epoch();
        host.handle(&mut extension, update(50_000 + n, 0, json!([null])))
            .unwrap();
        invalidations += usize::from(before != host.mounted_entries_epoch());
    }
    assert_eq!(host.entries.len(), 50_128);
    assert_eq!(
        invalidations, 0,
        "each null appended invalidated the whole entries cache"
    );
    assert_eq!(host.mounted_entries_epoch(), installed);
    assert_eq!(host.session_event_epoch(), event + 128);
    assert_eq!(host.sent.borrow().len(), draws + 128);

    host.handle(&mut extension, update(50_000, 128, json!([])))
        .unwrap();
    assert_eq!(host.entries.len(), 50_000);
    assert_eq!(host.mounted_entries_epoch(), installed);
    host.handle(&mut extension, update(50_000, 0, json!([{"role":"user"}])))
        .unwrap();
    let changed = host.mounted_entries_epoch();
    assert_ne!(changed, installed);
    // This insertion shifts the user row's index, unlike an append.
    host.handle(&mut extension, update(49_999, 0, json!([null])))
        .unwrap();
    assert_ne!(host.mounted_entries_epoch(), changed);
    assert_eq!(host.entries[50_001]["role"], "user");
}
