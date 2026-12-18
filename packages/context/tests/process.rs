//! Exercises the real protocol loop with an explicitly gated local API.

#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::time::Duration;

use gated_extension::{Fixture, reply};
use proteus_extension::json;

impl Fixture {
    fn hint(&mut self, used: u32, initial: bool) {
        let state = json!({"context":{"used":used, "max":100}});
        if initial {
            self.send(
                json!({"type":"session_snapshot", "context":"window", "session_dir":"/a",
                "entries":[], "state":state}),
            );
        } else {
            self.send(
                json!({"type":"session_update", "context":"window", "session_dir":"/a",
                "update":{"type":"state", "state":state}}),
            );
        }
    }
}

const COMPACT: &str = "/context?view=usage&session_dir=%2Fa";
const FULL: &str = "/context?session_dir=%2Fa";

fn reading(used: u32) -> String {
    json!({"latest_usage":{"actual":{"input_tokens":used},"max_input_tokens":100}}).to_string()
}

#[test]
fn new_usage_replaces_inflight_reads_and_rebinding_stops_the_popup() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_context"));
    ext.hint(10, true);
    ext.render("slot", "popup", "/a");
    let first = ext.request(COMPACT);
    ext.read(|frame| frame["view"] == "slot" && frame["root"]["type"] == "loading");

    ext.hint(20, false);
    let second = ext.request(COMPACT);
    ext.hint(30, false);
    let current = ext.request(COMPACT);
    reply(first, "200 OK", &reading(10));
    reply(second, "200 OK", &reading(20));
    reply(current, "200 OK", &reading(30));
    ext.read(|frame| {
        let text = frame.to_string();
        assert!(
            !text.contains("Занято 10 /") && !text.contains("Занято 20 /"),
            "{frame}"
        );
        frame["view"] == "slot" && text.contains("Занято 30 /")
    });

    ext.hint(40, false);
    let closed = ext.request(COMPACT);
    ext.render("slot", "page", "/a");
    ext.read(|frame| frame["view"] == "slot" && frame["root"]["type"] != "loading");
    reply(closed, "200 OK", &reading(40));
    ext.no_request(Duration::from_millis(200));
    assert!(
        ext.frames
            .try_iter()
            .all(|frame| !frame.to_string().contains("Занято 40 /"))
    );
}

#[test]
fn slow_full_report_does_not_restart_the_expired_compact_probe() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_context"));
    ext.hint(10, true);
    ext.render("popup", "popup", "/a");
    reply(ext.request(COMPACT), "404 Not Found", "{}");
    let full = ext.request(FULL);
    ext.no_request(Duration::from_millis(1150));
    ext.render("second", "popup", "/a");
    ext.read(|frame| frame["view"] == "second" && frame["root"]["type"] == "loading");
    ext.no_request(Duration::from_millis(150));
    reply(full, "200 OK", r#"{"history":{"estimated_tokens":44}}"#);
    ext.read(|frame| {
        frame["view"] == "popup" && frame.to_string().contains("Оценка истории чата: 44")
    });
}

#[test]
fn context_error_backs_off_and_retry_button_starts_a_fresh_read() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_context"));
    ext.hint(10, true);
    ext.render("popup", "popup", "/a");
    reply(
        ext.request(COMPACT),
        "500 Internal Server Error",
        r#"{"error":"fixture failure"}"#,
    );
    ext.read(|frame| frame["view"] == "popup" && frame.to_string().contains("Повторить"));
    ext.hint(20, false);
    ext.no_request(Duration::from_millis(1200));

    ext.send(json!({"type":"action", "context":"window", "view":"popup", "action":"refresh"}));
    reply(ext.request(COMPACT), "200 OK", &reading(20));
    ext.read(|frame| frame["view"] == "popup" && frame.to_string().contains("Занято 20 /"));
}

#[test]
fn usage_without_limit_stays_live_and_recovers_the_ring_without_http() {
    for supported in [true, false] {
        let features = if supported {
            &["surfaces.badge.count.v1"][..]
        } else {
            &[]
        };
        let mut ext = Fixture::with_features(env!("CARGO_BIN_EXE_context"), features);
        ext.hint(10, true);
        ext.render("indicator", "badge", "/a");
        ext.read(|f| f["face"]["type"] == "ring");
        for used in [126_274, 80_002] {
            ext.send(
                json!({"type":"session_update","context":"window","session_dir":"/a",
                "update":{"type":"state","state":{"context":{"used":used,"max":null}}}}),
            );
            let badge = ext.read(|f| f["view"] == "indicator" && f["title"] == "Контекст");
            assert_eq!(badge["hidden"], false);
            assert!(
                badge["lines"][0]
                    .as_str()
                    .unwrap()
                    .contains(&proteus_extension::exact(Some(used)))
            );
            if supported {
                assert_eq!(badge["face"], json!({"type":"count","value":used}));
            } else {
                assert_eq!(badge["face"]["type"], "icon");
            }
        }
        ext.hint(35, false);
        ext.read(|f| f["face"]["type"] == "ring" && f["face"]["percent"].as_f64() == Some(35.));
        ext.no_request(Duration::from_millis(100));
    }
}
