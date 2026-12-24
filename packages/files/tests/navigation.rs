#[allow(dead_code)]
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::time::Duration;

use gated_extension::{Fixture, reply};
use proteus_extension::{Value, json};

fn panel(ext: &mut Fixture, context: &str) {
    ext.send(json!({"type":"render","context":context,"view":context,
        "surface":"panel","session_dir":"/chat"}));
}

fn navigate(ext: &mut Fixture, context: &str, document: Option<&str>) {
    ext.send(
        json!({"type":"event","event":"navigation_changed","context":context,
        "session_dir":"/chat","document":document}),
    );
}

fn rows(frame: &Value) -> Option<&[Value]> {
    let rows = frame["root"]["children"]
        .as_array()?
        .iter()
        .find(|node| node["type"] == "tree")?
        .get("rows")?
        .as_array()?;
    (rows.len() == 3).then_some(rows)
}

fn selected_if_tree(frame: &Value, path: &str) -> bool {
    rows(frame).is_some() && selected(frame).contains(&path)
}

fn selected(frame: &Value) -> Vec<&str> {
    rows(frame)
        .unwrap()
        .iter()
        .filter(|row| row["selected"] == true)
        .map(|row| row["id"].as_str().unwrap())
        .collect()
}

#[test]
fn same_chat_windows_highlight_their_own_focused_document_or_none() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_files"));
    panel(&mut ext, "left");
    for _ in 0..2 {
        let (path, request) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
        let body = if path.starts_with("/workspace/list?") {
            json!({"workspace_path":"/fixture","entries":[
                {"name":"a.md","path":"a.md","kind":"file"},
                {"name":"b.md","path":"b.md","kind":"file"}]})
        } else {
            assert!(path.starts_with("/workspace/changes/paths?"), "{path}");
            json!({"repository":false,"entries":[]})
        };
        reply(request, "200 OK", &body.to_string());
    }
    ext.read(|f| f["view"] == "left" && rows(f).is_some());
    panel(&mut ext, "right");
    ext.read(|f| f["view"] == "right" && rows(f).is_some());

    let read_both = |ext: &Fixture| {
        let first = ext.read(|f| rows(f).is_some());
        let other = ext.read(|f| rows(f).is_some() && f["view"] != first["view"]);
        if first["view"] == "left" {
            (first, other)
        } else {
            (other, first)
        }
    };

    navigate(&mut ext, "left", Some("a.md"));
    let (left, right) = read_both(&ext);
    assert_eq!(selected(&left), ["a.md"]);
    assert!(
        selected(&right).is_empty(),
        "right borrowed left focus: {right}"
    );

    navigate(&mut ext, "right", Some("b.md"));
    let (left, right) = read_both(&ext);
    assert_eq!(selected(&left), ["a.md"]);
    assert_eq!(selected(&right), ["b.md"]);

    navigate(&mut ext, "right", None);
    let (left, right) = read_both(&ext);
    assert_eq!(selected(&left), ["a.md"]);
    assert!(
        selected(&right).is_empty(),
        "right kept closed document: {right}"
    );

    // Tree commands still address the window that made the choice.
    ext.send(
        json!({"type":"action","view":"right","action":"files","sequence":1,
        "value":{"id":"a.md","event":"open"}}),
    );
    let open = ext.read(|f| f["type"] == "open_document");
    assert_eq!(open["context"], "right");
    assert_eq!(open["argument"], "a.md");
    ext.send(json!({"type":"rehost","view":"right","context":"left"}));
    let rehosted = ext.read(|f| f["view"] == "right" && selected_if_tree(f, "a.md"));
    assert_eq!(selected(&rehosted), ["a.md"]);
    ext.no_request(Duration::from_millis(100));
}

#[test]
fn reopened_tree_refreshes_git_status_without_reloading_its_directory() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_files"));
    panel(&mut ext, "tree");
    for _ in 0..2 {
        let (path, pending) = ext.requests.recv_timeout(Duration::from_secs(2)).unwrap();
        let body = if path.starts_with("/workspace/list?") {
            r#"{"workspace_path":"/fixture","entries":[{"name":"file.rs","path":"file.rs","kind":"file"}]}"#
        } else {
            assert!(path.starts_with("/workspace/changes/paths?"), "{path}");
            r#"{"repository":true,"entries":[{"path":"file.rs","status":"modified"}]}"#
        };
        reply(pending, "200 OK", body);
    }
    ext.read(|f| f["view"] == "tree" && f.to_string().contains("warning"));

    ext.send(json!({"type":"close","view":"tree"}));
    ext.render("demo", "preview", "/chat");
    ext.read(|f| f["view"] == "demo");
    // The SDK's 1 s HTTP cache can expire before the tree's 5 s timer.
    ext.no_request(Duration::from_millis(1250));
    panel(&mut ext, "tree");
    let (path, pending) = ext.requests.recv_timeout(Duration::from_secs(1))
        .expect("reopened tree must refresh retired Git statuses immediately");
    assert!(path.starts_with("/workspace/changes/paths?"), "unexpected tree reload: {path}");
    reply(pending, "200 OK", r#"{"repository":true,"entries":[{"path":"file.rs","status":"untracked"}]}"#);
    ext.read(|f| f["view"] == "tree" && f.to_string().contains("file.rs")
        && f.to_string().contains("success"));
    ext.no_request(Duration::from_millis(100));
}

