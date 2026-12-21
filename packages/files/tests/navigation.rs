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
