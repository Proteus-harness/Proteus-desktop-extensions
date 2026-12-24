//! The automatic effort and the model queue read the same run authority.
use proteus_extension::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn automatic_effort_waits_for_authoritative_idle_and_supports_legacy_clients() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_model"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let state = |activity, execution: Option<Value>| {
        let mut state = json!({"connected":true, "activity":{"status":activity}, "config":{
            "model":{"provider":"fixture","name":"example"},
            "model_options":[{"provider":"fixture","name":"example","reasoning_efforts":["low","high"]}],
            "session_settings":[{"id":"reasoning_effort","control":{
                "type":"select","value":"_default","options":[
                    {"value":"_default","name":"Default"}, {"value":"effort:low","name":"Low"}, {"value":"effort:high","name":"High"}
                ]
            }}]
        }});
        if let Some(execution) = execution {
            state["execution"] = execution;
        }
        state
    };
    let render = |session: &str, view: &str, surface: &str| json!({"type":"render","context":session,"view":view,"surface":surface,"session_dir":session});
    let snapshot = |session: &str, state: Value| json!({"type":"session_snapshot","context":session,"session_dir":session,"state":state});
    let update = |session: &str, state: Value| {
        json!({"type":"session_update","context":session,"session_dir":session,
            "update":{"type":"state","state":state}})
    };
    let active = || json!({"active":{"run_id":"synthetic","status":"running"}});
    {
        let mut input = child.stdin.take().unwrap();
        for frame in [
            json!({"type":"hello","protocol":1,"features":["session.settings.v1"]}),
            snapshot("/modern", state("idle", Some(active()))),
            render("/modern", "main", "badge"),
            render("/modern", "during-run", "popup"),
            update("/modern", state("running", Some(json!({"active":null})))),
            render("/modern", "after-run", "popup"),
            snapshot("/legacy", state("running", None)),
            render("/legacy", "legacy", "badge"),
            render("/legacy", "legacy-during", "popup"),
            update("/legacy", state("idle", None)),
            render("/legacy", "legacy-after", "popup"),
            snapshot("/settled", state("running", Some(json!({"active":null})))),
            render("/settled", "settled", "badge"),
            render("/settled", "settled-after", "popup"),
            snapshot("/manual", state("idle", Some(active()))),
            render("/manual", "manual", "popup"),
            json!({"type":"action","view":"manual","action":"effort","value":1,"sequence":1}),
        ] {
            writeln!(input, "{frame}").unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let frames: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.parse().unwrap())
        .collect();
    let position = |name| frames.iter().position(|f| f["view"] == name).unwrap();
    let commands = |from: usize, to: usize| {
        frames[from..to]
            .iter()
            .filter(|f| f["type"] == "set_session")
            .map(|f| f["setting"].clone())
            .collect::<Vec<_>>()
    };
    let automatic = json!({"id":"reasoning_effort","value":{
        "model":{"provider":"fixture","model":"example"},"if_unset":"effort:low"
    }});
    assert_eq!(
        [
            commands(0, position("during-run")),
            commands(position("during-run"), position("after-run")),
            commands(position("after-run"), position("legacy-during")),
            commands(position("legacy-during"), position("legacy-after")),
            commands(position("legacy-after"), position("settled-after")),
            commands(position("manual"), frames.len()),
        ],
        [
            vec![],
            vec![automatic.clone()],
            vec![],
            vec![automatic.clone()],
            vec![automatic],
            vec![json!({"id":"reasoning_effort","value":"effort:high"})],
        ],
        "automatic phases: modern active/settled, legacy active/idle, initially settled; then manual"
    );
}

#[test]
fn activity_details_do_not_republish_an_unchanged_model_picker() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_model"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut output = String::new();
        std::io::Read::read_to_string(&mut stdout, &mut output).unwrap();
        output
    });

    let config = json!({
        "model":{"provider":"fixture","name":"model-0"},
        "model_options":(0..256).map(|n|
            json!({"provider":"fixture","name":format!("model-{n}")})
        ).collect::<Vec<_>>()
    });
    let state = |revision: usize, running: bool| json!({
        "connected":true,
        "activity":{
            "status":if revision % 2 == 0 { "running" } else { "waiting_approval" },
            "running_runs":2,"running_run_ids":["first", format!("run-{revision}")],
            "pending_approvals":revision % 2,"pending_user_inputs":revision
        },
        "execution":{"active":running.then(|| json!({"run_id":"first"}))},
        "config":config
    });
    let mut send = |frame: Value| writeln!(input, "{frame}").unwrap();
    send(json!({"type":"hello","protocol":1,"features":["session.settings.v1","widgets.picker.v4"]}));
    send(json!({"type":"session_snapshot","context":"w","session_dir":"/one","state":state(0, true)}));
    send(json!({"type":"render","context":"w","view":"picker","surface":"popup","session_dir":"/one"}));
    for revision in 1..=17 {
        // The seventeenth frame settles the authoritative execution even
        // though the session-list activity still reports busy.
        send(json!({"type":"session_update","context":"w","session_dir":"/one",
            "update":{"type":"state","state":state(revision, revision < 17)}}));
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    let output = reader.join().unwrap();
    let views: Vec<Value> = output.lines()
        .map(|line| line.parse::<Value>().unwrap())
        .filter(|frame| frame["type"] == "view" && frame["view"] == "picker")
        .collect();
    eprintln!("{} picker views, {} stdout bytes", views.len(), output.len());
    assert_eq!(views.len(), 2, "only mount and actual busy→idle redraw");
    assert!(views[0].to_string().contains("model-255"));
    assert_eq!(views[0]["root"], views[1]["root"]);
}
