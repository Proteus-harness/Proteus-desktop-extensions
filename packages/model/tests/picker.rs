//! Exercise the real protocol: the visible index, not the original catalog
//! index, must be used for a click after a window preference change.
use proteus_extension::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn picker_keeps_explicit_ranks_and_stable_family_version_ties() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_model"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let models = [
        "echo-1.02-early",
        "alpha-2",
        "echo-1.2-later",
        "echo-1.9",
        "echo-1.010",
        "other",
        "alpha-10",
        "echo-1..02-third",
        "echo-999999999999999999999999999999",
        "alpha-0002-preview",
    ];
    let config = json!({
        "model":{"provider":"p","name":"alpha-2"},
        "model_options": models.iter().map(|name| json!({"provider":"p","name":name})).collect::<Vec<_>>(),
    });
    for frame in [
        json!({"type":"hello","protocol":1,"features":["session.settings.v1","widgets.picker.v4","preferences.visual.v1"]}),
        json!({"type":"context","context":"w","workspace":"/test","session_dir":"/one",
        "window_visual":{"revision":2,"preferences":{"picker":{"p":{
            "order":["echo-1.9",42,"alpha-2","echo-1.9","missing"]
        }}}}}),
        json!({"type":"session_snapshot","context":"w","session_dir":"/one","state":{"config":config}}),
        json!({"type":"render","context":"w","view":"v","surface":"popup","session_dir":"/one"}),
        json!({"type":"action","view":"v","action":"models","sequence":1}),
    ] {
        writeln!(input, "{frame}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let menu = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.parse::<Value>().unwrap())
        .find(|frame| frame["root"]["transition"] == "models")
        .unwrap();
    let choices = menu["root"]["children"][0]["options"].as_array().unwrap();
    let names: Vec<_> = choices
        .iter()
        .map(|choice| choice["value"]["model"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "alpha-2",
            "echo-1.9",
            "echo-999999999999999999999999999999",
            "echo-1.010",
            "echo-1.02-early",
            "echo-1.2-later",
            "echo-1..02-third",
            "alpha-10",
            "alpha-0002-preview",
            "other",
        ]
    );
    assert_eq!(choices[0]["selected"], true);
    assert_eq!(
        choices.iter().filter(|row| row["selected"] == true).count(),
        1
    );
}

#[test]
fn window_picker_filters_and_reorders_only_the_target_route() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_model"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let config = json!({"model":{"provider":"a","name":"shared"},
        "model_options":[{"provider":"a","name":"shared"},{"provider":"a","name":"old"},
            {"provider":"a","name":"new"},{"provider":"b","name":"old"}],
        "session_settings":[{"id":"reasoning_effort","name":"Effort","control":{
            "type":"select","value":"effort:low","options":[
                {"value":"effort:low","name":"low"},{"value":"effort:medium","name":"medium"},
                {"value":"effort:high","name":"high"}]}}]});
    for frame in [
        json!({"type":"hello","protocol":1,"features":["session.settings.v1","widgets.picker.v4","preferences.visual.v1"]}),
        json!({"type":"context","context":"w","workspace":"/test","session_dir":"/one",
            "window_visual":{"revision":2,"preferences":{"picker":{"a":{"order":["new","shared"],"hidden":["old"],"hidden_efforts":{"shared":["medium"]}}}}}}),
        json!({"type":"session_snapshot","context":"w","session_dir":"/one","state":{"config":config}}),
        json!({"type":"render","context":"w","view":"v","surface":"popup","session_dir":"/one"}),
        json!({"type":"action","view":"v","action":"models","sequence":1}),
        json!({"type":"action","view":"v","action":"back","sequence":2}),
        json!({"type":"action","view":"v","action":"effort","value":1,"sequence":3}),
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
    // The effort selector follows the model directly, without a provider row.
    assert_eq!(
        frames[0]["root"]["children"][1]["options"],
        json!(["low", "high"])
    );
    let menu = frames
        .iter()
        .find(|f| f["root"]["transition"] == "models")
        .unwrap_or_else(|| panic!("{frames:?}"));
    let choices = menu["root"]["children"][0]["options"].as_array().unwrap();
    let routes: Vec<_> = choices.iter().map(|c| &c["value"]).collect();
    assert_eq!(
        json!(routes),
        json!([{"provider":"a","model":"new"},{"provider":"a","model":"shared"},{"provider":"b","model":"old"}])
    );
    let edits: Vec<_> = frames
        .iter()
        .filter(|f| f["type"] == "set_session")
        .map(|f| &f["setting"])
        .collect();
    assert_eq!(
        json!(edits),
        json!([{"id":"reasoning_effort","value":"effort:high"}])
    );
}

