//! Exercises the real protocol loop with an explicitly gated local API.

#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::time::Duration;

use gated_extension::{Fixture, reply};
use proteus_extension::json;

fn ledger(input: u32) -> String {
    json!({"requests":[{"usage":{"input_tokens":input}}]}).to_string()
}

#[test]
fn switching_sessions_cancels_the_previous_ledger_without_holding_the_input_loop() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("slot", "popup", "/a");
    let old = ext.request("/usage?session_dir=%2Fa");
    ext.read(|frame| frame["view"] == "slot" && frame.to_string().contains("Вход —"));

    ext.render("slot", "page", "/b");
    ext.read(|frame| frame["view"] == "slot" && frame.to_string().contains("Длина чисел"));
    ext.no_request(Duration::from_millis(100));

    ext.render("slot", "popup", "/b");
    let current = ext.request("/usage?session_dir=%2Fb");
    reply(old, "200 OK", &ledger(71));
    reply(current, "200 OK", &ledger(92));
    ext.read(|frame| {
        assert!(!frame.to_string().contains("Вход 71"), "{frame}");
        frame["view"] == "slot" && frame.to_string().contains("Вход 92")
    });
}

#[test]
fn malformed_usage_keeps_confirmed_totals_and_limits_retries() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    reply(
        ext.request("/usage?session_dir=%2Fa"),
        "200 OK",
        &ledger(80),
    );
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 80"));

    let settled =
        json!({"type":"event", "context":"window", "event":"run_settled", "session_dir":"/a"});
    ext.send(settled.clone());
    reply(ext.request("/usage?session_dir=%2Fa"), "200 OK", "{");

    // A mounted sibling sees the last confirmed reading while the worker
    // processes the broken ledger. Repeated renders cannot bypass backoff.
    ext.render("sibling", "popup", "/a");
    ext.read(|frame| frame["view"] == "sibling" && frame.to_string().contains("Вход 80"));
    ext.no_request(Duration::from_millis(1200));
    ext.send(settled);
    ext.no_request(Duration::from_millis(250));

    let (_, next) = ext
        .requests
        .recv_timeout(Duration::from_secs(5))
        .expect("scheduled retry");
    reply(next, "200 OK", &ledger(93));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 93"));
}

#[test]
fn visible_totals_advance_without_waiting_for_run_settled() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_usage"));
    ext.render("usage", "popup", "/a");
    let path = "/usage?session_dir=%2Fa";
    reply(ext.request(path), "200 OK", &ledger(15));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 15"));
    let (url, next) = ext
        .requests
        .recv_timeout(Duration::from_secs(8))
        .expect("live refresh");
    assert_eq!(url, path);
    reply(next, "200 OK", &ledger(73));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 73"));
}
