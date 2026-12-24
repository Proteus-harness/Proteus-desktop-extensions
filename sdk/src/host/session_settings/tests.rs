use super::*;
use crate::host::scopes::Scope;
use serde_json::json;

fn owners(host: &Host) -> impl Iterator<Item = &PendingSettings> {
    std::iter::once(&host.pending).chain(host.sessions.values().map(SessionContext::pending))
}

// The previous admission path is the oracle: serialize every queued tuple,
// including the slice punctuation of each empty or parked session.
fn previous_budget(host: &Host, kind: &str, value: &Value) -> io::Result<usize> {
    let mut counter =
        EncodedByteBudget::new(64, 1024 * 1024, "pending session settings exceed 1 MiB");
    let mut count = 0usize;
    for pending in owners(host) {
        count = count.saturating_add(pending.len());
        if count >= 128 {
            return Err(io::Error::other("too many pending session settings"));
        }
        let requests: Vec<_> = pending.iter().collect();
        let encoded = serde_json::to_vec(&requests).unwrap();
        assert_eq!(pending.encoded_bytes(), encoded.len());
        std::io::Write::write_all(&mut counter, &encoded)?;
    }
    let before = counter.bytes();
    serde_json::to_writer(&mut counter, &(kind, value))?;
    Ok(counter.bytes() - before)
}

fn verify(host: &Host, kind: &str, value: &Value) {
    assert_eq!(
        settings_budget(owners(host), kind, value).map_err(|error| error.to_string()),
        previous_budget(host, kind, value).map_err(|error| error.to_string()),
    );
}

fn fixture() -> Host {
    let mut host = Host::default();
    host.features.insert("session.settings.v1".into());
    host.session = Some("/one".into());
    host
}

#[test]
fn cached_sizes_follow_acks_session_moves_and_pruned_owners() {
    let mut host = fixture();
    let probe = json!({"unknown":[null, true, u64::MAX, -0.0, "\u{0}\n\\\"Ж🦀"]});
    let mut ids = Vec::new();
    for (session, sequence) in [("/one", 9), ("/two", 99), ("/three", 999)] {
        host.activate_session(Some(session.into()));
        host.counter = sequence;
        host.contexts.insert(
            session.into(),
            Scope {
                session: Some(session.into()),
                ..Scope::default()
            },
        );
        for index in 0..12 {
            verify(&host, "key\n\"🦀", &probe);
            host.set_session("key\n\"🦀", json!({"index":index,"value":probe}))
                .unwrap();
            ids.push((session, format!("setting-{}", host.counter)));
            verify(&host, "next", &probe);
        }
    }

    // A result for another session cannot free this request. Active and parked
    // owners release the same exact bytes, including duplicate/late results.
    host.acknowledge(Some("/three"), &ids[0].1);
    verify(&host, "next", &probe);
    for (session, id) in ids.iter().step_by(2) {
        host.acknowledge(Some(session), id);
        verify(&host, "next", &probe);
        host.acknowledge(Some(session), id);
        verify(&host, "next", &probe);
    }
    for session in ["/one", "/two", "/three", "/one"] {
        host.activate_session(Some(session.into()));
        verify(&host, "next", &probe);
    }
    host.close_context("/two");
    host.prune_sessions();
    assert!(!host.sessions.contains_key(&Some("/two".into())));
    verify(&host, "next", &probe);

    // Closing every owner drops both the requests and their accounting. There
    // is no separate global total left behind by an aborted host/session.
    host.close_context("/one");
    host.close_context("/three");
    host.prune_sessions();
    assert!(host.pending.is_empty());
    assert!(host.sessions.is_empty());
    verify(&host, "next", &probe);
}

#[test]
fn exact_byte_and_count_boundaries_match_previous_admission_without_side_effects() {
    for parked in [false, true] {
        let mut host = fixture();
        if parked {
            host.set_session("first", json!(["\n\u{0}Ж🦀", false]))
                .unwrap();
            host.activate_session(Some("/two".into()));
            host.set_session("second", json!({"value":u64::MAX}))
                .unwrap();
            // Retain a third empty owner's [] in the old budget formula.
            host.activate_session(Some("/three".into()));
        }
        let kind = "\"boundary\n";
        let body = |padding: usize| {
            let mut value = json!({"escaped":"\u{0}\\Ж🦀", "padding":null});
            value["padding"] = Value::String("x".repeat(padding));
            value
        };
        let queued: usize = owners(&host)
            .map(|pending| {
                serde_json::to_vec(&pending.iter().collect::<Vec<_>>())
                    .unwrap()
                    .len()
            })
            .sum();
        let fixed = serde_json::to_vec(&(kind, body(0))).unwrap().len();
        let remaining = 1024 * 1024 - 64 - queued - fixed;
        let accepted = body(remaining);
        let rejected = body(remaining + 1);
        verify(&host, kind, &accepted);
        verify(&host, kind, &rejected);
        assert!(settings_budget(owners(&host), kind, &accepted).is_ok());
        let before = (host.counter, host.sent.borrow().len(), host.pending.len());
        host.command_error = Some("previous result".into());
        assert!(host.set_session(kind, rejected).is_err());
        assert_eq!(
            before,
            (host.counter, host.sent.borrow().len(), host.pending.len())
        );
        assert_eq!(host.command_error.as_deref(), Some("previous result"));
        host.set_session(kind, accepted).unwrap();
        verify(&host, "next", &Value::Null);
        let id = format!("setting-{}", host.counter);
        let session = host.session.clone();
        host.acknowledge(session.as_deref(), &id);
        verify(&host, "next", &Value::Null);
    }

    let mut host = fixture();
    for _ in 0..128 {
        verify(&host, "mode", &json!("plan"));
        host.set_session("mode", json!("plan")).unwrap();
    }
    verify(&host, "mode", &json!("normal"));
    assert!(host.set_session("mode", json!("normal")).is_err());
    host.acknowledge(Some("/one"), "setting-1");
    verify(&host, "mode", &json!("normal"));
    host.set_session("mode", json!("normal")).unwrap();
}

