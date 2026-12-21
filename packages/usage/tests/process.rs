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

// Old servers must see just one probe, not an extra 404 on every poll.
fn legacy(ext: &Fixture) {
    reply(
        ext.request(&url("a", None)),
        "404 Not Found",
        r#"{"error":"unknown app-server HTTP endpoint"}"#,
    );
}

#[test]
fn cache_badge_distinguishes_a_measured_subset_from_complete_usage() {
    let mut ext = Fixture::with_features(env!("CARGO_BIN_EXE_usage"), &["preferences.visual.v1"]);
    ext.send(
        json!({"type":"context","context":"window","session_dir":"/a","workspace":"/fixture",
        "window_visual":{"revision":1,"preferences":{"badge_display":"cache"}}}),
    );
    ext.render("badge", "badge", "/a");
    legacy(&ext);
    let url = "/usage?session_dir=%2Fa";
    reply(
        ext.request(url),
        "200 OK",
        &json!({"requests":[
            {"usage":{"input_tokens":100,"cached_input_tokens":100}},
            {"usage":{"input_tokens":900}},
            {"usage":{"input_tokens":0}},
            {"usage":{"input_tokens":1,"cached_input_tokens":2}},
            {"usage":null}
        ]})
        .to_string(),
    );
    let partial = ext.read(|f| f["view"] == "badge" && f["face"]["text"] == "100%");
    eprintln!("Cache tooltip over incomplete ledger: {}", partial["lines"]);
    assert_eq!(
        partial["lines"],
        json!(["Cache hit: данные по 1 из 4 запросов."])
    );

    ext.send(json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"}));
    reply(
        ext.request(url),
        "200 OK",
        &json!({"requests":[
            {"usage":{"input_tokens":100,"cached_input_tokens":60}},
            {"usage":{"input_tokens":0}}
        ]})
        .to_string(),
    );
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
fn ledger_timer_does_not_redraw_views_that_never_consume_usage() {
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
    let (requested, refresh) = ext
        .requests
        .recv_timeout(Duration::from_secs(8))
        .expect("live refresh");
    assert_eq!(requested, url("a", Some("15")));

    // Hold the timer's GET. A later explicit render in an independent
    // session fences the outgoing frames without redrawing this one.
    ext.send(
        json!({"type":"render","context":"fence","view":"fence","surface":"preview",
        "session_dir":"/b"}),
    );
    let mut duplicates = Vec::new();
    ext.read(|frame| {
        if static_views.iter().any(|(view, _)| frame["view"] == *view) {
            duplicates.push(frame["view"].as_str().unwrap().to_owned());
        }
        frame["view"] == "fence"
    });
    assert!(
        duplicates.is_empty(),
        "ledger polling redrew {duplicates:?}"
    );

    reply(refresh, "200 OK", &summary(34));
    let (mut updated_popup, mut updated_metric) = (false, false);
    ext.read(|frame| {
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
        .recv_timeout(Duration::from_secs(5))
        .expect("scheduled retry");
    assert_eq!(path, url("a", Some("80")));
    reply(next, "200 OK", &summary(93));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 93"));
}

#[test]
fn visible_totals_advance_without_waiting_for_run_settled() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    reply(ext.request(&url("a", None)), "200 OK", &summary(15));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 15"));
    let (requested, next) = ext
        .requests
        .recv_timeout(Duration::from_secs(8))
        .expect("live refresh");
    assert_eq!(requested, url("a", Some("15")));
    reply(next, "200 OK", &summary(73));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 73"));
}

#[test]
fn mixed_provider_subtotal_reports_its_coverage_and_never_masquerades_as_total() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    let priced = json!({"model":{"model":"gpt-6-astra"},
        "usage":{"input_tokens":1000,"output_tokens":10,"cached_input_tokens":0}});
    let unknown = json!({"model":{"model":"unpriced-fixture"},
        "usage":{"input_tokens":250,"output_tokens":5}});
    let data = |rows: &[proteus_extension::Value]| json!({"requests":rows}).to_string();
    let path = "/usage?session_dir=%2Fa";
    let settled =
        json!({"type":"event", "context":"window", "event":"run_settled", "session_dir":"/a"});
    ext.render("usage", "popup", "/a");
    legacy(&ext);
    reply(
        ext.request(path),
        "200 OK",
        &data(&[priced.clone(), unknown.clone()]),
    );
    let mixed =
        ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Выход 15"));
    let mixed = mixed.to_string();
    assert!(mixed.contains("Стоимость ≈ $0.0105"), "{mixed}");
    assert!(
        mixed.contains("Стоимость оценена для 1 из 2 запросов."),
        "{mixed}"
    );

    ext.send(settled.clone());
    reply(ext.request(path), "200 OK", &data(&[unknown]));
    let unknown =
        ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Выход 5"));
    assert!(!unknown.to_string().contains("Стоимость"), "{unknown}");

    ext.send(settled);
    reply(ext.request(path), "200 OK", &data(&[priced]));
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
