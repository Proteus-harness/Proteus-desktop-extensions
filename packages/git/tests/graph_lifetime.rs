//! Loaded graph pages belong to the last mounted graph, not the Git badge.
#[allow(dead_code)]
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::time::Duration;

use gated_extension::{Fixture, reply};
use proteus_extension::json;

const REFS: &str = "/workspace/changes/refs?session_dir=%2Fa";
const FIRST: &str = "/workspace/log?limit=100&skip=0&all=true&session_dir=%2Fa";
const NEXT: &str = "/workspace/log?limit=100&skip=1&all=true&session_dir=%2Fa";
const REV: &str = r#"{"refs_revision":"fixture-refs"}"#;

fn graph(ext: &mut Fixture, view: &str, window: &str) {
    ext.send(
        json!({"type":"render","context":window,"view":view,"surface":"document",
        "session_dir":"/a","argument":"Граф коммитов"}),
    );
}

fn page(index: usize, title: &str, more: bool) -> String {
    json!({
        "head":format!("{:040x}",1), "has_more":more,
        "entries":[{"hash":format!("{index:040x}"),"summary":title}]
    })
    .to_string()
}

#[test]
fn sibling_keeps_loaded_pages_but_last_graph_rebind_reopens_at_page_zero() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    graph(&mut ext, "first", "window");
    reply(ext.request(REFS), "200 OK", REV);
    reply(ext.request(FIRST), "200 OK", &page(1, "first page", true));
    ext.read(|f| f["view"] == "first" && f.to_string().contains("first page"));
    graph(&mut ext, "second", "peer");
    ext.read(|f| f["view"] == "second" && f.to_string().contains("first page"));

    ext.send(json!({"type":"action","view":"second","action":"graph_more"}));
    reply(
        ext.request(NEXT),
        "200 OK",
        &page(2, "obsolete tail", false),
    );
    ext.read(|f| f["view"] == "second" && f.to_string().contains("obsolete tail"));

    ext.send(json!({"type":"close","view":"first"}));
    graph(&mut ext, "second", "peer");
    ext.read(|f| f["view"] == "second" && f.to_string().contains("obsolete tail"));

    ext.send(
        json!({"type":"render","context":"peer","view":"second","surface":"preview",
        "session_dir":"/a"}),
    );
    ext.read(|f| f["view"] == "second" && f.to_string().contains("git-preview"));
    graph(&mut ext, "second", "peer");
    // Refs may still be in the SDK's short cache. The graph's page zero
    // must use a new generation regardless of either cache's age.
    loop {
        let (path, pending) = ext
            .requests
            .recv_timeout(Duration::from_secs(4))
            .expect("reopened graph must request page zero");
        if path == REFS {
            reply(pending, "200 OK", REV);
        } else {
            assert_eq!(path, FIRST);
            reply(pending, "200 OK", &page(1, "reopened page zero", false));
            break;
        }
    }
    ext.read(|f| {
        assert!(!f.to_string().contains("obsolete tail"), "{f}");
        f["view"] == "second" && f.to_string().contains("reopened page zero")
    });
}

