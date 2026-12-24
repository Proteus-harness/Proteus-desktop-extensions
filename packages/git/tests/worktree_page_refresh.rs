//! Exercise worktree page retention through the stock Git wire and polling loop.
#[allow(dead_code)]
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use std::time::Duration;

use gated_extension::{Fixture, reply};
use proteus_extension::json;

const STATUS: &str = "/workspace/changes?session_dir=%2Fa";
const DIFF: &str = "/workspace/diff?path=a.txt&session_dir=%2Fa";

#[test]
fn remote_status_only_does_not_republish_a_large_ready_worktree_diff() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    let render = |ext: &mut Fixture| {
        ext.send(json!({"type":"render","context":"window","view":"working","surface":"document",
                        "argument":"Все изменения","session_dir":"/a"}));
    };
    let status = |ahead, added| {
        json!({"repository":true,"branch":"main","upstream":"origin/main","ahead":ahead,
               "added":added,"deleted":2,"entries":[
               {"path":"a.txt","status":"modified","revision":"same","added":1,"deleted":2}
        ]})
        .to_string()
    };
    let patch = format!("+BEGIN\n{}", "+ordinary source\n".repeat(8192));
    render(&mut ext);
    reply(ext.request(STATUS), "200 OK", &status(1, 1));
    reply(
        ext.request(DIFF),
        "200 OK",
        &json!({"path":"a.txt","kind":"text","revision":"same","patch":patch}).to_string(),
    );
    let initial = ext.read(|f| f["view"] == "working" && f.to_string().contains("+BEGIN"));
    let (path, pending) = ext.requests.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(path, STATUS);
    reply(pending, "200 OK", &status(2, 1));
    if let Ok(frame) = ext.frames.recv_timeout(Duration::from_millis(400)) {
        panic!("remote counts republished {} encoded worktree bytes", frame.to_string().len());
    }
    ext.no_request(Duration::from_millis(100));

    // An explicit render remains a publication, showing the same file text.
    render(&mut ext);
    let explicit = ext.read(|f| f["view"] == "working" && f.to_string().contains("+BEGIN"));
    assert_eq!(initial["root"], explicit["root"]);

    // A change to the document's own aggregate caption must still publish.
    let (path, pending) = ext.requests.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(path, STATUS);
    reply(pending, "200 OK", &status(2, 3));
    ext.read(|f| f["view"] == "working" && f.to_string().contains("+3 −2"));
}

#[test]
fn replacing_a_file_on_the_next_page_keeps_the_large_visible_page() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    let snapshot = |next: &str| {
        let paths = (0..40)
            .map(|n| format!("file-{n:02}.rs"))
            .chain([next.to_owned(), "tail.rs".to_owned()]);
        let rows: Vec<_> = paths
            .map(|path| {
                json!({
                    "path":path, "status":"modified", "revision":"same", "added":1
                })
            })
            .collect();
        json!({"repository":true,"branch":"main","added":42,"entries":rows}).to_string()
    };
    let patch_reply = |path: &str| {
        let body = if path == "file-00.rs" {
            format!("+first\n{}", "+ordinary source\n".repeat(8192))
        } else {
            format!("+{path}\n")
        };
        json!({"path":path,"kind":"text","revision":"same","patch":body}).to_string()
    };
    ext.send(
        json!({"type":"render","context":"window","view":"working","surface":"document",
                    "argument":"Все изменения","session_dir":"/a"}),
    );
    reply(ext.request(STATUS), "200 OK", &snapshot("next.rs"));
    for _ in 0..40 {
        let (route, request) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
        let path = route
            .strip_prefix("/workspace/diff?path=")
            .unwrap()
            .strip_suffix("&session_dir=%2Fa")
            .unwrap();
        reply(request, "200 OK", &patch_reply(path));
    }
    ext.read(|frame| frame["view"] == "working" && frame.to_string().contains("Файлы 1–40 из 42"));
    let (route, next) = ext.requests.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(route, STATUS);
    reply(next, "200 OK", &snapshot("replacement.rs"));

    ext.no_request(Duration::from_millis(500));
    assert!(
        ext.frames.try_recv().is_err(),
        "later path republished the first page"
    );

    ext.send(json!({"type":"action","view":"working","action":"changes_page","value":[0,40]}));
    for path in ["replacement.rs", "tail.rs"] {
        let (route, request) = ext.requests.recv_timeout(Duration::from_secs(4)).unwrap();
        let got = route
            .strip_prefix("/workspace/diff?path=")
            .unwrap()
            .strip_suffix("&session_dir=%2Fa")
            .unwrap();
        assert!(
            ["replacement.rs", "tail.rs"].contains(&got),
            "{path}: {got}"
        );
        reply(request, "200 OK", &patch_reply(got));
    }
    let frame = ext.read(|frame| {
        frame["view"] == "working" && frame.to_string().contains("Файлы 41–42 из 42")
    });
    assert!(frame.to_string().contains("+replacement.rs"));
    assert!(!frame.to_string().contains("+next.rs"));
}

#[test]
fn idle_worktree_poll_does_not_republish_a_large_unchanged_panel() {
    let mut ext = Fixture::start(env!("CARGO_BIN_EXE_git"));
    let status = json!({"repository":true,"branch":"main","entries":
        (0..512).map(|n| json!({"path":format!("src/ordinary-{n:04}.rs"),
            "status":"modified","revision":"same","added":1})).collect::<Vec<_>>()
    })
    .to_string();
    let choice = r#"{"current":"main","branches":[{"name":"main","current":true}]}"#;
    let mount = |ext: &mut Fixture| ext.render("git-panel", "panel", "/a");
    mount(&mut ext);
    reply(ext.request(STATUS), "200 OK", &status);
    let branches = "/workspace/branches?session_dir=%2Fa";
    let request = ext.request(branches);
    let waiting = ext.read(|frame| {
        frame["view"] == "git-panel"
            && frame.to_string().contains("ordinary-0511.rs")
            && frame.to_string().contains("Загрузка веток…")
    });
    let bytes = waiting.to_string().len();
    assert!(bytes > 300_000, "{bytes}");
    // A slow branch catalogue keeps the background loop running. The panel's
    // existing rows and loading footer have not changed while the reply is held.
    if let Ok(frame) = ext.frames.recv_timeout(Duration::from_millis(550)) {
        panic!(
            "waiting for branch data republished {} encoded bytes",
            frame.to_string().len()
        );
    }
    reply(request, "200 OK", choice);
    let mounted = ext.read(|frame| {
        frame["view"] == "git-panel"
            && frame.to_string().contains("ordinary-0511.rs")
            && !frame.to_string().contains("Загрузка веток…")
    });
    assert_ne!(mounted["root"], waiting["root"]);

    // Explicit requests still receive the full tree, even if it is equal.
    mount(&mut ext);
    let refreshed = ext.read(|frame| frame["view"] == "git-panel");
    assert_eq!(refreshed["root"], mounted["root"]);
}
