use super::*;

struct Fixture(&'static str);

impl Extension for Fixture {
    fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
        if self.0.starts_with("raw") {
            // Deliberately use the public immutable low-level API, without show*.
            let host: &Host = host;
            let target = if self.0 == "raw-other" {
                "content:other"
            } else {
                view
            };
            let mut message = if self.0 == "raw-error" {
                json!({"type":"content_error", "view":target, "error":"raw failure"})
            } else {
                json!({"type":"view", "view":target, "root":ui::text("raw"), "keys":{"enter":"go"}})
            };
            message["session_dir"] = json!(host.session);
            message["source_revision"] = json!(
                host.content(view)
                    .and_then(|content| content.source_revision)
            );
            if matches!(self.0, "raw-token" | "raw-other") {
                message["content_render"] = json!({"request_id":"forged"});
            }
            host.send(message);
            return Ok(());
        }
        if self.0 == "none" {
            return Ok(());
        }
        host.show(view, ui::text("first"));
        match self.0 {
            "many" => host.show(view, ui::text("second")),
            "error" => bail!("deliberate render error"),
            "panic" => panic!("deliberate render panic"),
            "other" => host.show("content:other", ui::text("other")),
            _ => {}
        }
        Ok(())
    }
}

fn hello(host: &mut Host, fixture: &mut Fixture, advertised: bool) {
    host.handle(
        fixture,
        json!({"type":"hello", "protocol":1,
        "features":if advertised { vec![FEATURE] } else { vec![] },
        "workspace":"/fixture", "server":{"origin":"", "token":""}}),
    )
    .unwrap();
}

fn render(id: Option<&str>, revision: u64) -> Value {
    let mut frame = json!({"type":"render", "context":"fixture", "surface":"content",
        "view":"content:one", "session_dir":"/session", "content":{
            "language":"markdown", "source":"synthetic **source**", "context":{},
            "source_revision":revision}});
    if let Some(id) = id {
        frame["render_request_id"] = json!(id);
    }
    frame
}

fn enable(host: &mut Host, fixture: &mut Fixture) {
    hello(host, fixture, true);
    host.handle(
        fixture,
        json!({"type":"enable_content_render_ack", "nonce":"barrier"}),
    )
    .unwrap();
    host.sent.borrow_mut().clear();
}

fn frames(host: &Host) -> Vec<Value> {
    host.sent.borrow().clone()
}

#[test]
fn only_handshake_and_negotiated_envelope_errors_stop_the_peer() {
    let (mut host, mut fixture) = (Host::default(), Fixture("one"));
    for kind in [
        "hello",
        "enable_content_render_ack",
        "close",
        "action",
        "event",
        "render",
    ] {
        let failure = host.handle(&mut fixture, json!({"type":kind})).unwrap_err();
        assert_eq!(
            failure.fatal,
            matches!(kind, "hello" | "enable_content_render_ack")
        );
    }
    enable(&mut host, &mut fixture);
    let fatal =
        |host: &mut Host, message| host.handle(&mut Fixture("one"), message).unwrap_err().fatal;
    assert!(fatal(&mut host, render(None, 1)));
    assert!(fatal(
        &mut host,
        json!({"type":"render", "render_request_id":null})
    ));
    assert!(!fatal(
        &mut host,
        json!({"type":"render", "surface":"panel"})
    ));
}

#[test]
fn old_desktop_gets_exact_legacy_envelopes_and_no_new_messages() {
    let mut host = Host::default();
    let mut fixture = Fixture("many");
    hello(&mut host, &mut fixture, false);
    assert!(frames(&host).is_empty());
    host.handle(&mut fixture, render(None, 7)).unwrap();
    let sent = frames(&host);
    assert_eq!(sent.len(), 2);
    for frame in sent {
        assert_eq!(frame["type"], "view");
        assert_eq!(frame["source_revision"], 7);
        assert!(frame.get("content_render").is_none());
        assert!(frame.get("render_request_id").is_none());
    }
    assert!(
        host.handle(
            &mut fixture,
            json!({"type":"enable_content_render_ack", "nonce":"unoffered"})
        )
        .is_err()
    );
}