#[test]
fn refreshed_root_uses_the_current_workspace_caption_and_paths() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_files"));
    let respond = |ext: &Fixture, root: Option<&str>, sibling: &str| {
        loop {
            let (path, pending) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
            if path.starts_with("/workspace/list?") {
                reply(pending, "200 OK", &json!({"workspace_path":root,"entries":[
                    {"name":"a.md","path":"a.md","kind":"file"},
                    {"name":sibling,"path":sibling,"kind":"file"}]}).to_string());
                break;
            }
            assert!(path.starts_with("/workspace/changes/paths?"), "unexpected request {path}");
            reply(pending, "200 OK", r#"{"repository":false,"entries":[]}"#);
        }
    };
    panel(&mut ext, "tree");
    respond(&ext, Some("/fixture/before"), "b.md");
    let old = ext.read(|f| f["view"] == "tree" && rows(f).is_some());
    assert_eq!(rows(&old).unwrap()[0]["label"], "before");
    assert_eq!(rows(&old).unwrap()[1]["hint"], "/fixture/before/a.md");

    let refresh = |ext: &mut Fixture, root, sibling| {
        // The SDK's fixed one-second cache must expire. The new sibling row
        // fences receipt of the fresh listing independently of its root label.
        std::thread::sleep(Duration::from_millis(1100));
        ext.send(json!({"type":"event","event":"run_settled","context":"tree","session_dir":"/chat"}));
        respond(ext, root, sibling);
        panel(ext, "tree");
        ext.read(|f| {
            f["view"] == "tree" && rows(f).is_some_and(|rows| rows[2]["id"] == sibling)
        })
    };
    let frame = refresh(&mut ext, Some("/fixture/after"), "c.md");
    let current = rows(&frame).unwrap();
    assert_eq!(current[0]["label"], "after");
    assert_eq!(current[1]["id"], "a.md");
    assert_eq!(current[1]["hint"], "/fixture/after/a.md");
    assert!(current[1]["menu"].as_array().unwrap().iter().any(|item| {
        item["action"] == "copy" && item["value"] == "/fixture/after/a.md"
    }));

    // A legacy response without workspace_path retains the last known root.
    let legacy = refresh(&mut ext, None, "d.md");
    assert_eq!(rows(&legacy).unwrap()[0]["label"], "after");
    assert_eq!(rows(&legacy).unwrap()[1]["hint"], "/fixture/after/a.md");
}

#[test]
fn reopened_panel_does_not_attach_to_an_unowned_pending_directory_read() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_files"));
    ext.send(json!({"type":"render","context":"doc","view":"doc","session_dir":"/chat",
                    "surface":"document","argument":"notes.rs"}));
    for _ in 0..2 {
        let (path, stream) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
        if path.starts_with("/workspace/file?") {
            reply(stream, "200 OK", r#"{"text":"retained document"}"#);
        } else {
            assert!(path.starts_with("/workspace/changes/paths?"), "{path}");
            reply(stream, "200 OK", r#"{"repository":false,"entries":[]}"#);
        }
    }
    ext.read(|f| f["view"] == "doc" && f.to_string().contains("retained document"));
    panel(&mut ext, "first");
    let directory = "/workspace/list?path=&session_dir=%2Fchat";
    let old = ext.request(directory);
    panel(&mut ext, "sibling");
    ext.render("marker", "preview", "/chat");
    ext.read(|f| f["view"] == "marker");
    ext.no_request(Duration::from_millis(120));

    ext.send(json!({"type":"close","view":"first"}));
    panel(&mut ext, "sibling");
    ext.render("marker", "preview", "/chat");
    ext.read(|f| f["view"] == "marker");
    ext.no_request(Duration::from_millis(120));

    // The user closes the final matching panel, but keeps the doc open.
    ext.send(json!({"type":"close","view":"sibling"}));
    panel(&mut ext, "first");
    let (path, replacement) = ext.requests.recv_timeout(Duration::from_secs(2))
        .expect("a reopened panel must not be held by an ownerless pending read");
    assert_eq!(path, directory);
    let listing = |name: &str| json!({"workspace_path":"/fixture",
        "entries":[{"name":name,"path":name,"kind":"file"}]}).to_string();
    reply(old, "200 OK", &listing("old.rs"));
    reply(replacement, "200 OK", &listing("new.rs"));
    ext.read(|f| {
        let text = f.to_string();
        assert!(!text.contains("old.rs"), "a discarded reply reached the new panel");
        f["view"] == "first" && text.contains("new.rs")
    });
}
