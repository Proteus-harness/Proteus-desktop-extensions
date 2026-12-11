//! Independent settings previews in one genuine SDK session.
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn preview_selection_belongs_to_one_mount() {
    let mut process = Command::new(env!("CARGO_BIN_EXE_files"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"{"type":"hello","protocol":4}
{"type":"context","context":"w","session_dir":"/fixture"}
{"type":"render","context":"w","session_dir":"/fixture","surface":"preview","view":"left"}
{"type":"action","view":"left","action":"files","value":{"id":"src/main.rs"}}
{"type":"render","context":"w","session_dir":"/fixture","surface":"preview","view":"right"}
{"type":"close","view":"left"}
{"type":"render","context":"w","session_dir":"/fixture","surface":"preview","view":"left"}
"#,
        )
        .unwrap();
    let result = process.wait_with_output().unwrap();
    assert!(result.status.success());
    let frames = String::from_utf8(result.stdout).unwrap();
    let shown: Vec<_> = frames
        .lines()
        .map(|line| {
            let frame: serde_json::Value = serde_json::from_str(line).unwrap();
            let rows = frame["root"]["rows"].as_array().unwrap();
            assert!(
                rows.iter().all(|row| row.get("menu").is_none()),
                "the demo must not advertise live workspace operations"
            );
            let selected = rows
                .iter()
                .filter(|row| row["selected"] == true)
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            (frame["view"].as_str().unwrap().to_owned(), selected)
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("left".into(), vec![]),
            ("left".into(), vec!["src/main.rs".into()]),
            ("right".into(), vec![]),
            ("left".into(), vec![]),
        ]
    );
}
