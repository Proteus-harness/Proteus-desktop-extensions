use super::*;
use proteus_extension::json;
use std::cell::Cell;

fn key(host: &Host) -> (Key, u64) {
    input_key(host, None)
}

fn host() -> Host {
    let mut host = Host::default();
    host.session = Some("/synthetic/chat".into());
    host
}

fn tool(label: &str) -> Value {
    json!({"call_id":"accepted", "name":"update_plan", "status":"done",
        "args":{"plan":[{"step":label,"status":"completed"}]}, "effective_args":null})
}

#[test]
fn one_compact_read_survives_duplicate_surfaces_and_unrelated_metadata() {
    let mut host = host();
    let mut cache = Cache::default();
    let calls = Cell::new(0);
    let load = || {
        calls.set(calls.get() + 1);
        Ok(Some(tool("outside the resident window")))
    };
    assert_eq!(
        cache
            .lookup(key(&host), 1, load)
            .unwrap()
            .unwrap()
            .snapshot
            .steps[0]
            .text,
        "outside the resident window"
    );
    // Both summary and details, a theme redraw, then unrelated tool metadata.
    cache.lookup(key(&host), 1, load).unwrap();
    host.entries = (0..50)
        .map(|_| json!({"role":"assistant", "tool":null}))
        .collect();
    host.entries.push(json!({"role":"assistant", "tool":{
        "name":"shell", "status":"running", "result":"irrelevant"
    }}));
    host.state = Some(json!({"connected":true, "config":{"theme":"changed"}}));
    cache.lookup(key(&host), 2, load).unwrap();
    assert_eq!(calls.get(), 1);
}

#[test]
fn relevant_plan_update_snapshot_and_execution_invalidate_once() {
    let mut host = host();
    let mut cache = Cache::default();
    let calls = Cell::new(0);
    let load = || {
        calls.set(calls.get() + 1);
        Ok(Some(tool("authoritative latest")))
    };
    cache.lookup(key(&host), 1, load).unwrap();
    host.entries
        .push(json!({"role":"assistant", "tool":tool("resident") }));
    cache.lookup(key(&host), 2, load).unwrap();
    host.entries[0]["tool"]["effective_args"] = json!({"plan":[]});
    cache.lookup(key(&host), 3, load).unwrap();
    host.entries.push(json!({"role":"user"}));
    cache.lookup(key(&host), 4, load).unwrap();
    host.state = Some(json!({"execution":{"active":{"run_id":"new","status":"running"}}}));
    cache.lookup(key(&host), 5, load).unwrap();
    let mut snapshot = key(&host);
    snapshot.0.snapshot_epoch += 1;
    cache.lookup(snapshot, 6, load).unwrap();
    cache.clear();
    assert!(cache.attempt.is_none());
    cache.lookup(key(&host), 7, load).unwrap();
    assert_eq!(calls.get(), 7);
}

#[test]
fn only_the_selected_argument_invalidates_the_accepted_plan() {
    let mut host = host();
    let mut item = tool("original");
    item["effective_args"] = tool("accepted")["args"].take();
    host.entries = vec![json!({"role":"assistant","tool":item})];
    let mut cache = Cache::default();
    let calls = Cell::new(0);
    let mut read = |host: &Host, epoch| {
        let current = &host.entries[0]["tool"];
        cache
            .lookup(key(host), epoch, || {
                calls.set(calls.get() + 1);
                Ok(Some(current.clone()))
            })
            .unwrap()
            .map(|plan| plan.snapshot.steps[0].text.to_string())
    };
    assert_eq!(read(&host, 1).as_deref(), Some("accepted"));
    host.entries[0]["tool"]["args"] = tool("edited original")["args"].take();
    assert_eq!(read(&host, 2).as_deref(), Some("accepted"));
    assert_eq!(calls.get(), 1);
    // An explicit empty update still clears the plan; null restores the fallback.
    host.entries[0]["tool"]["effective_args"] = json!({"plan":[]});
    assert_eq!(read(&host, 3), None);
    host.entries[0]["tool"]["effective_args"] = Value::Null;
    assert_eq!(read(&host, 4).as_deref(), Some("edited original"));
    host.entries[0]["tool"]["args"] = tool("next")["args"].take();
    assert_eq!(read(&host, 5).as_deref(), Some("next"));
    assert_eq!(calls.get(), 4);
}

