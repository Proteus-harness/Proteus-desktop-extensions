#[allow(dead_code)]
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::time::Duration;

use gated_extension::{Fixture, reply};
use proteus_extension::{Value, json};

fn restore(ext: &mut Fixture, view: &str, path: &str) {
    ext.send(json!({"type":"render","context":"window","view":view,
        "surface":"document","session_dir":"/a","argument":path}));
}

fn file(ext: &Fixture, wanted: &str, marker: &str) {
    loop {
        let (url, request) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
        if url.starts_with("/workspace/changes/paths?") {
            reply(request, "200 OK", r#"{"repository":false,"entries":[]}"#);
        } else if url.starts_with("/workspace/list?") {
            reply(
                request,
                "200 OK",
                r#"{"workspace_path":"/fixture","entries":[{"path":"source.md","name":"source.md","kind":"file"}]}"#,
            );
        } else {
            assert!(url.starts_with("/workspace/file?"), "{url}");
            let current = url.contains(&format!("path={wanted}&"));
            let text = if current { marker } else { "previous file" };
            reply(
                request,
                "200 OK",
                &json!({"kind":"text","text":text}).to_string(),
            );
            if current {
                return;
            }
        }
    }
}

fn body(frame: &Value, view: &str, marker: &str) -> bool {
    frame["view"] == view && frame["root"]["children"][1].to_string().contains(marker)
}

#[test]
fn renamed_restored_preview_does_not_inherit_the_gone_destinations_source_mode() {
    let mut ext = Fixture::with_features(env!("CARGO_BIN_EXE_files"), &["documents.retarget.v1"]);
    restore(&mut ext, "former", "renamed.md");
    file(&ext, "renamed.md", "former markdown");
    ext.read(|f| body(f, "former", "former markdown"));
    ext.send(
        json!({"type":"action","view":"former","sequence":1,"action":"document-mode",
        "value":["renamed.md","source"]}),
    );
    ext.read(|f| f["view"] == "former" && f["root"]["children"][1]["type"] == "code");
    ext.send(json!({"type":"close","view":"former"}));

    restore(&mut ext, "current", "source.md");
    file(&ext, "source.md", "current markdown");
    let original = ext.read(|f| body(f, "current", "current markdown"));
    assert_eq!(original["root"]["children"][1]["type"], "content");
    ext.render("tree", "panel", "/a");
    loop {
        let (url, request) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
        if url.starts_with("/workspace/changes/paths?") {
            reply(request, "200 OK", r#"{"repository":false,"entries":[]}"#);
        } else {
            assert!(url.starts_with("/workspace/list?"), "{url}");
            reply(
                request,
                "200 OK",
                r#"{"workspace_path":"/fixture","entries":[{"path":"source.md","name":"source.md","kind":"file"}]}"#,
            );
            break;
        }
    }
    ext.read(|f| f["view"] == "tree" && f["root"].to_string().contains("source.md"));
    ext.send(
        json!({"type":"action","view":"tree","sequence":1,"action":"rename",
        "value":{"value":"source.md","text":"renamed.md"}}),
    );
    reply(
        ext.request("/workspace/rename?session_dir=%2Fa"),
        "200 OK",
        r#"{"ok":true}"#,
    );
    let moved = ext.read(|f| f["type"] == "retarget_document");
    assert_eq!(moved["from"], "source.md");
    assert_eq!(moved["to"], "renamed.md");
    restore(&mut ext, "current", "renamed.md");
    file(&ext, "renamed.md", "moved markdown");
    let rendered = ext.read(|f| body(f, "current", "moved markdown"));
    assert_eq!(
        rendered["root"]["children"][1]["type"], "content",
        "{rendered}"
    );
}
