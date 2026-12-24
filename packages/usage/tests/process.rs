//! Exercises the real protocol loop with an explicitly gated local API.

#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::time::Duration;

use gated_extension::{Fixture, reply};
use proteus_extension::json;

fn url(session: &str, rev: Option<&str>) -> String {
    let condition = rev.map_or(String::new(), |v| format!("&if_current={v}"));
    format!(
        "/usage/summary?window=20&split=272000&models=gpt-6-astra%2Cgpt-5.6-sol%2Cgpt-5.6%2Cgpt-5.6-terra%2Cgpt-5.6-luna{condition}&session_dir=%2F{session}"
    )
}

fn summary(input: u32) -> String {
    json!({"revision":input.to_string(), "requests":1,"input":input,"output":0,
        "cache_input":0,"cache_hits":0,"cache_unmeasured":1,"last":null,
        "mean":{"n":0,"sum":0},"recent":{"n":0,"sum":0},"groups":[]})
    .to_string()
}

fn signal(ext: &mut Fixture, input: u32, samples: u32, tps: u32) {
    ext.send(
        json!({"type":"session_update","context":"window","session_dir":"/a",
        "update":{"type":"state","state":{"context":{"used":input},
        "generation_metrics":{"ttft_samples":samples,"live_tps":tps}}}}),
    );
}

#[test]
fn missing_summary_tries_cache_once_and_popup_allows_explicit_summary_retry() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    reply(
        ext.request(&url("a", None)),
        "404 Not Found",
        r#"{"error":"opaque"}"#,
    );
    reply(
        ext.request("/usage?source=cache&session_dir=%2Fa"),
        "200 OK",
        "null",
    );
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Повторить"));
    ext.render("sibling", "popup", "/a");
    ext.read(|frame| frame["view"] == "sibling");
    ext.no_request(Duration::from_millis(150));
    ext.send(json!({"type":"action", "view":"usage", "action":"refresh", "sequence":1}));
    reply(ext.request(&url("a", None)), "200 OK", &summary(42));
    ext.read(|frame| frame["view"] == "sibling" && frame.to_string().contains("Вход 42"));
}

#[test]
fn unsupported_method_uses_only_one_cached_ledger_per_session() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    reply(ext.request(&url("a", None)), "405 Method Not Allowed", "{}");
    reply(
        ext.request("/usage?source=cache&session_dir=%2Fa"),
        "200 OK",
        r#"{"requests":[{"usage":{"input_tokens":72}}]}"#,
    );
    ext.read(|frame| frame.to_string().contains("Вход 72"));
    ext.send(json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"}));
    reply(ext.request(&url("a", None)), "404 Not Found", "{}");
    let failed = ext.read(|frame| frame.to_string().contains("Повторить"));
    assert!(failed.to_string().contains("Вход 72"));
    ext.send(json!({"type":"close", "view":"usage"}));
    ext.render("usage", "popup", "/a");
    reply(ext.request(&url("a", None)), "404 Not Found", "{}");
    ext.read(|frame| frame.to_string().contains("Повторить"));
    ext.no_request(Duration::from_millis(150));
}

#[test]
fn server_failure_does_not_trigger_compatibility_by_message() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    reply(
        ext.request(&url("a", None)),
        "503 Service Unavailable",
        r#"{"error":"unknown app-server HTTP endpoint"}"#,
    );
    ext.no_request(Duration::from_millis(350));
}