#[test]
fn offer_does_not_change_wire_until_fifo_barrier_is_handled() {
    let mut host = Host::default();
    let mut fixture = Fixture("one");
    hello(&mut host, &mut fixture, true);
    host.handle(&mut fixture, render(None, 7)).unwrap();
    host.handle(
        &mut fixture,
        json!({"type":"enable_content_render_ack", "nonce":"fifo"}),
    )
    .unwrap();
    host.handle(&mut fixture, render(Some("first-request"), 7))
        .unwrap();
    let sent = frames(&host);
    assert_eq!(
        sent.iter()
            .map(|frame| frame.str("type"))
            .collect::<Vec<_>>(),
        [
            "capabilities",
            "view",
            "content_render_ack_ready",
            "view",
            "render_done"
        ]
    );
    assert!(sent[1].get("content_render").is_none());
    assert_eq!(sent[2]["nonce"], "fifo");
    assert_eq!(sent[3]["content_render"]["request_id"], "first-request");
    assert_eq!(sent[4]["render_request_id"], "first-request");
}

#[test]
fn each_handler_completes_once_after_zero_many_error_or_panicking_roots() {
    for (mode, roots, outcome) in [
        ("none", 0, "declined"),
        ("many", 2, "complete"),
        ("error", 1, "error"),
        ("panic", 1, "error"),
    ] {
        let mut host = Host::default();
        let mut fixture = Fixture(mode);
        enable(&mut host, &mut fixture);
        host.handle(&mut fixture, render(Some("request"), 7))
            .unwrap();
        let sent = frames(&host);
        assert_eq!(
            sent.iter()
                .filter(|frame| frame.str("type") == "view")
                .count(),
            roots
        );
        assert_eq!(
            sent.iter()
                .filter(|frame| frame.str("type") == "render_done")
                .count(),
            1
        );
        assert_eq!(sent.last().unwrap()["outcome"], outcome);
        assert_eq!(sent.last().unwrap()["session_dir"], "/session");
        for frame in &sent[..sent.len() - 1] {
            assert_eq!(frame["content_render"]["request_id"], "request");
            assert_eq!(frame["source_revision"], 7);
        }
    }
}

#[test]
fn validation_failure_still_completes_the_captured_request() {
    for invalid in ["content", "context", "surface"] {
        let mut host = Host::default();
        let mut fixture = Fixture("one");
        enable(&mut host, &mut fixture);
        let mut message = render(Some("bad-input"), 9);
        message[invalid] = Value::Null;
        host.handle(&mut fixture, message).unwrap();
        let sent = frames(&host);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["type"], "content_error");
        assert_eq!(sent[0]["content_render"]["request_id"], "bad-input");
        assert_eq!(sent[1]["type"], "render_done");
        assert_eq!(sent[1]["outcome"], "error");
    }
}

#[test]
fn rehost_refresh_and_closed_view_do_not_reuse_the_last_request_id() {
    let mut host = Host::default();
    let mut fixture = Fixture("one");
    enable(&mut host, &mut fixture);
    host.handle(&mut fixture, render(Some("A"), 7)).unwrap();
    host.sent.borrow_mut().clear();
    host.handle(
        &mut fixture,
        json!({"type":"rehost", "view":"content:one", "context":"fixture"}),
    )
    .unwrap();
    host.render_all(&mut fixture);
    let sent = frames(&host);
    assert_eq!(sent.len(), 2);
    assert!(
        sent.iter()
            .all(|frame| frame["content_render"] == json!({"request_id":null}))
    );
    host.handle(&mut fixture, json!({"type":"close", "view":"content:one"}))
        .unwrap();
    assert!(!host.routes.contains_key("content:one"));
    host.sent.borrow_mut().clear();
    host.render_all(&mut fixture);
    assert!(frames(&host).is_empty());
    host.handle(&mut fixture, render(Some("B"), 7)).unwrap();
    assert_eq!(frames(&host).last().unwrap()["render_request_id"], "B");
}

#[test]
fn showing_another_view_never_borrows_the_addressed_request_token() {
    let mut host = Host::default();
    let mut fixture = Fixture("other");
    enable(&mut host, &mut fixture);
    host.fixture_view("content:other", Surface::Content);
    host.handle(&mut fixture, render(Some("one-only"), 7))
        .unwrap();
    let sent = frames(&host);
    let other = sent
        .iter()
        .find(|frame| frame["view"] == "content:other")
        .unwrap();
    assert_eq!(other["content_render"], json!({"request_id":null}));
    assert_eq!(sent.last().unwrap()["render_request_id"], "one-only");
}

#[test]
fn malformed_request_identity_is_a_protocol_failure_without_guessed_completion() {
    let mut host = Host::default();
    let mut fixture = Fixture("one");
    enable(&mut host, &mut fixture);
    for id in ["", "\n", &"x".repeat(129)] {
        assert!(host.handle(&mut fixture, render(Some(id), 7)).is_err());
    }
    assert!(host.handle(&mut fixture, render(None, 7)).is_err());
    assert!(frames(&host).is_empty());
}