#[test]
fn unchanged_refs_poll_does_not_republish_the_unselected_graph() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    graph(&mut ext, "graph", "window");
    reply(ext.request(REFS), "200 OK", REV);
    let entries: Vec<_> = (1..=100)
        .map(|index| json!({
            "hash":format!("{index:040x}"), "summary":format!("fixture commit {index}")
        }))
        .collect();
    let first = json!({"head":format!("{:040x}",1),"has_more":true,"entries":entries});
    reply(ext.request(FIRST), "200 OK", &first.to_string());
    let initial = ext.read(|f| f["view"] == "graph" && f.to_string().contains("fixture commit 100"));
    let (path, pending) = ext.requests.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(path, REFS, "must still check Git refs on the ordinary timer");
    reply(pending, "200 OK", REV);
    if let Ok(frame) = ext.frames.recv_timeout(Duration::from_millis(400)) {
        panic!("unchanged refs republished {} encoded bytes", frame.to_string().len());
    }

    ext.send(json!({"type":"action","view":"graph","action":"close_commit_details","sequence":17}));
    let action = ext.read(|f| {
        if f["view"] != "graph" {
            return false;
        }
        assert_eq!(f["sequence"], 17, "a late untouched poll published an old frame");
        true
    });
    assert_eq!(initial["root"], action["root"], "explicit action still acknowledges");
    graph(&mut ext, "graph", "window");
    let explicit = ext.read(|f| f["view"] == "graph" && f.to_string().contains("fixture commit 100"));
    assert_eq!(initial["root"], explicit["root"], "explicit render remains exact");

    let (path, pending) = ext.requests.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(path, REFS);
    reply(pending, "200 OK", r#"{"refs_revision":"changed-refs"}"#);
    let mut changed = first;
    changed["entries"][0]["summary"] = json!("updated first page");
    reply(ext.request(FIRST), "200 OK", &changed.to_string());
    ext.read(|f| f["view"] == "graph" && f.to_string().contains("updated first page"));

    ext.send(json!({"type":"action","view":"graph","action":"graph_more"}));
    let next = "/workspace/log?limit=100&skip=100&all=true&session_dir=%2Fa";
    reply(ext.request(next), "200 OK", &page(101, "appended graph page", false));
    ext.read(|f| f["view"] == "graph" && f.to_string().contains("appended graph page"));
}

#[test]
fn sibling_graph_reuses_the_inspector_after_sdk_handoff() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    graph(&mut ext, "first", "window");
    reply(ext.request(REFS), "200 OK", REV);
    let hash = format!("{:040x}", 1);
    reply(ext.request(FIRST), "200 OK", &page(1, "first page", false));
    ext.read(|f| f["view"] == "first" && f.to_string().contains("first page"));

    ext.send(json!({"type":"action","view":"first","action":"graph_log",
        "value":{"id":hash,"event":"select"}}));
    let route = format!("/workspace/commit?hash={hash}&session_dir=%2Fa");
    let compact = json!({"commit_summary":{"hash":hash,"short":"0000000",
        "summary":"first page","body":"inspector body marker","files":[]}});
    reply(ext.request(&route), "200 OK", &compact.to_string());
    ext.read(|f| f["view"] == "first" && f.to_string().contains("inspector body marker"));

    graph(&mut ext, "second", "peer");
    ext.read(|f| f["view"] == "second" && f.to_string().contains("inspector body marker"));
    ext.no_request(Duration::from_millis(100));
}

#[test]
fn changed_refs_do_not_replay_a_pending_more_on_the_new_graph() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    graph(&mut ext, "graph", "window");
    reply(ext.request(REFS), "200 OK", REV);
    reply(ext.request(FIRST), "200 OK", &page(1, "old graph first page", true));
    ext.read(|f| f["view"] == "graph" && f.to_string().contains("old graph first page"));

    ext.send(json!({"type":"action","view":"graph","action":"graph_more"}));
    let held = ext.request(NEXT);
    // Force a ref read through a normal Git event while the old continuation
    // remains in flight; that read takes priority over no new user action.
    ext.no_request(Duration::from_millis(1100));
    ext.send(json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"}));
    reply(ext.request(REFS), "200 OK", r#"{"refs_revision":"new-refs"}"#);
    reply(ext.request(FIRST), "200 OK", &page(3, "new graph first page", true));
    ext.read(|f| f["view"] == "graph" && f.to_string().contains("new graph first page"));
    reply(held, "200 OK", &page(2, "obsolete continuation", false));
    match ext.requests.recv_timeout(Duration::from_millis(250)) {
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        Ok((path, _)) => panic!("old graph click unexpectedly read {path}"),
        Err(error) => panic!("graph worker disconnected: {error}"),
    }

    ext.send(json!({"type":"action","view":"graph","action":"graph_more"}));
    reply(ext.request(NEXT), "200 OK", &page(4, "new graph continuation", false));
    ext.read(|f| {
        let text = f.to_string();
        assert!(!text.contains("obsolete continuation"), "{f}");
        f["view"] == "graph" && text.contains("new graph continuation")
    });
}