#[test]
fn cache_badge_distinguishes_a_measured_subset_from_complete_usage() {
    let mut ext = Fixture::with_features(env!("CARGO_BIN_EXE_usage"), &["preferences.visual.v1"]);
    ext.send(
        json!({"type":"context","context":"window","session_dir":"/a","workspace":"/fixture",
        "window_visual":{"revision":1,"preferences":{"badge_display":"cache"}}}),
    );
    ext.render("badge", "badge", "/a");
    let cached = |hits: u32, missing: u32| {
        json!({
            "requests":2 + missing,"input":100,"cache_input":100,"cache_hits":hits,
            "cache_unmeasured":missing,"mean":{"n":1,"sum":hits as f64 / 100.},
            "recent":{"n":1,"sum":hits as f64 / 100.},"groups":[]
        })
        .to_string()
    };
    reply(ext.request(&url("a", None)), "200 OK", &cached(100, 3));
    let partial = ext.read(|f| f["view"] == "badge" && f["face"]["text"] == "100%");
    eprintln!("Cache tooltip over incomplete ledger: {}", partial["lines"]);
    assert_eq!(
        partial["lines"],
        json!(["Cache hit: данные по 1 из 4 запросов."])
    );

    ext.send(json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"}));
    reply(ext.request(&url("a", None)), "200 OK", &cached(60, 0));
    let complete = ext.read(|f| f["view"] == "badge" && f["face"]["text"] == "60%");
    assert_eq!(complete["lines"], json!([]));
}

#[test]
fn switching_sessions_cancels_the_previous_ledger_without_holding_the_input_loop() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("slot", "popup", "/a");
    let old = ext.request(&url("a", None));
    ext.read(|frame| frame["view"] == "slot" && frame.to_string().contains("Вход —"));

    ext.render("slot", "page", "/b");
    ext.read(|frame| frame["view"] == "slot" && frame.to_string().contains("Длина чисел"));
    ext.no_request(Duration::from_millis(100));

    ext.render("slot", "popup", "/b");
    let current = ext.request(&url("b", None));
    reply(old, "200 OK", &summary(71));
    reply(current, "200 OK", &summary(92));
    ext.read(|frame| {
        assert!(!frame.to_string().contains("Вход 71"), "{frame}");
        frame["view"] == "slot" && frame.to_string().contains("Вход 92")
    });
}

#[test]
fn a_session_switch_with_a_snapshot_and_open_event_starts_only_one_read() {
    let mut ext = Fixture::with_features(
        env!("CARGO_BIN_EXE_usage"),
        &["preferences.visual.v1", "session.state_only.v1"],
    );
    let open = |ext: &mut Fixture, session: &str| {
        ext.send(json!({"type":"context", "context":"window", "workspace":"/fixture",
            "session_dir":session, "window_visual":{"revision":1,"preferences":{"badge_display":"input"}}}));
        ext.send(
            json!({"type":"session_snapshot", "context":"window", "session_dir":session,
            "state":{"context":{"used":12}}, "entries":[]}),
        );
        ext.send(
            json!({"type":"event", "context":"window", "session_dir":session,
            "event":"session_opened"}),
        );
        ext.render("metric", "badge", session);
    };
    open(&mut ext, "/a");
    reply(ext.request(&url("a", None)), "200 OK", &summary(71));
    ext.read(|frame| frame["face"]["text"] == "71");
    open(&mut ext, "/b");
    let current = ext.request(&url("b", None));
    ext.read(|frame| frame["session_dir"] == "/b" && frame["face"]["text"] == "Объём");
    ext.no_request(Duration::from_millis(100));
    reply(current, "200 OK", &summary(92));
    ext.read(|frame| {
        assert_ne!(frame["face"]["text"], "71");
        frame["session_dir"] == "/b" && frame["face"]["text"] == "92"
    });
    ext.no_request(Duration::from_millis(150));
}