#[test]
fn public_raw_send_retains_legacy_shape_and_records_modern_completion() {
    for modern in [false, true] {
        let mut host = Host::default();
        let mut fixture = Fixture("raw");
        if modern {
            enable(&mut host, &mut fixture);
        } else {
            hello(&mut host, &mut fixture, false);
        }
        host.handle(&mut fixture, render(modern.then_some("raw-request"), 7))
            .unwrap();
        let sent = frames(&host);
        assert_eq!(sent[0]["root"], ui::text("raw"));
        assert_eq!(sent[0]["keys"], json!({"enter":"go"}));
        assert_eq!(sent.len(), if modern { 2 } else { 1 });
        if modern {
            assert_eq!(sent[0]["content_render"]["request_id"], "raw-request");
            assert_eq!(sent[1]["outcome"], "complete");
        } else {
            assert!(sent[0].get("content_render").is_none());
        }
    }
}

#[test]
fn raw_error_and_foreign_output_use_current_causality_instead_of_caller_tokens() {
    for (mode, outcome) in [
        ("raw-error", "error"),
        ("raw-token", "complete"),
        ("raw-other", "declined"),
    ] {
        let mut host = Host::default();
        let mut fixture = Fixture(mode);
        enable(&mut host, &mut fixture);
        host.fixture_view("content:other", Surface::Content);
        host.handle(&mut fixture, render(Some("actual"), 7))
            .unwrap();
        let sent = frames(&host);
        assert_eq!(sent.last().unwrap()["outcome"], outcome);
        assert_eq!(sent.last().unwrap()["render_request_id"], "actual");
        if mode == "raw-other" {
            // changed_session also renders the other retained view. Neither
            // that callback nor the requester's raw cross-view output owns A.
            for foreign in sent.iter().filter(|frame| frame["view"] == "content:other") {
                assert_eq!(foreign["content_render"], json!({"request_id":null}));
            }
            let declined = sent
                .iter()
                .find(|frame| frame["type"] == "content_error")
                .unwrap();
            assert_eq!(declined["view"], "content:one");
            assert_eq!(declined["content_render"]["request_id"], "actual");
        } else {
            assert_eq!(sent[0]["content_render"]["request_id"], "actual");
        }
    }
}

#[test]
fn tracked_render_after_a_nested_address_restores_the_outer_render_phase() {
    let mut host = Host::default();
    let mut fixture = Fixture("panic");
    enable(&mut host, &mut fixture);
    let outer = Arc::<str>::from("outer");
    host.callback = Some(Callback::Render(Arc::clone(&outer)));
    host.handle(&mut fixture, render(Some("nested"), 3))
        .unwrap();
    assert_eq!(host.current_view(), Some("outer"));
    assert_eq!(host.rendering_view(), Some("outer"));
    assert!(matches!(&host.callback, Some(Callback::Render(view)) if Arc::ptr_eq(view, &outer)));
    assert!(host.content_requests.active.is_none());
    let frames = frames(&host);
    assert_eq!(frames.last().unwrap()["type"], "render_done");
    assert_eq!(frames.last().unwrap()["render_request_id"], "nested");
    assert_eq!(frames.last().unwrap()["outcome"], "error");
}

#[test]
fn addressed_publications_read_metadata_from_the_live_route() {
    let mut host = Host::default();
    let mut fixture = Fixture("one");
    enable(&mut host, &mut fixture);
    host.handle(&mut fixture, render(Some("first"), 7)).unwrap();
    host.routes.get_mut("content:one").unwrap().sequence = 19;
    host.sent.borrow_mut().clear();

    // The next callback uses the same route and its action sequence, but a
    // new source and request. An error outside the callback has no request.
    fixture.0 = "error";
    host.handle(&mut fixture, render(Some("second"), 8))
        .unwrap();
    host.failed("content:one", "outside the request");
    let sent = frames(&host);
    assert_eq!(
        sent.iter()
            .map(|frame| frame.str("type"))
            .collect::<Vec<_>>(),
        ["view", "content_error", "render_done", "content_error"]
    );
    for frame in [&sent[0], &sent[1], &sent[3]] {
        assert_eq!(frame["view"], "content:one");
        assert_eq!(frame["session_dir"], "/session");
        assert_eq!(frame["sequence"], 19);
        assert_eq!(frame["source_revision"], 8);
    }
    for frame in [&sent[0], &sent[1]] {
        assert_eq!(frame["content_render"]["request_id"], "second");
    }
    assert_eq!(sent[2]["outcome"], "error");
    assert_eq!(sent[3]["content_render"], json!({"request_id": null}));
}
