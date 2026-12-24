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

fn begin_failed_popup(ext: &mut Fixture) {
    ext.hint(10, true);
    ext.render("popup", "popup", "/a");
    reply(
        ext.request(COMPACT),
        "500 Internal Server Error",
        r#"{"error":"fixture failure"}"#,
    );
    ext.read(|frame| frame["view"] == "popup" && frame.to_string().contains("Повторить"));
}

#[test]
fn retry_timer_only_republishes_the_context_popup() {
    use std::time::Instant;

    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_context"));
    begin_failed_popup(&mut ext);
    ext.render("indicator", "badge", "/a");
    ext.read(|f| f["view"] == "indicator" && f["title"] == "Context: 10%");
    ext.render("preferences", "page", "/a");
    ext.read(|f| f["view"] == "preferences");

    let (path, pending) = ext.requests.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(path, COMPACT);
    reply(pending, "200 OK", &reading(10));
    ext.render("marker", "preview", "/a");
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut redundant = Vec::new();
    let mut popup_ready = false;
    loop {
        let frame = ext
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if frame["view"] == "marker" {
            break;
        }
        popup_ready |= frame["view"] == "popup" && frame.to_string().contains("Занято 10 /");
        if let Some(view @ ("indicator" | "preferences")) = frame["view"].as_str() {
            redundant.push(view.to_owned());
        }
    }
    assert!(redundant.is_empty(), "retry republished {redundant:?}");
    // The marker may be processed before the HTTP worker's completion.
    if !popup_ready {
        ext.read(|f| f["view"] == "popup" && f.to_string().contains("Занято 10 /"));
    }
    ext.render("indicator", "badge", "/a");
    ext.read(|f| f["view"] == "indicator" && f["title"] == "Context: 10%");
    ext.render("preferences", "page", "/a");
    ext.read(|f| f["view"] == "preferences");
}

fn retry(ext: &mut Fixture) {
    ext.send(json!({"type":"action", "context":"window", "view":"popup", "action":"refresh"}));
}

#[test]
fn repeated_context_retry_does_not_replace_its_pending_read() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_context"));
    begin_failed_popup(&mut ext);
    retry(&mut ext);
    let pending = ext.request(COMPACT);
    ext.read(|frame| frame["view"] == "popup" && frame["root"]["type"] == "loading");

    retry(&mut ext);
    ext.no_request(Duration::from_millis(200));
    reply(pending, "200 OK", &reading(10));
    ext.read(|frame| frame["view"] == "popup" && frame.to_string().contains("Занято 10 /"));
}

#[test]
fn late_context_retry_does_not_replace_a_recovered_view() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_context"));
    begin_failed_popup(&mut ext);
    retry(&mut ext);
    reply(ext.request(COMPACT), "200 OK", &reading(10));
    ext.read(|frame| frame["view"] == "popup" && frame.to_string().contains("Занято 10 /"));

    retry(&mut ext);
    // The sibling render is a protocol fence and should share the recovered report.
    ext.render("sibling", "popup", "/a");
    let frame = ext.read(|frame| frame["view"] == "sibling");
    assert!(frame.to_string().contains("Занято 10 /"), "{frame}");
    ext.no_request(Duration::from_millis(200));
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

#[test]
fn unchanged_context_does_not_republish_mounted_views_during_other_state_updates() {
    use std::time::Instant;

    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_context"));
    ext.hint(10, true);
    ext.render("indicator", "badge", "/a");
    ext.read(|f| f["view"] == "indicator" && f["title"] == "Context: 10%");
    ext.render("popup", "popup", "/a");
    reply(ext.request(COMPACT), "200 OK", &reading(10));
    ext.read(|f| f["view"] == "popup" && f.to_string().contains("Занято 10 /"));

    for activity in 0..128 {
        ext.send(json!({
            "type":"session_update", "context":"window", "session_dir":"/a",
            "update":{"type":"state","state":{"context":{"used":10,"max":100},
                "activity":{"running_runs":activity%3},"execution":{"active":{"run_id":activity}}}}
        }));
    }
    // Same worker, same input pipe: the new view's response follows all 128
    // state updates, with no sleep required to count their wire output.
    ext.render("marker", "badge", "/a");
    let mut updates = 0;
    let mut bytes = 0;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let frame = ext
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if frame["view"] == "marker" {
            break;
        }
        if frame["view"] == "indicator" || frame["view"] == "popup" {
            updates += 1;
            bytes += frame.to_string().len() + 1;
        }
    }
    assert_eq!(
        updates, 0,
        "unrelated state emitted {updates} wire frames, {bytes} compact bytes"
    );
    ext.no_request(Duration::from_millis(100));

    // A real usage change still redraws existing views and fetches once.
    ext.hint(20, false);
    reply(ext.request(COMPACT), "200 OK", &reading(20));
    ext.read(|f| f["view"] == "popup" && f.to_string().contains("Занято 20 /"));

    // Reordering live context preserves its existing exact cache identity.
    ext.send(json!({
        "type":"session_update", "context":"window", "session_dir":"/a",
        "update":{"type":"state","state":{"context":{"max":100,"used":20}}}
    }));
    reply(ext.request(COMPACT), "200 OK", &reading(21));
    ext.read(|f| f["view"] == "popup" && f.to_string().contains("Занято 21 /"));

    // A run can settle without changing the compact state hint.
    ext.send(json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"}));
    reply(ext.request(COMPACT), "200 OK", &reading(22));
    ext.read(|f| f["view"] == "popup" && f.to_string().contains("Занято 22 /"));
}

#[test]
fn two_workspace_windows_share_the_addressed_context_report() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_context"));
    ext.hint(12, true);
    ext.render("left", "popup", "/a");
    let compact = ext.request(COMPACT);
    ext.send(json!({"type":"context","context":"peer","session_dir":"/a","workspace":"/other-window"}));
    ext.send(json!({"type":"render","context":"peer","session_dir":"/a","view":"right","surface":"popup"}));
    ext.read(|frame| frame["view"] == "right" && frame["root"]["type"] == "loading");
    ext.no_request(Duration::from_millis(150));

    // An older Core can reject the compact view; both popups still need only
    // one complete report, including when the fallback reply arrives later.
    reply(compact, "404 Not Found", "{}");
    let full = ext.request(FULL);
    ext.no_request(Duration::from_millis(150));
    reply(full, "200 OK", &reading(12));
    let (mut left, mut right) = (false, false);
    ext.read(|frame| {
        if frame.to_string().contains("Занято 12 /") {
            left |= frame["view"] == "left";
            right |= frame["view"] == "right";
        }
        left && right
    });
    ext.no_request(Duration::from_millis(150));
}