#[test]
fn only_the_newest_plan_but_all_user_boundaries_affect_the_key() {
    let mut host = host();
    host.entries = vec![
        json!({"role":"user"}),
        json!({"role":"assistant", "tool":tool("older")}),
        json!({"role":"user"}),
        json!({"role":"assistant", "tool":tool("newest")}),
        json!({"role":"assistant"}),
        json!({"role":"user"}),
    ];
    let expected = key(&host);
    host.entries[1]["tool"] = tool("edited older");
    assert_eq!(key(&host), expected);

    host.entries.swap(0, 1);
    assert_ne!(key(&host), expected);
    host.entries.swap(0, 1);
    host.entries.swap(4, 5);
    assert_ne!(key(&host), expected);
    host.entries.swap(4, 5);
    host.entries[3]["tool"] = tool("edited newest");
    assert_ne!(key(&host), expected);
}

#[test]
fn rejected_newer_update_does_not_mask_changes_to_the_accepted_plan() {
    for status in ["failed", "denied", "interrupted", "running", "unknown", ""] {
        let mut host = host();
        let mut rejected = tool("rejected draft");
        rejected["status"] = json!(status);
        rejected["call_id"] = json!("rejected");
        host.entries = vec![
            json!({"role":"assistant", "tool":tool("before")}),
            json!({"role":"assistant", "tool":rejected}),
        ];
        let mut cache = Cache::default();
        let plan = cache
            .lookup(key(&host), 1, || Ok(Some(tool("before"))))
            .unwrap()
            .unwrap();
        assert_eq!(plan.snapshot.steps[0].text, "before");

        // The saved projection ignores the rejected row. Updating the
        // earlier accepted row must invalidate both badge and popup.
        let accepted = &mut host.entries[0]["tool"];
        accepted["effective_args"] = json!({"plan":[{"step":"after","status":"completed"}]});
        let updated = accepted.clone();
        let plan = cache
            .lookup(key(&host), 2, || Ok(Some(updated)))
            .unwrap()
            .unwrap();
        assert_eq!(plan.snapshot.steps[0].text, "after");

        host.entries[1]["tool"]["args"] = json!({"plan":[]});
        let plan = cache
            .lookup(key(&host), 3, || panic!("rejected input changed the key"))
            .unwrap()
            .unwrap();
        assert_eq!(plan.snapshot.steps[0].text, "after");
    }
}

