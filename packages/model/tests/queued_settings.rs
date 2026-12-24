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

#[test]
fn queued_provider_switch_survives_full_local_settings_inbox() {
    provider_switch_survives_full_local_settings_inbox(true);
}

#[test]
fn idle_model_click_survives_full_local_settings_inbox() {
    provider_switch_survives_full_local_settings_inbox(false);
}

fn provider_switch_survives_full_local_settings_inbox(initially_running: bool) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_model"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    // Read alongside the writes: 128 admitted commands and their rendered
    // updates can fill a pipe before the test reaches the idle transition.
    let mut output = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut frames = String::new();
        std::io::Read::read_to_string(&mut output, &mut frames).unwrap();
        frames
    });
    let state = |running: bool| json!({
        "connected":true,
        "execution":{"active":running.then(|| json!({"run_id":"one"}))},
        "config":{
            "model":{"provider":"a","name":"old"},
            "session_settings":[{"id":"quality","control":{
                "type":"select","value":"standard","options":[
                    {"value":"standard","name":"Standard"},
                    {"value":"precise","name":"Precise"}
                ]
            }}]
        }
    });
    let mut send = |frame: Value| writeln!(input, "{frame}").unwrap();
    send(json!({"type":"hello","protocol":1,"features":["session.settings.v1"]}));
    send(json!({"type":"session_snapshot","context":"w","session_dir":"/one","state":state(initially_running)}));
    send(json!({"type":"render","context":"w","view":"picker","surface":"popup","session_dir":"/one"}));
    for n in 0..128 {
        let value = if n % 2 == 0 { "precise" } else { "standard" };
        send(json!({"type":"action","view":"picker","action":"setting:quality","value":value}));
    }
    if !initially_running {
        send(json!({"type":"action","view":"picker","action":"model",
            "value":{"provider":"b","model":"first click"}}));
    }
    let target = json!({"provider":"b","model":"new"});
    send(json!({"type":"action","view":"picker","action":"model","value":target}));
    if initially_running {
        send(json!({"type":"session_update","context":"w","session_dir":"/one",
            "update":{"type":"state","state":state(false)}}));
    }
    send(json!({"type":"command_result","context":"w","session_dir":"/one","id":"setting-1"}));
    send(json!({"type":"command_result","context":"w","session_dir":"/one","id":"setting-2"}));
    send(json!({"type":"command_result","context":"w","session_dir":"/one","id":"setting-129",
        "error":"provider refused the switch"}));
    drop(input);
    assert!(child.wait().unwrap().success());
    let frames: Vec<Value> = reader.join().unwrap().lines()
        .map(|line| line.parse().unwrap()).collect();
    let edits: Vec<&Value> = frames.iter().filter(|frame| frame["type"] == "set_session").collect();
    assert_eq!(edits.iter().filter(|edit| edit["setting"]["id"] == "quality").count(), 128);
    assert!(frames.iter().any(|frame| frame.to_string().contains("too many pending session settings")),
        "fixture must hit the unchanged local admission limit");
    let models: Vec<_> = edits.iter().filter(|edit| edit["setting"]["id"] == "model").collect();
    assert_eq!(models.len(), 1, "locally unadmitted switch must survive until an ACK frees a slot");
    assert_eq!(models[0]["id"], "setting-129");
    assert_eq!(models[0]["setting"]["value"], target);
}

#[test]
fn queued_provider_switch_survives_an_occupied_settings_byte_budget() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_model"))
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut output = String::new();
        std::io::Read::read_to_string(&mut stdout, &mut output).unwrap();
        output
    });
    let first = "x".repeat(512 * 1024 - 96);
    let second = "y".repeat(first.len());
    let name = "fixture-model-route-alias/".repeat(8);
    let target = json!({"provider":"b","model":name});
    let state = |busy: bool| json!({
        "connected":true,
        "execution":{"active":busy.then(|| json!({"run_id":"one"}))},
        "config":{
            "model":{"provider":"a","name":"old"},
            "session_settings":[{"id":"preset","control":{
                "type":"select","value":"default","options":[
                    {"value":first,"name":"First encoded preset"},
                    {"value":second,"name":"Second encoded preset"}
                ]
            }}]
        }
    });
    let mut send = |frame: Value| writeln!(input, "{frame}").unwrap();
    send(json!({"type":"hello","protocol":1,"features":["session.settings.v1"]}));
    send(json!({"type":"session_snapshot","context":"w","session_dir":"/one","state":state(true)}));
    send(json!({"type":"render","context":"w","view":"picker","surface":"popup","session_dir":"/one"}));
    for value in [&first, &second] {
        send(json!({"type":"action","view":"picker","action":"setting:preset","value":value}));
    }
    send(json!({"type":"action","view":"picker","action":"model","value":target}));
    send(json!({"type":"session_update","context":"w","session_dir":"/one",
        "update":{"type":"state","state":state(false)}}));
    send(json!({"type":"command_result","context":"w","session_dir":"/one","id":"setting-1"}));
    send(json!({"type":"command_result","context":"w","session_dir":"/one","id":"setting-3",
        "error":"provider refused"}));
    drop(input);
    assert!(child.wait().unwrap().success());
    let output = reader.join().unwrap();
    assert!(output.contains("pending session settings exceed 1 MiB"));
    let edits: Vec<_> = output.lines().map(|line| line.parse::<Value>().unwrap())
        .filter(|frame| frame["type"] == "set_session").collect();
    assert_eq!(edits.iter().filter(|edit| edit["setting"]["id"] == "preset").count(), 2);
    let models: Vec<_> = edits.iter().filter(|edit| edit["setting"]["id"] == "model").collect();
    assert_eq!(models.len(), 1, "byte backpressure must retain the unadmitted choice");
    assert_eq!(models[0]["setting"]["value"], target);
    assert_eq!(models[0]["id"], "setting-3");
}
