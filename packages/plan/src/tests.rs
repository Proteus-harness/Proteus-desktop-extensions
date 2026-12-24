use std::borrow::Cow;

use super::*;
use model::{Snapshot, Status};
use proteus_extension::json;

#[test]
fn plan_projects_run_keys_before_mount_and_preserves_active_presence() {
    let project = Plan::project_session_state().unwrap();
    let mut host = Host::default();
    let mut extension = Plan::default();
    host.entries = vec![user(), plan("preserved", "pending")];
    extension
        .render(&mut host, "preview", Surface::Preview, None)
        .unwrap();
    assert!(host.state.is_none());
    for (mut state, expected) in [
        (Value::Null, Value::Null),
        (json!({"connected":true}), json!({})),
        (json!({"execution":null}), json!({"execution":null})),
        (json!({"execution":{}}), json!({"execution":{}})),
        (
            json!({"execution":{"active":null,"last":null}}),
            json!({"execution":{"active":null,"last":null}}),
        ),
        (
            json!({"execution":{"active":{"options":{}},"other":123}}),
            json!({"execution":{"active":{}}}),
        ),
        (
            json!({"execution":{
                "active":{"run_id":"r","status":"running","options":{"intent":"other"}},
                "last":{"run_id":"prior","status":"error","error":"diagnostic"}
            }, "config":{"model_options":["other"]}, "pending":{"requests":[1,2]}}),
            json!({"execution":{
                "active":{"run_id":"r","status":"running"},
                "last":{"run_id":"prior","status":"error"}
            }}),
        ),
    ] {
        project(&mut state);
        assert_eq!(state, expected);
        project(&mut state);
        host.state = Some(state);
        extension
            .render(&mut host, "view", Surface::Page, None)
            .unwrap();
        assert_eq!(host.state, Some(expected));
        assert_eq!(host.entries, [user(), plan("preserved", "pending")]);
    }
}

fn call(args: Value) -> Value {
    json!({"role":"assistant", "tool":{
        "name":"update_plan", "status":"done", "args":args
    }})
}

fn plan(label: &str, status: &str) -> Value {
    call(json!({"plan":[{"step":label,"status":status}]}))
}

fn user() -> Value {
    json!({"role":"user", "tool":null})
}

fn current(entries: &[Value], running: bool) -> Option<Snapshot<'_>> {
    let selection = model::CurrentTool::default();
    let turn = selection.find(entries, running);
    let popup = turn.with_visible_rows(|rows| {
        Snapshot::from_steps(model::borrowed_steps(rows).map(|step| model::Step {
            text: Cow::Owned(step.text.into_owned()),
            status: step.status,
        }))
    });
    // Start a second selection with the badge so the two readers do not
    // prove each other right by reusing the same cached progress.
    let other = model::CurrentTool::default();
    let badge = other.find(entries, running);
    let summary = badge.summary();
    assert_eq!(summary, popup.as_ref().map(Snapshot::summary));
    assert_eq!(turn.summary(), summary);
    assert_eq!(
        badge.with_visible_rows(|rows| presentation::details(model::borrowed_steps(rows))),
        popup
            .as_ref()
            .map(|snapshot| presentation::details(&snapshot.steps)),
    );
    popup
}

#[test]
fn shared_current_tool_rechecks_the_turn_boundary_and_running_eligibility() {
    let mut mounted = MountedEntries::default();
    let mut draft = plan("draft", "pending");
    draft["tool"]["status"] = json!("running");
    let mut rows = vec![user(), plan("saved", "pending"), draft];
    let mut label = |rows: &[Value], epoch, running| {
        mounted.prepare(1, epoch);
        mounted
            .current
            .find(rows, running)
            .with_visible_rows(|rows| {
                model::borrowed_steps(rows)
                    .next()
                    .unwrap()
                    .text
                    .into_owned()
            })
    };
    assert_eq!(label(&rows, 1, true).as_deref(), Some("draft"));
    assert_eq!(label(&rows, 1, false).as_deref(), Some("saved"));
    assert_eq!(label(&rows, 1, true).as_deref(), Some("draft"));
    rows[1] = user();
    assert_eq!(label(&rows, 2, false), None);
    rows[1] = plan("replacement", "in_progress");
    assert_eq!(label(&rows, 3, false).as_deref(), Some("replacement"));

    // Settled first: skip all drafts, but retain the newest for a live view.
    rows.push(plan("latest", "pending"));
    rows[3]["tool"]["status"] = json!("running");
    assert_eq!(label(&rows, 4, false).as_deref(), Some("replacement"));
    assert_eq!(label(&rows, 4, true).as_deref(), Some("latest"));
    rows[2] = user();
    assert_eq!(label(&rows, 5, true).as_deref(), Some("latest"));
    assert_eq!(label(&rows, 5, false), None);
}

