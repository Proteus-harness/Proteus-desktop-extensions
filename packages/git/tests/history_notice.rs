#[allow(dead_code)]
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::{net::TcpStream, time::Duration};

use gated_extension::{Fixture, reply};
use proteus_extension::{Value, json};

fn tabs(root: &Value) -> Option<&[Value]> {
    if root["type"] == "tabs" {
        return root["tabs"].as_array().map(Vec::as_slice);
    }
    root["children"].as_array()?.iter().find_map(tabs)
}

fn danger(root: &Value, fragment: &str) -> bool {
    (root["tone"] == "danger"
        && root["text"]
            .as_str()
            .is_some_and(|text| text.contains(fragment)))
        || root["children"]
            .as_array()
            .is_some_and(|nodes| nodes.iter().any(|node| danger(node, fragment)))
}

fn action(ext: &mut Fixture, view: &str, sequence: u64, name: &str, value: Value) {
    ext.send(json!({"type":"action","view":view,"sequence":sequence,"action":name,"value":value}));
}

fn page(title: &str, more: bool) -> String {
    let head = "a".repeat(40);
    let hash = if more { head.clone() } else { "b".repeat(40) };
    json!({"head":head,"has_more":more,"entries":[{"hash":hash,"summary":title}]}).to_string()
}

const FIRST: &str = "/workspace/log?limit=100&skip=0&all=false&session_dir=%2Fa";
const NEXT: &str = "/workspace/log?limit=100&skip=1&all=false&session_dir=%2Fa";
const FAILURE: &str = "branch page fixture unavailable";
const WORKTREE: &str = "Нет сообщения коммита";

fn request(ext: &Fixture, want: &str) -> TcpStream {
    loop {
        let (path, request) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
        if path.starts_with("/workspace/branches?") {
            reply(
                request,
                "200 OK",
                r#"{"current":"main","branches":[{"name":"main"}]}"#,
            );
        } else {
            assert_eq!(path, want);
            return request;
        }
    }
}

#[test]
fn failed_branch_page_belongs_to_history_not_the_other_worktree_view() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    ext.render("history", "panel", "/a");
    reply(
        ext.request("/workspace/changes?session_dir=%2Fa"),
        "200 OK",
        r#"{"repository":true,"branch":"main","entries":[{"path":"file.txt","status":"modified","staged":false}]}"#,
    );
    ext.read(|frame| frame["view"] == "history" && tabs(&frame["root"]).is_some());

    ext.send(json!({"type":"render","context":"other","view":"changes",
        "surface":"panel","session_dir":"/a"}));
    ext.read(|frame| frame["view"] == "changes" && tabs(&frame["root"]).is_some());

    action(&mut ext, "history", 1, "tab", json!(1));
    reply(request(&ext, FIRST), "200 OK", &page("first commit", true));
    ext.read(|f| f["view"] == "history" && f.to_string().contains("first commit"));

    // The other window already has a normal worktree validation message.
    // A missing commit message triggers no write; no repository is touched.
    action(&mut ext, "changes", 1, "commit", json!(" "));
    ext.read(|f| {
        f["view"] == "changes" && tabs(&f["root"]).is_some_and(|tabs| danger(&tabs[0], WORKTREE))
    });

    action(&mut ext, "history", 2, "more", Value::Null);
    reply(
        request(&ext, NEXT),
        "500 Internal Server Error",
        &json!({"error": FAILURE}).to_string(),
    );
    let error = ext.read(|f| f["view"] == "history" && f.to_string().contains(FAILURE));
    let frames = tabs(&error["root"]).unwrap();
    let [changes, history] = [&frames[0], &frames[1]];
    assert!(
        !danger(changes, FAILURE),
        "history error leaked into Changes: {changes}"
    );
    assert!(
        danger(changes, WORKTREE),
        "history overwrote Changes: {changes}"
    );
    assert!(
        danger(history, FAILURE) && history.to_string().contains("first commit"),
        "{history}"
    );

    // An action queued on the other pane before its tab switch does not
    // restart pagination. Wait for the SDK's short failed-response cache.
    ext.no_request(Duration::from_millis(1200));
    action(&mut ext, "changes", 2, "more", Value::Null);
    let sibling = ext.read(|f| f["view"] == "changes" && f["sequence"] == 2);
    assert!(!sibling.to_string().contains(FAILURE), "{sibling}");
    assert!(
        tabs(&sibling["root"]).is_some_and(|tab| danger(&tab[0], WORKTREE)),
        "{sibling}"
    );
    ext.no_request(Duration::from_millis(120));

    action(&mut ext, "history", 3, "more", Value::Null);
    reply(request(&ext, NEXT), "200 OK", &page("second commit", false));
    let retried = ext.read(|f| f["view"] == "history" && f.to_string().contains("second commit"));
    assert!(!retried.to_string().contains(FAILURE), "{retried}");
}
