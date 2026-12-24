//! A single diff may arrive after the workspace status changed.
#[allow(dead_code)]
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use gated_extension::{Fixture, reply};
use proteus_extension::{Value, json};

fn worktree_diff(status_revision: Value, diff_revision: Value) -> Value {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    ext.send(json!({"type":"render","context":"window","view":"patch",
        "surface":"document","argument":"a.txt","session_dir":"/a"}));
    let status = json!({"repository":true,"entries":[{
        "path":"a.txt","status":"modified","staged":true,"revision":status_revision
    }]});
    reply(
        ext.request("/workspace/changes?session_dir=%2Fa"),
        "200 OK",
        &status.to_string(),
    );
    let diff = json!({"path":"a.txt","kind":"text","revision":diff_revision,"patch":"+latest\n"});
    reply(
        ext.request("/workspace/diff?path=a.txt&session_dir=%2Fa"),
        "200 OK",
        &diff.to_string(),
    );
    ext.read(|frame| {
        frame["type"] == "view"
            && frame["view"] == "patch"
            && frame["root"].to_string().contains("+latest")
    })["root"]
        .take()
}

#[test]
fn different_status_revision_never_labels_a_new_diff_with_old_file_controls() {
    for (status_revision, diff_revision, controls_match) in [
        (json!("old"), json!("new"), false),
        (json!("current"), json!("current"), true),
        (Value::Null, json!("current"), true),
        (json!("current"), Value::Null, true),
    ] {
        let root = worktree_diff(status_revision, diff_revision);
        let header = root["children"][0]["children"].as_array().unwrap();
        let has = |action: &str| header.iter().any(|button| button["action"] == action);
        assert!(has("copy"));
        assert_eq!(has("unstage"), controls_match);
        assert_eq!(has("discard"), controls_match);
        assert_eq!(root["children"][1]["patch"], "+latest\n");
        assert_eq!(
            root["children"][1]["files"][0]["status"],
            if controls_match { "modified" } else { "" }
        );
    }
}