#[test]
fn current_badge_counts_follow_the_selected_row_and_revision() {
    let mut mounted = MountedEntries::default();
    let mut draft = call(json!(
        r#"{"plan":[{"step":"done","status":"completed"},{"step":"next","status":"pending"}]}"#
    ));
    draft["tool"]["status"] = json!("running");
    let mut entries = [plan("saved", "pending"), draft];
    for _ in 0..2 {
        mounted.prepare(1, 1);
        assert_eq!(
            mounted.current.find(&entries, true).summary().as_deref(),
            Some("План 1/2")
        );
        assert_eq!(
            mounted.current.find(&entries, false).summary().as_deref(),
            Some("План 0/1")
        );
    }
    entries[1] = plan("replacement", "completed");
    mounted.prepare(1, 2);
    assert_eq!(
        mounted.current.find(&entries, true).summary().as_deref(),
        Some("План 1/1")
    );
    assert_eq!(mounted.current.find(&entries, false).summary(), None);
}

#[test]
fn effective_arguments_and_encoded_arguments_share_the_parser() {
    let mut entry = plan("original", "pending");
    entry["tool"]["effective_args"] = json!({"plan":[
        {"step":"edited", "status":"in_progress"},
        {"step":"finished", "status":"completed"},
        {"step":42, "status":"pending"},
        {"step":"missing status"},
        "bad"
    ]});
    let typed = [entry.clone()];
    let edited = current(&typed, true).unwrap();
    assert_eq!(edited.steps.len(), 2);
    assert_eq!(edited.steps[0].text, "edited");
    assert_eq!(edited.steps[0].status, Status::InProgress);
    assert_eq!(edited.summary(), "План 1/2");
    entry["tool"]["effective_args"] = json!(entry["tool"]["effective_args"].to_string());
    assert_eq!(current(&[entry], true), Some(edited));

    let encoded = call(json!(
        "{\"plan\":[{\"step\":\"encoded\",\"status\":\"pending\"}]}"
    ));
    assert_eq!(current(&[encoded], false).unwrap().steps[0].text, "encoded");
}