#[test]
fn failed_command_results_release_only_the_addressed_requests() {
    struct Idle;
    impl crate::Extension for Idle {
        fn render(&mut self, _: &mut Host, _: &str, _: crate::Surface, _: Option<&str>) -> Result {
            Ok(())
        }
    }
    let mut host = fixture();
    let mut extension = Idle;
    for session in ["/one", "/two"] {
        host.handle(
            &mut extension,
            json!({"type":"context", "context":session, "session_dir":session}),
        )
        .unwrap();
        host.set_session("mode", json!(session)).unwrap();
    }
    // The first session is parked. Its rejected/cancelled command must release
    // accounting just as a successful result would, leaving the other intact.
    host.handle(
        &mut extension,
        json!({"type":"command_result", "context":"/two", "session_dir":"/one",
            "id":"setting-1", "error":"cancelled fixture request"}),
    )
    .unwrap();
    assert_eq!(host.pending.len(), 1);
    assert!(host.command_error.is_none());
    verify(&host, "next", &Value::Null);
    host.handle(
        &mut extension,
        json!({"type":"command_result", "context":"/two", "session_dir":"/two",
            "id":"setting-2", "error":"fixture failure"}),
    )
    .unwrap();
    assert!(host.pending.is_empty());
    assert_eq!(host.command_error.as_deref(), Some("fixture failure"));
    verify(&host, "next", &Value::Null);
}

#[test]
fn late_rejection_refreshes_only_surviving_views_and_restores_the_routed_window() {
    struct Probe;
    impl crate::Extension for Probe {
        fn render(
            &mut self,
            host: &mut Host,
            view: &str,
            _: crate::Surface,
            _: Option<&str>,
        ) -> Result {
            host.send(json!([
                view,
                host.session,
                host.setting_value_ref("mode"),
                host.command_error
            ]));
            Ok(())
        }
    }
    let mut host = fixture();
    let mut extension = Probe;
    for context in ["right", "left"] {
        host.handle(
            &mut extension,
            json!({"type":"render","view":context,"surface":"panel",
            "context":context,"session_dir":"/one"}),
        )
        .unwrap();
    }
    host.set_session("mode", json!("first")).unwrap();
    host.set_session("mode", json!("second")).unwrap();
    host.handle(
        &mut extension,
        json!({"type":"context","context":"left",
        "workspace":"/new","session_dir":"/two"}),
    )
    .unwrap();
    host.set_session("mode", json!("other")).unwrap();
    host.sent.borrow_mut().clear();
    let rejected = |id| {
        json!({"type":"command_result","context":"left","session_dir":"/one",
        "id":id,"error":"denied","config":{"ignored":true}})
    };
    host.handle(&mut extension, rejected("setting-3")).unwrap();
    assert!(host.sent.borrow().is_empty());
    host.handle(&mut extension, rejected("setting-2")).unwrap();
    assert_eq!(
        &*host.sent.borrow(),
        &[json!(["right", "/one", "first", null])]
    );
    assert_eq!(host.current_context.as_deref(), Some("left"));
    assert_eq!(host.workspace.as_deref(), Some("/new"));
    assert_eq!(host.session.as_deref(), Some("/two"));
    assert_eq!(host.setting_value("mode"), Some(json!("other")));
    assert!(host.command_error.is_none());
    assert!(host.state.is_none());
    host.handle(&mut extension, rejected("setting-2")).unwrap();
    assert_eq!(host.sent.borrow().len(), 1);
    host.activate_context("right");
    assert!(host.state.is_none());
    verify(&host, "next", &Value::Null);
}

#[test]
fn queued_setting_discards_caller_reservations_and_matches_the_sent_frame() {
    let mut host = fixture();
    let mut key = String::with_capacity(16384);
    key.push_str("choice");
    let mut text = String::with_capacity(65536);
    text.push_str("режим");
    let mut items = Vec::with_capacity(4096);
    items.extend([Value::String(text), Value::Null]);
    let mut fields = serde_json::Map::with_capacity(1024);
    fields.insert(key, Value::Array(items));
    host.set_session("mode", Value::Object(fields)).unwrap();
    let pending = host.pending_setting("mode").unwrap();
    assert_eq!(pending, &json!({"choice":["режим",null]}));
    assert_eq!(
        host.sent.borrow()[0],
        json!({
            "type":"set_session", "context":null, "view":null, "id":"setting-1",
            "session_dir":"/one", "setting":{"id":"mode", "value":pending}
        })
    );
    let (key, value) = pending.as_object().unwrap().iter().next().unwrap();
    assert_eq!(key.capacity(), key.len());
    let items = value.as_array().unwrap();
    assert_eq!(items.capacity(), items.len());
    let Value::String(text) = &items[0] else {
        unreachable!()
    };
    assert_eq!(text.capacity(), text.len());
}

#[test]
fn individually_oversized_setting_is_not_a_retryable_admission_failure() {
    let mut host = fixture();
    let before = (host.counter, host.sent.borrow().len(), host.pending.len());
    let error = host
        .set_session("preset", Value::String("x".repeat(1024 * 1024)))
        .unwrap_err();
    assert_eq!(error.to_string(), "pending session settings exceed 1 MiB");
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::Other
    );
    assert_eq!(before, (host.counter, host.sent.borrow().len(), host.pending.len()));
}
