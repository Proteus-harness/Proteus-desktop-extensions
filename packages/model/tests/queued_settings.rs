//! The live picker cannot submit a click from a control it retired.
use proteus_extension::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn queued_provider_switch_keeps_the_old_model_settings_read_only() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_model"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let state = |running: bool| {
        json!({
            "connected":true, "activity":{"status":if running {"running"} else {"idle"}},
            "execution":{"active": running.then(|| json!({"run_id":"first"}))},
            "config":{
                "model":{"provider":"a","name":"old"},
                "model_options":[
                    {"provider":"a","name":"old","reasoning_efforts":["low","high"]},
                    {"provider":"b","name":"new","reasoning_efforts":["low","high"]}
                ],
                "session_settings":[
                    {"id":"reasoning_effort","name":"Effort","control":{
                        "type":"select","value":"effort:low","options":[
                            {"value":"effort:low","name":"low"},{"value":"effort:high","name":"high"}
                        ]}},
                    {"id":"quality","name":"Quality","control":{
                        "type":"select","value":"standard","options":[
                            {"value":"standard","name":"Standard"},{"value":"precise","name":"Precise"}
                        ]}}
                ]
            }
        })
    };
    let action =
        |view, name, value| json!({"type":"action","view":view,"action":name,"value":value});
    let target = json!({"provider":"b","model":"new"});
    for frame in [
        json!({"type":"hello","protocol":1,"features":["session.settings.v1","widgets.picker.v4","widgets.steps.state.v1"]}),
        json!({"type":"session_snapshot","context":"w","session_dir":"/one","state":state(true)}),
        json!({"type":"render","context":"w","view":"left","surface":"popup","session_dir":"/one"}),
        json!({"type":"context","context":"peer","workspace":"/other-window","session_dir":"/one"}),
        json!({"type":"render","context":"peer","view":"right","surface":"popup","session_dir":"/one"}),
        action("right", "model", target.clone()),
        action("left", "effort", json!(1)),
        action("left", "setting:quality", json!("precise")),
        action("right", "model", json!({"provider":"a","model":"old"})),
        action("right", "effort", json!(1)),
        action("right", "setting:quality", json!("precise")),
        action("right", "model", target.clone()),
        json!({"type":"session_update","context":"w","session_dir":"/one",
            "update":{"type":"state","state":state(false)}}),
    ] {
        writeln!(input, "{frame}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let frames: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.parse().unwrap())
        .collect();
    for view in ["left", "right"] {
        let queued = frames
            .iter()
            .find(|frame| {
                frame["view"] == view && frame.to_string().contains("Модель сменится после ответа")
            })
            .unwrap();
        assert!(!queued.to_string().contains("setting:quality"));
        assert!(
            queued["root"]["children"]
                .as_array()
                .unwrap()
                .iter()
                .all(|node| { node["action"] != "effort" || node["disabled"] == true })
        );
    }
    let edits: Vec<_> = frames
        .iter()
        .filter(|frame| frame["type"] == "set_session")
        .collect();
    let stale: Vec<_> = edits
        .iter()
        .filter(|edit| edit["view"] == "left" && edit["setting"]["id"] != "model")
        .map(|edit| edit["setting"]["id"].as_str().unwrap())
        .collect();
    assert!(
        stale.is_empty(),
        "retired controls sent these settings: {stale:?}"
    );
    assert_eq!(
        json!(
            edits
                .iter()
                .map(|edit| &edit["setting"])
                .collect::<Vec<_>>()
        ),
        json!([
            {"id":"reasoning_effort","value":"effort:high"},
            {"id":"quality","value":"precise"},
            {"id":"model","value":target}
        ])
    );
    assert_eq!(
        [&edits[0]["view"], &edits[1]["view"]],
        ["right", "right"],
        "only edits made after cancelling the queued switch may be sent"
    );
    assert!(edits[..2].iter().all(|edit| edit["context"] == "peer"));
    assert!(edits.iter().all(|edit| edit["session_dir"] == "/one"));
}