#[test]
fn immediate_plan_borrows_typed_step_text_but_decoded_and_cached_plans_own_it() {
    let tool = json!({"args":{"plan":[{"step":"previous","status":"pending"}]},
                      "effective_args":{"plan":[{"step":"новый шаг","status":"in_progress"}]}});
    let projected = Snapshot::from_tool(Cow::Borrowed(&tool));
    let source = tool["effective_args"]["plan"][0]["step"].as_str().unwrap();
    assert!(matches!(&projected.steps[0].text, Cow::Borrowed(text) if std::ptr::eq(*text, source)));

    let source_ptr = source.as_ptr();
    let retained = Snapshot::from_tool(Cow::Owned(tool));
    assert!(matches!(&retained.steps[0].text,
        Cow::Owned(text) if text == "новый шаг" && text.as_ptr() == source_ptr));

    let encoded = json!({"args":{"plan":[{"step":"previous","status":"pending"}]},
                         "effective_args":r#"{"plan":[{"step":"строка","status":"completed"}]}"#});
    let decoded = Snapshot::from_tool(Cow::Borrowed(&encoded));
    assert!(matches!(&decoded.steps[0].text, Cow::Owned(text) if text == "строка"));
    assert_eq!(decoded.done, 1);
    let retained = Snapshot::from_tool(Cow::Owned(encoded.clone()));
    assert_eq!(retained, decoded);
}

#[test]
fn unsuccessful_updates_cannot_replace_or_clear_the_last_accepted_plan() {
    let accepted = plan("accepted", "pending");
    for rejected in ["failed", "denied", "interrupted", "unknown", ""] {
        for mut next in [plan("rejected", "pending"), call(json!({"plan":[]}))] {
            next["tool"]["status"] = json!(rejected);
            let entries = [accepted.clone(), next];
            assert_eq!(current(&entries, false).unwrap().steps[0].text, "accepted");
        }
    }
}

#[test]
fn live_update_can_preview_a_draft_but_interruption_restores_the_accepted_step() {
    let confirmed = plan("confirmed", "pending");
    let mut draft = plan("draft", "in_progress");
    draft["tool"]["status"] = json!("running");
    let mut entries = [confirmed, draft];
    assert_eq!(current(&entries, true).unwrap().steps[0].text, "draft");
    entries[1]["tool"]["status"] = json!("interrupted");
    assert_eq!(current(&entries, false).unwrap().steps[0].text, "confirmed");

    // A successful empty update, unlike an interrupted draft, still clears.
    entries[1] = call(json!({"plan":[]}));
    assert!(current(&entries, false).is_none());
}

#[test]
fn live_updates_and_native_status_fallback_remain_visible() {
    let mut live = plan("live", "unfamiliar");
    live["tool"]["status"] = json!("running");
    live["tool"]["effective_args"] = Value::Null;
    let unrelated = json!({"role":"assistant", "tool":{
        "name":"shell", "status":"completed", "args":{"plan":[]}
    }});
    let entries = [live, unrelated];
    let snapshot = current(&entries, true).unwrap();
    assert_eq!(snapshot.steps[0].text, "live");
    let root = presentation::details(&snapshot.steps);
    let widgets = root["children"][0].list("children");
    assert_eq!(widgets[0].str("name"), "triangle-alert");
    assert_eq!(widgets[2].str("text"), "Статус неизвестен");
    assert_eq!(snapshot.summary(), "План 0/1");
    assert_eq!(snapshot.steps[0].status, Status::Unknown);
}

#[test]
fn current_turn_stops_at_the_latest_user_message() {
    let mut entries = vec![user(), plan("earlier turn", "pending"), user()];
    assert!(current(&entries, true).is_none());
    entries.push(plan("current turn", "in_progress"));
    assert_eq!(
        current(&entries, true).unwrap().steps[0].text,
        "current turn"
    );
}

#[test]
fn completed_current_plan_hides_when_idle() {
    let entries = [user(), plan("finished", "completed")];
    assert!(current(&entries, false).is_none());
    assert_eq!(current(&entries, true).unwrap().done, 1);
}

#[test]
fn empty_or_malformed_accepted_update_clears_the_current_plan() {
    for args in [
        json!({"plan":[]}),
        json!({"plan":[{"step":4,"status":"pending"}]}),
        json!({"plan":[{"step":"missing status"}]}),
        json!("{broken"),
        json!({}),
        Value::Null,
    ] {
        let entries = [plan("old", "pending"), call(args)];
        assert!(current(&entries, true).is_none());
    }
    for effective in [json!({}), json!([]), json!(false), json!("{broken")] {
        let mut edited = plan("must not revive args", "pending");
        edited["tool"]["effective_args"] = effective;
        assert!(current(&[edited], true).is_none());
    }
}

#[test]
fn no_plan_or_cleared_and_replaced_session_never_fabricates_or_retains_steps() {
    let mut host = Host::default();
    host.entries.push(plan("old session", "pending"));
    assert!(current(&host.entries, false).is_some());
    host.entries.clear();
    assert!(current(&host.entries, false).is_none());
    host.entries.push(user());
    assert!(current(&host.entries, false).is_none());
    host.entries.push(plan("new session", "pending"));
    assert_eq!(
        current(&host.entries, false).unwrap().steps[0].text,
        "new session"
    );
}

#[test]
fn compact_projection_keeps_immediate_updates_and_the_user_boundary() {
    let mut entries = vec![user(), plan("earlier turn", "pending"), user(), Value::Null];
    assert!(current(&entries, true).is_none());
    entries.push(plan("current turn", "in_progress"));
    entries.push(Value::Null);
    assert_eq!(
        current(&entries, true).unwrap().steps[0].text,
        "current turn"
    );
    entries[4]["tool"]["effective_args"] = json!({"plan":[]});
    assert!(current(&entries, true).is_none());
}

#[test]
fn options_and_individual_reset_follow_the_effective_mode() {
    assert_eq!(
        settings::visibility(&proteus_extension::Preferences::default()),
        Visibility::Current
    );
    let default = settings::page(Visibility::Current);
    let row = &default["children"][0];
    assert_eq!(
        row["control"],
        json!({
            "type": "select",
            "id": "visibility",
            "label": "По наличию",
            "action": "visibility",
            "options": [
                {"label": "По наличию", "value": "current", "selected": true},
                {"label": "Всегда", "value": "always", "selected": false}
            ]
        })
    );
    assert!(row.get("reset").is_none());
    let always = settings::page(Visibility::Always);
    assert_eq!(always["children"][0]["control"]["label"], "Всегда");
    assert_eq!(always["children"][0]["reset"]["action"], "reset_visibility");
    assert_eq!(
        always["children"][0]["control"]["options"][1]["selected"],
        true
    );
    assert_eq!(Visibility::parse("invalid"), None);
}

#[test]
fn example_has_no_session_or_retained_state_and_uses_real_details() {
    let settings = settings::page(Visibility::Current);
    assert_eq!(settings["children"].as_array().unwrap().len(), 1);
    let details = presentation::details(presentation::DEMO);
    assert_eq!(
        details["children"][0]["children"][0]["name"],
        "circle-check"
    );
    assert_eq!(details["children"][1]["children"][0]["name"], "circle-dot");
    assert_eq!(details["children"][2]["children"][0]["name"], "minus");
    let mut extension = Plan::default();
    assert!(extension.poll().is_none());
    let mut host = Host::default();
    host.entries.push(plan("private chat data", "pending"));
    extension.closed(&mut host, "preview");
    assert_eq!(presentation::DEMO[0].text, "Изучить задачу");
}

#[test]
fn manifest_uses_a_hidden_until_ready_composer_widget_and_embedded_settings() {
    let manifest: Value = serde_json::from_str(include_str!("../extension.json")).unwrap();
    assert!(manifest["surfaces"].get("activity").is_none());
    assert_eq!(
        manifest["surfaces"]["badge"],
        json!({"place": "composer_controls_start", "initially_hidden": true})
    );
    assert_eq!(manifest["surfaces"]["popup"], json!({}));
    assert_eq!(manifest["surfaces"]["page"]["embedded"], true);
    assert!(manifest["surfaces"]["preview"].is_object());
    assert_eq!(manifest["dependencies"]["tools"], json!(["update_plan"]));
    assert_eq!(manifest["session_entry_tools"], json!(["update_plan"]));
}

#[test]
fn not_ready_has_visible_recovery_without_a_fabricated_empty_plan() {
    let root = unavailable_details(cache::NOT_READY);
    assert_eq!(root["children"][0]["text"], cache::NOT_READY);
    assert_eq!(root["children"][1]["action"], "retry_plan");
    assert_eq!(root["children"][1]["label"], "Повторить");
    assert!(!root.to_string().contains("0/0"));
    assert_eq!(UNAVAILABLE, "План недоступен");
}

#[test]
fn blank_step_text_keeps_a_labeled_row_without_changing_progress() {
    let entries = [call(json!({"plan":[
        {"step":"","status":"completed"},
        {"step":"\t\u{2003}","status":"in_progress"},
        {"step":"  named step  ","status":"pending"}
    ]}))];
    let turn = current(&entries, true).unwrap();
    let latest = Snapshot::from_tool(Cow::Owned(entries[0]["tool"].clone()));
    assert_eq!(turn.summary(), "План 1/3");
    assert_eq!(turn, latest);
    assert_eq!(latest.steps[0].text, "");
    assert_eq!(latest.steps[1].text, "\t\u{2003}");

    let rendered = presentation::details(turn.steps);
    assert_eq!(rendered, presentation::details(&latest.steps));
    let rows = rendered.list("children");
    for (index, (text, icon)) in [
        ("Шаг без описания", "circle-check"),
        ("Шаг без описания", "circle-dot"),
        ("  named step  ", "minus"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(rows[index]["children"][0]["name"], icon);
        assert_eq!(rows[index]["children"][1]["text"], text);
    }
}

#[test]
fn projected_completed_rows_keep_typed_status_and_duplicates_in_order() {
    let args = json!({"plan":[
        {"step":"repeat","status":"completed"},
        {"status":"completed"},
        {"step":42,"status":"completed"},
        {"step":"repeat","status":"in_progress"},
        {"step":"","status":"completed"},
        {"step":"repeat","status":"completed"},
        {"step":"later","status":"in_progress"},
        {"step":"case","status":"Completed"},
        {"step":"blank status","status":""},
        {"step":"wrong status","status":42},
        {"step":"missing status"},
        null
    ]});
    let mut tool = json!({"name":"update_plan","status":"done","args":args,"effective_args":null});
    let original = Snapshot::from_tool(Cow::Borrowed(&tool));
    assert_eq!(original.done, 3);
    assert_eq!(original.summary(), "План 3/7");
    let rows: Vec<_> = original
        .steps
        .iter()
        .map(|step| (step.text.to_string(), step.status))
        .collect();
    assert_eq!(
        rows,
        [
            ("repeat".to_owned(), Status::Completed),
            ("repeat".to_owned(), Status::InProgress),
            ("".to_owned(), Status::Completed),
            ("repeat".to_owned(), Status::Completed),
            ("later".to_owned(), Status::InProgress),
            ("case".to_owned(), Status::Unknown),
            ("blank status".to_owned(), Status::Unknown),
        ]
    );

    let mut edited = tool.clone();
    edited["effective_args"] = json!(tool["args"].to_string());
    assert_eq!(Snapshot::from_tool(Cow::Borrowed(&edited)), original);

    tool["effective_args"] = json!({"plan":[
        {"step":"","status":"completed"},
        {"step":false,"status":"completed"},
        {"step":"missing status"}
    ]});
    let entry = json!({"role":"assistant","tool":tool});
    let entries = [entry];
    assert!(current(&entries, false).is_none());
    assert_eq!(current(&entries, true).unwrap().summary(), "План 1/1");
}

#[test]
fn idle_execution_does_not_keep_an_unchanged_running_plan_row() {
    let confirmed = plan("accepted", "pending");
    let mut draft = call(json!({"plan":[
        {"step":"draft first","status":"completed"},
        {"step":"draft second","status":"in_progress"}
    ]}));
    draft["tool"]["status"] = json!("running");
    let entries = [user(), confirmed, draft];
    assert_eq!(current(&entries, true).unwrap().summary(), "План 1/2");
    let restored = current(&entries, false).unwrap();
    assert_eq!(restored.summary(), "План 0/1");
    assert_eq!(restored.steps[0].text, "accepted");

    assert!(current(&entries[2..], false).is_none());
    let mut cleared = entries;
    cleared[1]["tool"]["effective_args"] = json!({"plan":[]});
    assert!(current(&cleared, false).is_none());
}

#[test]
fn live_plan_replacements_release_shadowed_inputs_without_losing_previous_turns() {
    let mut mounted = MountedEntries::default();
    let project = Plan::project_session_entries().unwrap();
    let mut rows = vec![user(), plan("previous", "pending"), user()];
    mounted.prepare(1, 1);
    let mut live = plan("draft", "pending");
    live["tool"]["status"] = json!("running");
    rows.push(live.clone());
    project(&mut rows[3..]);
    mounted.prepare(1, 2);
    assert_eq!(rows[3], live);
    live["tool"]["effective_args"] = json!({"plan":[{"step":"resolved","status":"pending"}]});
    for (epoch, status) in [(3, "running"), (4, "done")] {
        live["tool"]["status"] = json!(status);
        rows[3] = live.clone();
        project(&mut rows[3..]);
        mounted.prepare(1, epoch);
        assert_eq!(rows[3]["tool"]["args"], Value::Null);
        assert_eq!(current(&rows, true).unwrap().steps[0].text, "resolved");
    }
    rows.truncate(2);
    mounted.prepare(1, 5);
    assert_eq!(current(&rows, false).unwrap().steps[0].text, "previous");
    rows.clear();
    mounted.prepare(1, 6);
    assert!(current(&rows, true).is_none());
}

#[test]
fn private_plan_projection_releases_non_plan_transcript_payloads() {
    let payload = "x".repeat(256 * 1024);
    let mut rows = vec![
        json!({"role":"user","text":payload}),
        plan("earlier", "pending"),
        json!({"role":"assistant","text":payload}),
        json!({"role":"user","text":payload,"attachments":[{"data":payload}]}),
        json!({"role":"assistant","tool":{"name":"read_file","status":"done","result":payload}}),
        plan("current", "in_progress"),
        json!({"role":"assistant","text":payload}),
    ];
    let visible = |entries: &[Value]| {
        (1..=entries.len())
            .map(|end| current(&entries[..end], true).map(|s| presentation::details(s.steps)))
            .collect::<Vec<_>>()
    };
    let expected = visible(&rows);
    let count = rows.len();
    let backing = rows.as_ptr();
    let before_bytes = rows.iter().map(|row| row.to_string().len()).sum::<usize>();
    assert!(before_bytes >= 1536 * 1024);
    model::compact_plan_inputs(&mut rows);
    assert_eq!(rows.len(), count);
    assert_eq!(rows.as_ptr(), backing);
    assert_eq!(visible(&rows), expected);
    for index in [0, 3] {
        assert!(
            rows[index] == json!({"role":"user"}),
            "user row {index} was not reduced to its turn boundary"
        );
    }
    for index in [2, 4, 6] {
        assert!(
            rows[index].is_null(),
            "non-plan row {index} retained its payload"
        );
    }
    let after_bytes = rows.iter().map(|row| row.to_string().len()).sum::<usize>();
    assert!(
        after_bytes < 1024,
        "projection retained {after_bytes} bytes"
    );
    eprintln!("logical projected row bytes: {before_bytes} -> {after_bytes}");
    let projected = rows.clone();
    model::compact_plan_inputs(&mut rows);
    assert_eq!(rows, projected);
}

#[test]
fn discarding_shadowed_arguments_preserves_positions_user_boundaries_and_fallbacks() {
    let mut fallback = plan("authored", "pending");
    fallback["tool"]["effective_args"] = Value::Null;
    let mut replaced = plan("authored before editing", "pending");
    replaced["tool"]["effective_args"] = json!({"plan":[{"step":"effective","status":"pending"}]});
    let mut malformed = replaced.clone();
    malformed["tool"]["effective_args"] = json!("not JSON");
    let mut unrelated = replaced.clone();
    unrelated["tool"]["name"] = json!("other");
    let mut rows = vec![
        user(),
        fallback.clone(),
        Value::Null,
        replaced,
        malformed,
        unrelated,
    ];
    let expected: Vec<_> = (1..=rows.len())
        .map(|end| current(&rows[..end], true).map(|s| presentation::details(s.steps)))
        .collect();
    model::compact_plan_inputs(&mut rows);
    assert_eq!(rows[1], fallback);
    assert_eq!(rows[3]["tool"]["args"], Value::Null);
    assert_eq!(rows[4]["tool"]["args"], Value::Null);
    assert_eq!(rows[5], Value::Null);
    assert_eq!(
        expected,
        (1..=rows.len())
            .map(|end| current(&rows[..end], true).map(|s| presentation::details(s.steps)))
            .collect::<Vec<_>>()
    );
}

#[test]
fn current_popup_matches_snapshot_for_each_short_plan_and_surface_order() {
    let variants = [
        json!({"step": "готово", "status": "completed"}),
        json!({"step": "", "status": "pending"}),
        json!({"step": "💡", "status": "future"}),
        json!({"status": "in_progress"}),
        json!({"step": "missing status"}),
        Value::Null,
    ];
    for code in 0..216 {
        let rows = (0..3)
            .map(|shift| variants[code / 6_usize.pow(shift) % 6].clone())
            .collect::<Vec<_>>();
        let typed = json!({"plan": rows});
        for args in [json!(typed.to_string()), typed] {
            let entries = [user(), call(args)];
            let snapshot = Snapshot::from_tool(Cow::Borrowed(entries[1].at("tool")));
            // Reuse the same cache while a live run settles and starts again.
            for first_running in [false, true] {
                for badge_first in [false, true] {
                    let selected = model::CurrentTool::default();
                    for running in [first_running, !first_running, first_running] {
                        let turn = selected.find(&entries, running);
                        let expected = !snapshot.steps.is_empty()
                            && (running || snapshot.done != snapshot.steps.len());
                        let summary = expected.then(|| snapshot.summary());
                        if badge_first {
                            assert_eq!(turn.summary(), summary);
                        }
                        let actual = turn.with_visible_rows(|rows| {
                            presentation::details(model::borrowed_steps(rows)).to_string()
                        });
                        assert_eq!(
                            actual,
                            expected.then(|| presentation::details(&snapshot.steps).to_string()),
                        );
                        assert_eq!(turn.summary(), summary);
                    }
                }
            }
        }
    }
}