#[test]
fn shared_completion_updates_badge_and_popup_but_not_static_views() {
    let mut ext = Fixture::with_features(env!("CARGO_BIN_EXE_usage"), &["preferences.visual.v1"]);
    let static_views = [
        ("title", "badge"),
        ("settings", "page"),
        ("demo", "preview"),
    ];
    for (view, surface) in static_views {
        ext.render(view, surface, "/a");
        ext.read(|frame| frame["view"] == view);
    }

    ext.render("usage", "popup", "/a");
    reply(ext.request(&url("a", None)), "200 OK", &summary(15));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 15"));
    ext.send(
        json!({"type":"context","context":"metric-window","session_dir":"/a","workspace":"/fixture",
        "window_visual":{"revision":1,"preferences":{"badge_display":"input"}}}),
    );
    ext.send(
        json!({"type":"render","context":"metric-window","view":"metric",
        "surface":"badge","session_dir":"/a"}),
    );
    ext.read(|frame| frame["view"] == "metric" && frame["face"]["text"] == "15");
    signal(&mut ext, 52, 1, 34);
    let refresh = ext.request(&url("a", Some("15")));

    // The state update redraws all surfaces. Fence it before completing the
    // GET: only views waiting for usage should be redrawn by the completion.
    ext.send(
        json!({"type":"render","context":"fence","view":"fence","surface":"preview",
        "session_dir":"/b"}),
    );
    ext.read(|frame| frame["view"] == "fence");
    reply(refresh, "200 OK", &summary(34));
    let (mut updated_popup, mut updated_metric) = (false, false);
    ext.read(|frame| {
        assert!(
            !static_views.iter().any(|(view, _)| frame["view"] == *view),
            "{frame}"
        );
        updated_popup |= frame["view"] == "usage" && frame.to_string().contains("Вход 34");
        updated_metric |= frame["view"] == "metric" && frame["face"]["text"] == "34";
        updated_popup && updated_metric
    });

    // Changing the window's own presentation still redraws its badge.
    ext.send(
        json!({"type":"context","context":"window","session_dir":"/a","workspace":"/fixture",
        "window_visual":{"revision":1,"preferences":{"badge_display":"icon"}}}),
    );
    ext.read(|frame| frame["view"] == "title" && frame["face"]["type"] == "icon");
    for (view, surface) in static_views {
        ext.render(view, surface, "/a");
        ext.read(|frame| frame["view"] == view);
    }
}

#[test]
fn malformed_usage_keeps_confirmed_totals_and_limits_retries() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    reply(ext.request(&url("a", None)), "200 OK", &summary(80));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 80"));

    let settled =
        json!({"type":"event", "context":"window", "event":"run_settled", "session_dir":"/a"});
    ext.send(settled.clone());
    reply(
        ext.request(&url("a", Some("80"))),
        "200 OK",
        r#"{"input":9}"#,
    );

    // A mounted sibling sees the last confirmed reading while the worker
    // processes the broken ledger. Repeated renders cannot bypass backoff.
    ext.render("sibling", "popup", "/a");
    ext.read(|frame| frame["view"] == "sibling" && frame.to_string().contains("Вход 80"));
    ext.no_request(Duration::from_millis(1200));
    ext.send(settled);
    ext.no_request(Duration::from_millis(250));

    let (path, next) = ext
        .requests
        .recv_timeout(Duration::from_secs(17))
        .expect("scheduled retry");
    assert_eq!(path, url("a", Some("80")));
    reply(next, "200 OK", &summary(93));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 93"));
}

#[test]
fn idle_readers_sleep_until_a_new_request_even_with_repeated_state_and_renders() {
    let mut ext = Fixture::with_features(
        env!("CARGO_BIN_EXE_usage"),
        &["preferences.visual.v1", "session.state_only.v1"],
    );
    ext.send(
        json!({"type":"context","context":"window","session_dir":"/a","workspace":"/fixture",
        "window_visual":{"revision":1,"preferences":{"badge_display":"input"}}}),
    );
    let snapshot = json!({"type":"session_snapshot","context":"window","session_dir":"/a",
        "state":{"context":{"used":10},"generation_metrics":{"ttft_samples":1}}, "entries":[]});
    ext.send(snapshot.clone());
    ext.render("metric", "badge", "/a");
    reply(ext.request(&url("a", None)), "200 OK", &summary(15));
    ext.read(|frame| frame["face"]["text"] == "15");
    ext.render("usage", "popup", "/a");
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 15"));
    for _ in 0..4 {
        ext.send(snapshot.clone());
        ext.send(
            json!({"type":"event","context":"window","session_dir":"/a","event":"session_opened"}),
        );
    }
    signal(&mut ext, 10, 1, 30);
    signal(&mut ext, 10, 1, 48);
    ext.send(
        json!({"type":"event","context":"window","session_dir":"/a","event":"navigation_changed"}),
    );
    ext.no_request(Duration::from_millis(5400));
    ext.render("metric", "badge", "/a");
    ext.no_request(Duration::from_millis(120));

    signal(&mut ext, 10, 2, 0);
    reply(ext.request(&url("a", Some("15"))), "200 OK", &summary(73));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 73"));
    for input in 42..62 {
        signal(&mut ext, input, 2, 0);
    }
    ext.no_request(Duration::from_secs(2));
    let (path, next) = ext
        .requests
        .recv_timeout(Duration::from_secs(11))
        .expect("coalesced refresh");
    assert_eq!(path, url("a", Some("73")));
    reply(next, "200 OK", &summary(82));
    ext.read(|frame| frame["face"]["text"] == "82");
    ext.no_request(Duration::from_millis(150));
}