#[test]
fn rejected_automatic_effort_is_not_retried_by_another_badge_of_the_same_chat() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_model"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let state = |name: &str, efforts: &[&str]| {
        json!({"connected":true, "config":{
            "model":{"provider":"p","name":name},
            "model_options":[{"provider":"p","name":name,"reasoning_efforts":efforts}],
            "session_settings":[{"id":"reasoning_effort","control":{
                "type":"select","value":"_default","options":[
                    {"value":"_default"}, {"value":"effort:low"}, {"value":"effort:high"}
                ]
            }}]
        }})
    };
    let render = |context: &str, view: &str, session: &str| json!({"type":"render","context":context,"view":view,"surface":"badge","session_dir":session});
    for frame in [
        json!({"type":"hello","protocol":1,"features":["session.settings.v1"]}),
        json!({"type":"session_snapshot","context":"left","session_dir":"/one","state":state("first", &["low","high"])}),
        render("left", "left-badge", "/one"),
        render("right", "right-badge", "/one"),
        json!({"type":"command_result","context":"left","session_dir":"/one",
               "id":"setting-1","error":"fixture rejection"}),
        json!({"type":"close","view":"left-badge"}),
        render("left", "remounted-badge", "/one"),
        // The catalogue now offers a different minimum for the same model.
        json!({"type":"session_update","context":"left","session_dir":"/one",
               "update":{"type":"state","state":state("first", &["high"])}}),
        json!({"type":"command_result","context":"left","session_dir":"/one",
               "id":"setting-2","error":"fixture rejection of changed option"}),
        json!({"type":"session_update","context":"left","session_dir":"/one",
               "update":{"type":"state","state":state("next", &["low","high"])}}),
        json!({"type":"session_snapshot","context":"other","session_dir":"/two","state":state("first", &["low","high"])}),
        render("other", "other-badge", "/two"),
        json!({"type":"command_result","context":"other","session_dir":"/two",
               "id":"setting-4","error":"fixture rejection in other session"}),
        json!({"type":"render","context":"other","session_dir":"/two",
               "view":"other-popup","surface":"popup"}),
        json!({"type":"action","view":"other-popup","action":"effort","value":1,"sequence":1}),
    ] {
        writeln!(input, "{frame}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let edits: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.parse::<Value>().unwrap())
        .filter(|frame| frame["type"] == "set_session")
        .map(|frame| json!([frame["session_dir"], frame["setting"]]))
        .collect();
    let expected = |session: &str, name: &str, effort: &str| {
        json!([session, {
            "id":"reasoning_effort",
            "value":{"model":{"provider":"p","model":name},"if_unset":effort}
        }])
    };
    assert_eq!(
        edits,
        [
            expected("/one", "first", "effort:low"),
            expected("/one", "first", "effort:high"),
            expected("/one", "next", "effort:low"),
            expected("/two", "first", "effort:low"),
            json!(["/two", {"id":"reasoning_effort","value":"effort:high"}])
        ]
    );
}

#[test]
fn fallback_provider_ids_cannot_join_the_next_friendly_group() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_model"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let options: Vec<_> = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "hidden",
    ]
    .into_iter()
    .map(|provider| json!({"provider":provider,"name":"shared","hidden":provider=="hidden"}))
    .collect();
    let mut input = child.stdin.take().unwrap();
    for frame in [
        json!({"type":"hello","protocol":1,"features":["session.settings.v1","widgets.picker.v4","preferences.visual.v1"]}),
        json!({"type":"context","context":"w","workspace":"/test","session_dir":"/one",
        "window_visual":{"revision":1,"preferences":{"picker":{
            "alpha":{"label":"A"}, "bravo":{"label":"A"}, "charlie":{"label":"bravo"},
            "delta":{"label":"charlie"}, "echo":{"label":"zen"}, "foxtrot":{"label":"hidden"}
        }}}}),
        json!({"type":"session_snapshot","context":"w","session_dir":"/one","state":{"config":{
            "model":{"provider":"bravo","name":"shared"}, "model_options":options
        }}}),
        json!({"type":"render","context":"w","view":"v","surface":"popup","session_dir":"/one"}),
    ] {
        writeln!(input, "{frame}").unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let menu = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.parse::<Value>().unwrap())
        .find(|frame| frame["root"]["transition"] == "models")
        .unwrap();
    let rows: Vec<_> = menu["root"]["children"][0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["group"].as_str().unwrap(),
                row["value"]["provider"].as_str().unwrap(),
                row["selected"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("alpha", "alpha", false),
            ("bravo", "bravo", true),
            ("charlie", "charlie", false),
            ("delta", "delta", false),
            ("hidden", "foxtrot", false),
            ("zen", "echo", false),
        ]
    );
}
