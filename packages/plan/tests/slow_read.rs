//! A held real HTTP read must not block the Plan worker's input loop.
#[allow(dead_code)] // This fixture needs explicit feature negotiation.
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::time::Duration;

use gated_extension::{Fixture, reply};
use proteus_extension::{Value, json};

const ROUTE: &str = "/history/tool-state?name=update_plan&session_dir=%2Fa";

fn tool(label: &str) -> String {
    json!({"revision":"fixture","tool":{"call_id":"accepted","name":"update_plan","status":"done",
        "args":{"plan":[{"step":label,"status":"completed"}]},"effective_args":null}})
    .to_string()
}

fn both_popups(ext: &Fixture, matches: impl Fn(&Value) -> bool) {
    let (mut plan, mut sibling) = (false, false);
    ext.read(|f| {
        if matches(f) {
            plan |= f["view"] == "plan";
            sibling |= f["view"] == "sibling";
        }
        plan && sibling
    });
}

#[test]
fn slow_saved_plan_does_not_block_other_surfaces_or_publish_a_superseded_reply() {
    let mut ext = Fixture::with_features(
        env!("CARGO_BIN_EXE_plan"),
        &["session.tool_state.v1", "preferences.visual.v1"],
    );
    ext.send(
        json!({"type":"context","context":"window","session_dir":"/a",
        "window_visual":{"revision":1,"preferences":{"visibility":"always"}}}),
    );
    ext.render("plan", "popup", "/a");
    let old = ext.request(ROUTE);

    ext.render("settings", "page", "/a");
    let frame = ext.read(|f| f["view"] == "settings");
    assert!(frame.to_string().contains("Показывать план"));
    // The same addressed session is visible from another window whose
    // workspace metadata is different. It still shares the same history.
    ext.send(
        json!({"type":"context","context":"peer","session_dir":"/a","workspace":"/other-window",
        "window_visual":{"revision":1,"preferences":{"visibility":"always"}}}),
    );
    ext.send(json!({"type":"render","context":"peer","session_dir":"/a","view":"sibling","surface":"popup"}));
    ext.read(|f| f["view"] == "sibling" && f["root"]["type"] == "loading");
    ext.no_request(Duration::from_millis(120));

    let run = |id: u32| {
        json!({"type":"session_update","context":"window","session_dir":"/a",
        "update":{"type":"state","state":{"execution":{"active":{"run_id":id,"status":"running"}}}}})
    };
    ext.send(run(2));
    let fresh = ext.request(ROUTE);
    reply(fresh, "200 OK", &tool("confirmed plan"));
    let (mut plan, mut sibling) = (false, false);
    ext.read(|f| {
        if f.to_string().contains("confirmed plan") {
            plan |= f["view"] == "plan";
            sibling |= f["view"] == "sibling";
        }
        plan && sibling
    });
    reply(old, "200 OK", &tool("obsolete plan"));
    ext.no_request(Duration::from_millis(120));
    assert!(
        ext.frames
            .try_iter()
            .all(|f| !f.to_string().contains("obsolete plan"))
    );

    // Retrying a genuine 409 immediately must not reuse the SDK's cached error.
    ext.send(run(3));
    reply(ext.request(ROUTE), "409 Conflict", r#"{"error":"waiting"}"#);
    both_popups(&ext, |f| {
        f.to_string().contains("История чата ещё не готова.")
    });
    ext.send(json!({"type":"action","view":"plan","action":"retry_plan"}));
    let retry = ext.request(ROUTE);

    // Hold the reply: both mounted popups must retire the old retry button.
    both_popups(&ext, |f| {
        if f["root"]["type"] != "loading" {
            return false;
        }
        assert!(f["view"] == "plan" || f["view"] == "sibling", "{f}");
        assert!(!f.to_string().contains("retry_plan"));
        true
    });
    ext.send(json!({"type":"action","view":"sibling","action":"retry_plan"}));
    ext.no_request(Duration::from_millis(120));
    reply(retry, "200 OK", &tool("retry recovered"));
    both_popups(&ext, |f| f.to_string().contains("retry recovered"));

    ext.send(run(4));
    let abandoned = ext.request(ROUTE);
    // A passive refresh keeps the confirmed plan rather than blinking to
    // loading. This explicit settings output fences the earlier redraws.
    ext.render("barrier", "page", "/a");
    ext.read(|f| {
        assert_ne!(f["root"]["type"], "loading", "{f}");
        f["view"] == "barrier"
    });
    for view in ["plan", "sibling"] {
        ext.send(json!({"type":"close","view":view}));
    }
    ext.render("reopened", "popup", "/a");
    let fresh = ext.request(ROUTE);
    reply(fresh, "200 OK", &tool("reopened plan"));
    ext.read(|f| f["view"] == "reopened" && f.to_string().contains("reopened plan"));
    reply(abandoned, "200 OK", &tool("closed plan"));
    ext.no_request(Duration::from_millis(120));
    assert!(
        ext.frames
            .try_iter()
            .all(|f| !f.to_string().contains("closed plan"))
    );
}

#[test]
fn projected_tail_updates_keep_the_plan_until_a_real_turn_boundary() {
    let mut ext = Fixture::with_features(
        env!("CARGO_BIN_EXE_plan"),
        &["session.tool_state.v1", "preferences.visual.v1"],
    );
    ext.send(json!({
        "type":"session_snapshot","context":"window","session_dir":"/a",
        "state":{"execution":{"active":null}},
        "entries":[{"role":"user"},{"role":"assistant","tool":{
            "call_id":"saved","name":"update_plan","status":"done",
            "args":{"plan":[{"step":"visible plan","status":"pending"}]},"effective_args":null
        }}]
    }));
    ext.render("plan", "popup", "/a");
    let visible = |frame: &Value| frame["view"] == "plan";
    let initial = ext.read(visible);
    assert!(initial.to_string().contains("visible plan"));

    let edit = |start, removed, entries| {
        json!({
            "type":"session_update","context":"window","session_dir":"/a",
            "update":{"type":"entries","start":start,"removed":removed,"entries":entries}
        })
    };
    ext.send(edit(2, 0, json!([null, null])));
    assert_eq!(ext.read(visible)["root"], initial["root"]);
    ext.send(edit(2, 2, json!([null])));
    assert_eq!(ext.read(visible)["root"], initial["root"]);
    ext.send(edit(3, 0, json!([{"role":"user"}])));
    let cleared = ext.read(visible);
    assert!(!cleared.to_string().contains("visible plan"));
    ext.no_request(Duration::from_millis(100));
}