#[test]
fn changes_during_a_slow_read_coalesce_and_cannot_publish_the_obsolete_reply() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    reply(ext.request(&url("a", None)), "200 OK", &summary(15));
    ext.read(|frame| frame.to_string().contains("Вход 15"));
    signal(&mut ext, 10, 1, 0);
    let obsolete = ext.request(&url("a", Some("15")));
    signal(&mut ext, 20, 2, 0);
    ext.send(json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"}));
    ext.render("sibling", "popup", "/a");
    ext.read(|frame| frame["view"] == "sibling" && frame.to_string().contains("Вход 15"));
    ext.no_request(Duration::from_millis(100));
    reply(obsolete, "200 OK", &summary(39));
    reply(ext.request(&url("a", Some("15"))), "200 OK", &summary(56));
    let (mut first, mut second) = (false, false);
    ext.read(|frame| {
        assert!(!frame.to_string().contains("Вход 39"), "{frame}");
        if frame.to_string().contains("Вход 56") {
            first |= frame["view"] == "usage";
            second |= frame["view"] == "sibling";
        }
        first && second
    });
    ext.no_request(Duration::from_millis(100));
}

#[test]
fn mixed_provider_subtotal_reports_its_coverage_and_never_masquerades_as_total() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    let data = |priced: bool, unknown: bool| {
        let groups = if priced {
            json!([{"model":"gpt-6-astra","long":false,"requests":1,"fresh":1000,
                "cached":0,"written":0,"output":10}])
        } else {
            json!([])
        };
        let measured = u32::from(priced);
        let missing = u32::from(unknown);
        json!({"requests":measured + missing,"input":1000 * measured + 250 * missing,
            "output":10 * measured + 5 * missing, "cache_input":1000 * measured, "cache_hits":0,
            "cache_unmeasured":missing, "mean":{"n":measured,"sum":0},
            "recent":{"n":measured,"sum":0}, "groups":groups})
        .to_string()
    };
    let path = url("a", None);
    let settled =
        json!({"type":"event", "context":"window", "event":"run_settled", "session_dir":"/a"});
    ext.render("usage", "popup", "/a");
    reply(ext.request(&path), "200 OK", &data(true, true));
    let mixed =
        ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Выход 15"));
    let mixed = mixed.to_string();
    assert!(mixed.contains("Стоимость ≈ $0.0105"), "{mixed}");
    assert!(
        mixed.contains("Стоимость оценена для 1 из 2 запросов."),
        "{mixed}"
    );

    ext.send(settled.clone());
    reply(ext.request(&path), "200 OK", &data(false, true));
    let unknown =
        ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Выход 5"));
    assert!(!unknown.to_string().contains("Стоимость"), "{unknown}");

    ext.send(settled);
    reply(ext.request(&path), "200 OK", &data(true, false));
    let complete =
        ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Выход 10"));
    assert!(
        complete.to_string().contains("Стоимость ≈ $0.0105"),
        "{complete}"
    );
    assert!(!complete.to_string().contains("оценена для"), "{complete}");
}

#[test]
fn conditional_refresh_preserves_confirmed_totals_and_never_falls_back_on_session_loss() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    let settled =
        json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"});
    ext.render("usage", "popup", "/a");
    reply(ext.request(&url("a", None)), "200 OK", &summary(90));
    ext.read(|frame| frame.to_string().contains("Вход 90"));
    ext.send(settled.clone());
    reply(
        ext.request(&url("a", Some("90"))),
        "200 OK",
        r#"{"unchanged":true}"#,
    );
    ext.render("sibling", "popup", "/a");
    ext.read(|frame| frame["view"] == "sibling" && frame.to_string().contains("Вход 90"));
    ext.send(settled);
    reply(
        ext.request(&url("a", Some("90"))),
        "404 Not Found",
        r#"{"error":"session not found"}"#,
    );
    ext.no_request(Duration::from_millis(450));
}

