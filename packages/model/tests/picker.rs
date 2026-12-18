//! Exercise the real protocol: the visible index, not the original catalog
//! index, must be used for a click after a window preference change.
use proteus_extension::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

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
