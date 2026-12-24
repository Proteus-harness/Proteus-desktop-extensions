//! A real Files child with a deliberately failing first workspace listing.
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::time::Duration;

use gated_extension::{Fixture, reply};
use proteus_extension::{Value, json};

fn has_path(frame: &Value, path: &str) -> bool {
    frame["view"] == "tree"
        && frame["root"]["children"]
            .as_array()
            .is_some_and(|children| {
                children.iter().any(|child| {
                    child["rows"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|row| row["id"] == path))
                })
            })
}

#[test]
fn expand_all_retries_after_a_transient_listing_error() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_files"));
    ext.render("tree", "panel", "/a");
    for _ in 0..2 {
        let (path, request) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
        match path.as_str() {
            "/workspace/changes/paths?session_dir=%2Fa" => {
                reply(request, "200 OK", r#"{"repository":false,"entries":[]}"#);
            }
            "/workspace/list?path=&session_dir=%2Fa" => reply(
                request,
                "200 OK",
                r#"{"workspace_path":"/fixture","entries":[{"name":"src","path":"src","kind":"directory"}]}"#,
            ),
            _ => panic!("unexpected request: {path}"),
        }
    }
    let src = "/workspace/list?path=src&session_dir=%2Fa";
    reply(
        ext.request(src),
        "503 Service Unavailable",
        r#"{"error":"standby"}"#,
    );
    ext.read(|frame| has_path(frame, "src"));

    // Keep the established SDK one-second negative-cache TTL. Passive
    // redraws do not retry a terminal listing in the Files tree.
    ext.no_request(Duration::from_millis(1500));
    ext.send(json!({"type":"action","view":"tree","action":"expand-all","value":"src"}));
    let (path, request) = ext
        .requests
        .recv_timeout(Duration::from_secs(2))
        .expect("explicit Expand All must retry the earlier failed src listing");
    assert_eq!(path, src);
    reply(
        request,
        "200 OK",
        r#"{"entries":[{"name":"lib","path":"src/lib","kind":"directory"},{"name":"main.rs","path":"src/main.rs","kind":"file"}]}"#,
    );
    reply(
        ext.request("/workspace/list?path=src%2Flib&session_dir=%2Fa"),
        "200 OK",
        r#"{"entries":[{"name":"lib.rs","path":"src/lib/lib.rs","kind":"file"}]}"#,
    );
    ext.read(|frame| has_path(frame, "src/lib/lib.rs"));
}

#[test]
fn live_tree_revalidation_preserves_same_rows_then_updates_changed_labels() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_files"));
    let listing = |label: &str, prefix: &str| {
        json!({"workspace_path":"/fixture","entries":[
            {"name":label,"path":format!("{prefix}notes.rs"),"kind":"file"}
        ]}).to_string()
    };
    let respond = |ext: &Fixture, body: &str| {
        let mut requests = 0;
        loop {
            let (path, request) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
            requests += 1;
            match path.as_str() {
                "/workspace/changes/paths?session_dir=%2Fa" => {
                    assert_eq!(requests, 1);
                    reply(request, "200 OK", r#"{"repository":false,"entries":[]}"#);
                }
                "/workspace/list?path=&session_dir=%2Fa" => {
                    reply(request, "200 OK", body);
                    break;
                }
                _ => panic!("unexpected request: {path}"),
            }
        }
    };
    ext.render("tree", "panel", "/a");
    respond(&ext, &listing("notes.rs", "./"));
    let original = ext.read(|frame| has_path(frame, "notes.rs"));
    let revalidate = |ext: &mut Fixture| {
        // Allow the SDK's short GET cache to expire; the event invalidates
        // the package's directory freshness without closing its panel.
        std::thread::sleep(Duration::from_millis(1100));
        ext.send(json!({"type":"event","context":"window","session_dir":"/a",
                       "event":"run_settled"}));
    };
    revalidate(&mut ext);
    respond(&ext, &listing("notes.rs", ""));
    ext.render("tree", "panel", "/a");
    let same = ext.read(|frame| has_path(frame, "notes.rs"));
    assert_eq!(same["root"], original["root"]);
    revalidate(&mut ext);
    respond(&ext, &listing("renamed label", ""));
    ext.read(|frame| has_path(frame, "notes.rs") && frame.to_string().contains("renamed label"));
}

#[test]
fn collapsing_a_large_file_only_folder_releases_its_listing_until_reopened() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_files"));
    let folder = "/workspace/list?path=generated&session_dir=%2Fa";
    ext.render("tree", "panel", "/a");
    for _ in 0..3 {
        let (path, request) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
        let response =
            match path.as_str() {
                "/workspace/changes/paths?session_dir=%2Fa" => {
                    json!({"repository":false,"entries":[]})
                }
                "/workspace/list?path=&session_dir=%2Fa" => json!({"workspace_path":"/fixture",
                "entries":[{"name":"generated","path":"generated","kind":"directory"}]}),
                path if path == folder => {
                    let entries: Vec<_> = (0..512).map(|i| json!({
                    "path":format!("generated/long-path-{i:04}-artifact.txt"),"kind":"file"
                })).collect();
                    json!({"entries":entries})
                }
                _ => panic!("unexpected GET: {path}"),
            };
        reply(request, "200 OK", &response.to_string());
    }
    ext.read(|frame| has_path(frame, "generated"));
    let click = |ext: &mut Fixture, event: &str| {
        ext.send(json!({
            "type":"action","view":"tree","action":"files",
            "value":{"id":"generated","event":event}
        }))
    };
    let last = "generated/long-path-0511-artifact.txt";
    click(&mut ext, "expand");
    ext.read(|frame| has_path(frame, last));
    click(&mut ext, "collapse");
    ext.read(|frame| has_path(frame, "generated") && !has_path(frame, last));
    // Cache TTL is one second; the collapse must not re-fetch for lookahead.
    ext.no_request(Duration::from_millis(1150));
    click(&mut ext, "expand");
    let (path, request) = ext
        .requests
        .recv_timeout(Duration::from_secs(1))
        .expect("reopening must read the released listing before the normal poll");
    assert_eq!(path, folder);
    reply(
        request,
        "200 OK",
        r#"{
        "entries":[{"name":"latest.txt","path":"generated/latest.txt","kind":"file"}]
    }"#,
    );
    let reopened = ext.read(|frame| has_path(frame, "generated/latest.txt"));
    assert!(!has_path(&reopened, last));
}