#[test]
fn settling_multiple_runs_coalesces_behind_the_outstanding_usage_read() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    let first = ext.request(&url("a", None));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход —"));
    let settled =
        json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"});
    for _ in 0..8 {
        ext.send(settled.clone());
    }
    // A different context fences the event frames without also being a reader.
    ext.send(json!({"type":"render","context":"fence","session_dir":"/b",
        "view":"fence","surface":"preview"}));
    ext.read(|frame| frame["view"] == "fence");
    ext.no_request(Duration::from_millis(250));

    reply(first, "200 OK", &summary(15));
    // Superseded results are not published and cannot advance the revision.
    let follow_up = ext.request(&url("a", None));
    reply(follow_up, "200 OK", &summary(23));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 23"));
    ext.no_request(Duration::from_millis(250));
}

#[test]
fn same_session_usage_is_one_read_across_windows_with_different_workspaces() {
    for old_core in [false, true] {
        let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
        ext.send(
            json!({"type":"context","context":"window","session_dir":"/a",
            "workspace":"/left-workspace"}),
        );
        ext.render("left", "popup", "/a");
        let reading = if old_core {
            reply(ext.request(&url("a", None)), "404 Not Found", "{}");
            ext.request("/usage?source=cache&session_dir=%2Fa")
        } else {
            ext.request(&url("a", None))
        };
        ext.send(
            json!({"type":"context","context":"right-window","session_dir":"/a",
            "workspace":"/right-workspace"}),
        );
        ext.send(
            json!({"type":"render","context":"right-window","session_dir":"/a",
            "view":"right","surface":"popup"}),
        );
        ext.read(|frame| frame["view"] == "right" && frame.to_string().contains("Вход —"));
        ext.no_request(Duration::from_millis(250));

        let report = if old_core {
            json!({"requests":[{"usage":{"input_tokens":91}}]}).to_string()
        } else {
            summary(91)
        };
        reply(reading, "200 OK", &report);
        let mut updated = [false; 2];
        ext.read(|frame| {
            if frame.to_string().contains("Вход 91") {
                updated[0] |= frame["view"] == "left";
                updated[1] |= frame["view"] == "right";
            }
            updated.iter().all(|value| *value)
        });
        ext.no_request(Duration::from_millis(200));
    }
}

#[test]
fn unchanged_conditional_poll_does_not_republish_the_usage_popup() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    reply(ext.request(&url("a", None)), "200 OK", &summary(90));
    let initial = ext.read(|f| f["view"] == "usage" && f.to_string().contains("Вход 90"));
    ext.send(json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"}));
    let (path, conditional) = ext.requests.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(path, url("a", Some("90")));
    // The foreground settlement event renders all readers. Fence that redraw
    // before counting frames caused by the deferred HTTP completion itself.
    ext.send(json!({"type":"render","context":"fence","session_dir":"/b",
        "view":"fence","surface":"preview"}));
    ext.read(|frame| frame["view"] == "fence");
    reply(conditional, "200 OK", r#"{"unchanged":true}"#);
    let mut frames = 0;
    let mut bytes = 0;
    let until = std::time::Instant::now() + Duration::from_millis(400);
    while let Ok(frame) = ext
        .frames
        .recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
    {
        if frame["view"] == "usage" {
            frames += 1;
            bytes += frame.to_string().len();
        }
    }
    assert_eq!((frames, bytes), (0, 0), "unchanged Usage poll republished");

    ext.render("usage", "popup", "/a");
    let explicit = ext.read(|f| f["view"] == "usage");
    assert_eq!(initial["root"], explicit["root"]);
    ext.send(json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"}));
    let (path, conditional) = ext.requests.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(path, url("a", Some("90")));
    reply(conditional, "200 OK", &summary(91));
    ext.read(|f| f["view"] == "usage" && f.to_string().contains("Вход 91"));
}