#[test]
fn compact_reply_must_confirm_success_but_successful_empty_is_known_absence() {
    let host = host();
    for status in ["failed", "denied", "interrupted", "running", "unknown", ""] {
        let mut cache = Cache::default();
        let mut unconfirmed = tool("old server draft");
        unconfirmed["status"] = json!(status);
        assert_eq!(
            cache
                .lookup(key(&host), 1, || Ok(Some(unconfirmed)))
                .unwrap_err(),
            "Сохранённое обновление плана не подтверждено."
        );
        cache.retry();
        let mut clear = tool("ignored");
        clear["args"] = json!({"plan":[]});
        assert!(
            cache
                .lookup(key(&host), 2, || Ok(Some(clear)))
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn stale_viewport_plan_cannot_replace_authoritative_newest_plan() {
    let mut host = host();
    let mut cache = Cache::default();
    cache
        .lookup(key(&host), 1, || Ok(Some(tool("latest of whole chat"))))
        .unwrap();
    host.entries
        .push(json!({"role":"assistant", "tool":tool("older viewport") }));
    let plan = cache
        .lookup(key(&host), 2, || Ok(Some(tool("latest of whole chat"))))
        .unwrap()
        .unwrap();
    assert_eq!(plan.snapshot.steps[0].text, "latest of whole chat");
}

#[test]
fn authoritative_absence_is_cached_but_not_ready_retries_only_on_an_input_event() {
    let host = host();
    let mut cache = Cache::default();
    let calls = Cell::new(0);
    let pending = || {
        calls.set(calls.get() + 1);
        Err(ApiError {
            status: 409,
            message: "cache not ready".into(),
        }
        .into())
    };
    let error = cache.lookup(key(&host), 1, pending).unwrap_err();
    assert_eq!(error, NOT_READY);
    assert!(matches!(
        cache.attempt.as_ref().unwrap().outcome.as_ref().unwrap(),
        Err(Cow::Borrowed(NOT_READY))
    ));
    assert!(cache.lookup(key(&host), 1, pending).is_err());
    assert_eq!(calls.get(), 1);
    assert!(cache.lookup(key(&host), 2, pending).is_err());
    assert_eq!(calls.get(), 2);
    assert!(cache.lookup(key(&host), 3, || Ok(None)).unwrap().is_none());
    // A 200/null is a successful result; unrelated metadata does not retry it.
    cache.retry();
    cache
        .lookup(key(&host), 4, || panic!("authoritative absence was lost"))
        .unwrap();
}

#[test]
fn idle_chat_manual_retry_reads_once_then_reuses_success_without_an_input_event() {
    let host = host();
    let mut cache = Cache::default();
    let calls = Cell::new(0);
    assert!(
        cache
            .lookup(key(&host), 1, || {
                calls.set(calls.get() + 1);
                Err(ApiError {
                    status: 409,
                    message: "not ready".into(),
                }
                .into())
            })
            .is_err()
    );
    assert!(
        cache
            .lookup(key(&host), 1, || panic!("redraw retried an error"))
            .is_err()
    );
    cache.retry();
    let recovered = cache
        .lookup(key(&host), 1, || {
            calls.set(calls.get() + 1);
            Ok(Some(tool("Recovered on idle chat")))
        })
        .unwrap()
        .unwrap();
    assert_eq!(recovered.snapshot.steps[0].text, "Recovered on idle chat");
    cache
        .lookup(key(&host), 1, || panic!("second surface repeated retry"))
        .unwrap();
    assert_eq!(calls.get(), 2);
}

#[test]
fn malformed_latest_clears_and_unsupported_endpoint_is_useful_without_a_retry_loop() {
    let host = host();
    let mut cache = Cache::default();
    let mut malformed = tool("old");
    malformed["args"] = json!({"plan":[]});
    assert!(
        cache
            .lookup(key(&host), 1, || Ok(Some(malformed)))
            .unwrap()
            .is_none()
    );
    cache.clear();
    let first = cache
        .lookup(key(&host), 2, || {
            Err(ApiError {
                status: 404,
                message: "unknown history endpoint".into(),
            }
            .into())
        })
        .unwrap_err();
    assert!(first.contains("unknown history endpoint"));
    let pointer = first.as_ptr();
    let again = cache
        .lookup(key(&host), 2, || panic!("repeated render queried again"))
        .unwrap_err();
    assert_eq!(again.as_ptr(), pointer);
}

#[test]
fn mounted_popups_share_one_root_and_only_the_current_attempt() {
    let mut host = host();
    let mut cache = Cache::default();
    fn assert_step(root: &Value, expected: &str) {
        assert_eq!(root["children"][0]["children"][1]["text"], expected);
    }
    let load = |label| move || Ok(Some(tool(label)));
    let plan = cache.lookup(key(&host), 1, load("first")).unwrap().unwrap();
    let older_view = plan.popup_root();
    let newer_view = plan.popup_root();
    assert!(Arc::ptr_eq(&older_view, &newer_view));
    drop(newer_view);
    let reopened = plan.popup_root();
    assert!(Arc::ptr_eq(&older_view, &reopened));

    let weak_root = Arc::downgrade(&older_view);
    drop((older_view, reopened));
    assert!(weak_root.upgrade().is_none());
    let old_attempt = plan.popup_root();
    assert!(!Weak::ptr_eq(&weak_root, &Arc::downgrade(&old_attempt)));
    assert_step(&old_attempt, "first");

    host.entries.push(json!({"tool":tool("different")}));
    let plan = cache
        .lookup(key(&host), 2, load("second"))
        .unwrap()
        .unwrap();
    let new_attempt = plan.popup_root();
    assert!(!Arc::ptr_eq(&old_attempt, &new_attempt));
    assert_step(&old_attempt, "first");
    assert_step(&new_attempt, "second");

    cache.clear();
    assert!(cache.attempt.is_none());
    assert!(cache.lookup(key(&host), 3, || Ok(None)).unwrap().is_none());
    // A second session is dispatched to a separate Plan instance by the SDK.
    let mut cache = Cache::default();
    let plan = cache.lookup(key(&host), 4, load("other")).unwrap().unwrap();
    assert_step(&plan.popup_root(), "other");
}

#[test]
fn rejected_updates_release_only_the_tool_and_keep_previous_plans_and_boundaries() {
    let mut host = host();
    let accepted = tool("saved");
    let mut draft = tool("new");
    draft["status"] = json!("running");
    for status in ["denied", "failed", "interrupted"] {
        let mut rejected = tool("ignored");
        rejected["effective_args"] = json!(r#"{"plan":[]}"#);
        rejected["status"] = json!(status);
        host.entries = vec![
            json!({"role":"assistant","tool":accepted}),
            json!({"role":"user","tool":rejected}),
            json!({"role":"assistant","tool":draft}),
            json!({"role":"assistant","tool":rejected}),
        ];
        let before = key(&host);
        crate::model::compact_plan_inputs(&mut host.entries);
        assert_eq!(key(&host), before);
        assert_eq!(host.entries.len(), 4);
        assert_eq!(host.entries[0]["tool"], accepted);
        assert_eq!(host.entries[1], json!({"role":"user","tool":null}));
        assert_eq!(host.entries[2]["tool"], draft);
        assert_eq!(host.entries[3]["tool"], Value::Null);
    }
}

#[test]
fn current_popups_share_only_mounted_roots_for_the_same_projection() {
    use proteus_extension::ui;

    let mut mounted = crate::MountedEntries::default();
    mounted.prepare(1, 1);
    let first = mounted.popup.root(true, || ui::text("running"));
    mounted.prepare(1, 1);
    let sibling = mounted.popup.root(true, || unreachable!());
    assert!(Arc::ptr_eq(&first, &sibling));
    let later = mounted.popup.root(false, || ui::text("settled"));
    assert!(!Arc::ptr_eq(&first, &later));
    mounted.prepare(1, 2);
    let fresh = mounted.popup.root(false, || ui::text("next entry"));
    assert_ne!(later, fresh);
    let last = Arc::downgrade(&fresh);
    drop(fresh);
    assert!(last.upgrade().is_none());
    assert_eq!(
        mounted.popup.root(false, || ui::text("rebuilt")).as_ref(),
        &ui::text("rebuilt")
    );
}

#[test]
fn saved_plan_refreshes_when_projected_execution_appears_and_settles() {
    let mut host = host();
    let mut cache = Cache::default();
    let mut reads = 0;
    for (epoch, active, expected_calls, label) in [
        (1, Value::Null, 1, "previous plan"),
        (2, json!({"unneeded": true}), 2, "active plan"),
        (3, json!({"unneeded": false}), 2, "active plan"),
        (4, Value::Null, 3, "settled plan"),
    ] {
        let mut state = json!({"execution":{"active":active}});
        project_session_state(&mut state);
        host.state = Some(state);
        let result = cache
            .lookup(key(&host), epoch, || {
                reads += 1;
                Ok(Some(tool(label)))
            })
            .unwrap()
            .unwrap();
        assert_eq!(result.snapshot.steps[0].text, label);
        assert_eq!(reads, expected_calls);
    }
}
