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
