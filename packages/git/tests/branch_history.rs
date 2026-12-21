//! A real Git process and a gated local app-server response.
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::{net::TcpStream, time::Duration};

use gated_extension::{Fixture, reply};
use proteus_extension::{Value, json};

const STATUS: &str = "/workspace/changes?session_dir=%2Fa";
const BRANCHES: &str = "/workspace/branches?session_dir=%2Fa";
const PARENT: &str = "/workspace/log?limit=1&skip=0&all=false&session_dir=%2Fa";
const FIRST: &str = "/workspace/log?limit=100&skip=0&all=false&session_dir=%2Fa";
const OLDER: &str = "/workspace/log?limit=100&skip=1&all=false&session_dir=%2Fa";

fn status(head: char, branch: &str) -> String {
    let full = head.to_string().repeat(40);
    json!({"repository":true,"branch":branch,"head":{"hash":full,"short":&full[..7]},
           "entries":[]})
    .to_string()
}

fn page(head: char, row: &str, more: bool) -> String {
    let full = head.to_string().repeat(40);
    json!({"head":full,"entries":[{"hash":full,"short":&full[..7],"summary":row}],
        "has_more":more})
    .to_string()
}

fn mount() -> Fixture {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    ext.render("panel", "panel", "/a");
    reply(ext.request(STATUS), "200 OK", &status('a', "initial"));
    assert!(status_followups(&ext, 'a', "initial", false).is_none());
    ext.read(|frame| {
        frame["view"] == "panel" && frame.to_string().contains("Открыть граф коммитов")
    });
    ext.send(json!({"type":"action","view":"panel","action":"tab","value":1}));
    ext
}

// The panel starts independent HTTP tasks; socket arrival order varies.
fn status_followups(
    ext: &Fixture,
    head: char,
    branch: &str,
    expect_first: bool,
) -> Option<TcpStream> {
    let mut branches = false;
    let mut parent = false;
    let mut first = None;
    for _ in 0..(2 + usize::from(expect_first)) {
        let (path, stream) = ext
            .requests
            .recv_timeout(Duration::from_secs(3))
            .expect("fresh branch page and independent status headers");
        match path.as_str() {
            BRANCHES if !branches => {
                branches = true;
                let body = json!({"branches":[{"name":branch}],"current":branch}).to_string();
                reply(stream, "200 OK", &body);
            }
            PARENT if !parent => {
                parent = true;
                reply(stream, "200 OK", &page(head, "root commit fixture", false));
            }
            FIRST if expect_first && first.is_none() => first = Some(stream),
            _ => panic!("unexpected GET {path}"),
        }
    }
    assert!(branches && parent);
    first
}

fn rows(root: &Value) -> Option<Vec<&str>> {
    if root["type"] == "list" && root["id"] == "log" {
        return Some(
            root["rows"]
                .as_array()?
                .iter()
                .filter_map(|row| row["label"].as_str())
                .collect(),
        );
    }
    root.as_object()?.values().find_map(|child| match child {
        Value::Array(children) => children.iter().find_map(rows),
        Value::Object(_) => rows(child),
        _ => None,
    })
}

fn history(ext: &Fixture, expected: &[&str]) {
    ext.read(|frame| frame["view"] == "panel" && rows(&frame["root"]).as_deref() == Some(expected));
}

#[test]
fn branch_history_restarts_page_zero_after_a_new_head_arrives_at_the_old_offset() {
    let mut ext = mount();
    reply(ext.request(FIRST), "200 OK", &page('a', "old top", true));
    history(&ext, &["old top"]);

    ext.send(json!({"type":"action","view":"panel","action":"more"}));
    reply(ext.request(OLDER), "200 OK", &page('b', "new older", false));
    reply(ext.request(FIRST), "200 OK", &page('b', "new top", true));
    history(&ext, &["new top"]);

    ext.send(json!({"type":"action","view":"panel","action":"more"}));
    reply(ext.request(OLDER), "200 OK", &page('b', "new older", false));
    history(&ext, &["new top", "new older"]);
    ext.no_request(Duration::from_millis(100));
}

#[test]
fn refreshed_git_status_fences_the_held_initial_branch_history_page() {
    let mut ext = mount();
    let held = ext.request(FIRST);
    // Expire the SDK's detailed status response, not the in-flight history.
    ext.no_request(Duration::from_millis(1100));
    ext.send(json!({"type":"event","context":"window","session_dir":"/a","event":"run_settled"}));
    reply(ext.request(STATUS), "200 OK", &status('b', "switched"));
    let fresh = status_followups(&ext, 'b', "switched", true).unwrap();
    reply(fresh, "200 OK", &page('b', "fresh after checkout", false));
    history(&ext, &["fresh after checkout"]);
    reply(
        held,
        "200 OK",
        &page('a', "obsolete delayed history", false),
    );
    ext.no_request(Duration::from_millis(100));
    assert!(
        ext.frames
            .try_iter()
            .all(|f| !f.to_string().contains("obsolete delayed history"))
    );
}
