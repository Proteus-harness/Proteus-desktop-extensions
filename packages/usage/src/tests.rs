use std::collections::HashSet;

use proteus_extension::{Host, Value, ValueExt, json};

use crate::report::{self, cost, money, price, summarize};
use crate::{Extension, Usage};

#[test]
fn preview_uses_compact_synthetic_usage_without_request_bodies() {
    let snapshot = crate::preview_snapshot();
    let rendered = crate::view::render(
        &mut Usage::default(),
        &snapshot,
        crate::session::details(&Value::Null),
    )
    .unwrap();
    assert_eq!(snapshot["requests"].as_array().unwrap().len(), 2);
    for request in snapshot["requests"].as_array().unwrap() {
        assert!(request.get("body").is_none());
        assert!(request.get("messages").is_none());
    }
    rendered.iter().for_each(check);
    let text = rendered.iter().map(Value::to_string).collect::<String>();
    assert!(text.contains("demo-request-1"));
    assert!(text.contains("demo-request-2"));
}

/// The closed widget schema of the client (tests/schema.py), only what this page uses.
fn check(node: &Value) {
    let allowed: &[&str] = match node.str("type") {
        "stack" => &["direction", "gap", "children"],
        "card" => &["title", "children"],
        "disclosure" => &["id", "label", "open", "children"],
        "text" => &["text", "tone", "size", "mono", "single_line"],
        "metric" => &["label", "value", "detail", "tone"],
        "table" => &["columns", "rows"],
        "button" => &[
            "label", "action", "value", "variant", "icon", "selected", "hint", "confirm",
        ],
        "badge" => &["label", "tone"],
        "input" => &["id", "value", "placeholder", "action", "lines", "submit"],
        "select" => &["id", "label", "options", "action"],
        other => panic!("unknown node {other}: {node}"),
    };
    for key in node
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| *key != "type")
    {
        assert!(allowed.contains(&key.as_str()), "{key} in {node}");
    }
    if node.str("type") == "table" {
        let columns = node.list("columns").len();
        assert!(
            node.list("rows")
                .iter()
                .all(|row| row.as_array().unwrap().len() == columns
                    && row.as_array().unwrap().iter().all(Value::is_string))
        );
    }
    node.list("children").iter().for_each(check);
}

fn request(number: i64) -> Value {
    json!({"exchange_id": format!("request-{number}"), "turn_id": format!("turn-{}", number % 2),
           "model": {"provider": "fixture", "model": "gpt-6-astra"}, "origin": "direct",
           "started_at_ms": number * 1000, "finished_at_ms": number * 1000 + 500, "status": "completed",
           "finish_reason": "Stop", "usage": {"input_tokens": 1000 * number, "output_tokens": 10, "cached_input_tokens": null,
                                              "cache_creation_input_tokens": null, "reasoning_output_tokens": null},
           "message_count": 2, "tool_count": 1, "reasoning_effort": null, "max_output_tokens": null})
}

fn with(mut request: Value, fields: Value) -> Value {
    for (key, value) in fields.as_object().unwrap() {
        request[key] = value.clone();
    }
    request
}

fn view(usage: &mut Usage, snapshot: &Value) -> String {
    let root = usage
        .page(
            json!({"type": "select", "id": "session", "label": "s", "options": [], "action": "session"}),
            snapshot,
            &Value::Null,
        )
        .unwrap();
    check(&root);
    serde_json::to_string(&root).unwrap()
}

fn filtered<'s, 'a>(
    requests: &'s [&'a Value],
    status: &str,
    query: &str,
    order: &str,
) -> proteus_extension::Result<std::borrow::Cow<'s, [&'a Value]>> {
    Ok(report::filtered_page(requests, status, query, order, &mut 0, usize::MAX)?.rows)
}

fn ids(rows: &[&Value]) -> Vec<String> {
    rows.iter()
        .map(|row| row.str("exchange_id").to_owned())
        .collect()
}

#[test]
fn search_keeps_blank_and_unicode_term_semantics() {
    let rows = [
        with(
            request(1),
            json!({
                "exchange_id":"ΟΣ", "turn_id":"ХОД",
                "model":{"provider":"OpenAI", "model":"İSTANBUL"}
            }),
        ),
        with(
            request(2),
            json!({"turn_id":null,"model":null,"usage":null,"status":"error"}),
        ),
    ];
    let refs: Vec<_> = rows.iter().collect();
    let select = |status, query| ids(&filtered(&refs, status, query, "oldest").unwrap());
    assert_eq!(select("all", ""), ["ΟΣ", "request-2"]);
    assert_eq!(select("all", "\u{2003}\t\n"), ["ΟΣ", "request-2"]);
    assert_eq!(select("problems", "\u{2003}"), ["request-2"]);
    assert_eq!(select("missing", " "), ["request-2"]);
    assert_eq!(select("all", "İstanbul\u{2003}ход OpenAI ΟΣ"), ["ΟΣ"]);
    assert!(select("all", "ΟΣ unknown").is_empty());
    // Lowercasing is Unicode-aware, not simple ASCII-only matching.
    assert!(select("all", "istanbul").is_empty());
    assert_eq!(select("all", "Ος"), ["ΟΣ"]);
    assert!(select("all", "Οσ").is_empty());
}

fn scoped_ids(scope: report::RequestScope<'_>) -> Vec<String> {
    match scope {
        report::RequestScope::All(rows) => rows
            .iter()
            .map(|row| row.str("exchange_id").to_owned())
            .collect(),
        report::RequestScope::Subset(rows) => ids(&rows),
    }
}

#[test]
fn latest_period_excludes_requests_outside_any_turn() {
    let mut snapshot = json!({"requests": [
        {"exchange_id": "outside", "turn_id": null},
        {"exchange_id": "inside", "turn_id": "turn-a"}
    ]});
    assert!(report::scoped(&snapshot, "latest", None).len() == 0);
    for id in [Value::Null, json!(""), json!(7)] {
        snapshot["latest_turn_id"] = id;
        assert!(report::scoped(&snapshot, "latest", None).len() == 0);
    }
    assert_eq!(
        scoped_ids(report::scoped(&snapshot, "all", None)),
        ["outside", "inside"]
    );
    snapshot["latest_turn_id"] = json!("turn-a");
    assert_eq!(
        scoped_ids(report::scoped(&snapshot, "latest", None)),
        ["inside"]
    );
}

#[test]
fn unpriced_requests_explain_why() {
    let base = request(1);
    assert_eq!(
        price(&with(base.clone(), json!({"usage": null}))).err(),
        Some("Нет данных о токенах")
    );
    assert_eq!(
        price(&with(
            base.clone(),
            json!({"model": {"provider": "x", "model": "local"}})
        ))
        .err(),
        Some("Тариф не задан")
    );
    let broken = json!({"input_tokens": 1000, "output_tokens": 10, "cached_input_tokens": 900, "cache_creation_input_tokens": 200});
    assert_eq!(
        price(&with(base.clone(), json!({"usage": broken}))).err(),
        Some("Некорректная разбивка токенов")
    );
    let long = with(
        base,
        json!({"model": {"provider": "x", "model": "gpt-5.6"},
                                 "usage": {"input_tokens": 1000000, "output_tokens": 1000, "cached_input_tokens": 500000}}),
    );
    let value = price(&long).unwrap();
    assert!(value.long);
    assert!((value.input - (500000. * 4. + 500000. * 0.4) * 2. / 1e6).abs() < 1e-9);
    assert!((value.output - 1000. * 20. * 1.5 / 1e6).abs() < 1e-9);
    assert!((cost(&long).unwrap() - value.input - value.output).abs() < 1e-9);
}

#[test]
fn money_keeps_two_to_six_decimals() {
    assert_eq!(money(0.5), "$0.50");
    assert_eq!(money(0.001234), "$0.001234");
    assert_eq!(money(12.), "$12.00");
    assert_eq!(money(0.1234567), "$0.123457");
}

#[test]
fn search_requires_every_word_and_unknowns_sort_last() {
    let rows = [
        request(1),
        with(
            request(2),
            json!({"model": {"provider": "fixture", "model": "local"}, "usage": null}),
        ),
        with(
            request(3),
            json!({"status": "unfinished", "finished_at_ms": null}),
        ),
    ];
    let rows: Vec<&Value> = rows.iter().collect();
    let order = |query: &str, order: &str| ids(&filtered(&rows, "all", query, order).unwrap());
    assert_eq!(order("FIXTURE local", "oldest"), ["request-2"]);
    assert!(order("fixture nothing", "oldest").is_empty());
    assert_eq!(order(" request-3  turn-1 ", "oldest"), ["request-3"]);
    assert_eq!(order("", "tokens"), ["request-3", "request-1", "request-2"]);
    assert_eq!(order("", "longest").last().unwrap(), "request-3");
    assert_eq!(order("", "cost").last().unwrap(), "request-2");
}

#[test]
fn ranked_requests_keep_input_order_for_ties_and_missing_metrics() {
    let rows = [
        json!({"exchange_id":"unpriced-1", "usage":null}),
        json!({"exchange_id":"priced-1", "model":{"model":"gpt-5.6"},
               "usage":{"input_tokens":10}, "started_at_ms":-0.0}),
        json!({"exchange_id":"unpriced-2", "model":{"model":"custom"},
               "usage":{"input_tokens":5}}),
        json!({"exchange_id":"priced-2", "model":{"model":"gpt-5.6"},
               "usage":{"input_tokens":10}, "started_at_ms":0.0}),
    ];
    let rows: Vec<_> = rows.iter().collect();
    let order = |order| ids(&filtered(&rows, "all", "", order).unwrap());
    assert_eq!(
        order("cost"),
        ["priced-1", "priced-2", "unpriced-1", "unpriced-2"]
    );
    assert_eq!(
        order("newest"),
        ["priced-2", "priced-1", "unpriced-1", "unpriced-2"]
    );
}

#[test]
fn request_numbers_use_the_last_raw_id_even_outside_the_filter() {
    let snapshot = json!({"requests": [
        {"exchange_id": "dup", "turn_id": "show"},
        {"exchange_id": null, "turn_id": "show"},
        {"exchange_id": 7, "turn_id": "show"},
        {"turn_id": "show"},
        {"exchange_id": "", "turn_id": "show"},
        {"exchange_id": "dup", "turn_id": "hide"},
        {"turn_id": "hide"}
    ]});
    let mut usage = Usage {
        period: "show".to_owned(),
        ..Usage::default()
    };
    let body = crate::view::render(&mut usage, &snapshot, Value::Null).unwrap();
    let buttons: Vec<_> = body
        .iter()
        .map(|node| &node["children"][0]["children"][0])
        .filter(|button| button.str("action") == "request")
        .map(|button| (button.str("label"), &button["value"]))
        .collect();
    assert_eq!(
        buttons,
        [
            ("▸ #6 · ", &json!("dup")),
            ("▸ #7 · ", &Value::Null),
            ("▸ #7 · ", &json!(7)),
            ("▸ #7 · ", &Value::Null),
            ("▸ #7 · ", &json!("")),
        ]
    );
}

#[test]
fn requests_tab_renders_cards_summary_and_pages() {
    let mut requests: Vec<Value> = (1..22).map(request).collect();
    let local = json!({"provider": "fixture", "model": "local"});
    requests.push(with(request(22), json!({"model": local})));
    requests.push(with(request(23), json!({"model": local, "usage": null, "origin": "auxiliary", "status": "error", "turn_id": null})));
    let snapshot =
        json!({"session_id": "s", "revision": 1, "latest_turn_id": "turn-1", "requests": requests});
    let mut usage = Usage {
        expanded: HashSet::from(["request-23".to_owned()]),
        order: "newest".to_owned(),
        ..Usage::default()
    };
    let text = view(&mut usage, &snapshot);
    for fragment in [
        "Итог выбранного периода",
        "Токены известны для 22 из 23",
        "Стоимость учтена для 21 из 23",
        "Вспомогательный",
        "Вне хода",
        "Ошибка",
        "Нет данных о токенах",
        "Запросы: 23 из 23",
        "Все модели",
        "Дальше",
        "входят в выход",
        "#23 · local",
    ] {
        assert!(text.contains(fragment), "{fragment}");
    }
    assert!(!text.contains("Назад"));
    let root: Value = serde_json::from_str(&text).unwrap();
    let controls = &root.list("children")[1];
    let periods: Vec<&str> = controls.list("children")[0]
        .list("options")
        .iter()
        .map(|option| option.str("label"))
        .collect();
    assert_eq!(periods[2..4], ["Ход 2", "Ход 1"]);
    usage
        .action(&mut Host::default(), "page", "page", &json!(1))
        .unwrap();
    let text = view(&mut usage, &snapshot);
    assert!(text.contains("Назад"));
    assert!(!text.contains("Дальше"));
}

#[test]
fn model_picker_and_scope_use_the_same_exact_keys_for_slashes_and_missing_fields() {
    let snapshot = json!({"requests":[
        {"exchange_id":"first","model":{"provider":"a/b","model":"名"}},
        {"exchange_id":"missing","model":null},
        {"exchange_id":"alias","model":{"provider":"a","model":"b/名"}},
        {"exchange_id":"suffix","model":{"provider":"a/b","model":"名/2"}},
        {"exchange_id":"invalid-fields","model":{"provider":3,"model":[]}},
        {"exchange_id":"empty-provider","model":{"provider":"","model":"名"}},
        {"exchange_id":"empty-name","model":{"provider":"a","model":""}}
    ]});
    assert_eq!(
        report::picker_options(snapshot.list("requests")).1,
        ["a/b/名", "/", "a/b/名/2", "/名", "a/"]
    );
    for (label, expected) in [
        ("a/b/名", &["first", "alias"][..]),
        ("/", &["missing", "invalid-fields"][..]),
        ("a/b/名/2", &["suffix"][..]),
        ("/名", &["empty-provider"][..]),
        ("a/", &["empty-name"][..]),
        ("a", &[][..]),
        ("a/b/名/", &[][..]),
    ] {
        assert_eq!(
            scoped_ids(report::scoped(&snapshot, "all", Some(label))),
            expected
        );
    }
}

#[test]
fn requests_tab_empty_states_and_single_model() {
    let empty = json!({"session_id": "s", "revision": 1, "latest_turn_id": null, "requests": []});
    assert!(
        view(&mut Usage::default(), &empty).contains("В этой сессии ещё нет записанных запросов.")
    );
    let single =
        json!({"session_id": "s", "revision": 1, "latest_turn_id": null, "requests": [request(1)]});
    let text = view(
        &mut Usage {
            query: "absent".to_owned(),
            ..Usage::default()
        },
        &single,
    );
    assert!(text.contains("По этим фильтрам запросов нет."));
    assert!(!text.contains("Все модели"));
    assert!(!text.contains("Дальше"));
    assert!(view(&mut Usage::default(), &Value::Null).contains("Журнал расхода недоступен"));
}

#[test]
fn optional_usage_and_cache_cost() {
    let mut request = json!({"model": {"provider": "fixture", "model": "gpt-6-astra"}, "origin": "direct", "status": "completed",
                             "usage": {"input_tokens": 10000, "output_tokens": 1000, "cached_input_tokens": 2000, "reasoning_output_tokens": 400}});
    assert!((cost(&request).unwrap() - 0.132).abs() < 1e-9);
    let (total, _) = summarize(&[&request], false);
    assert_eq!(total.reasoning, Some(400));
    assert_eq!(total.written, None);
    request["usage"]["cached_input_tokens"] = json!(10001);
    assert_eq!(cost(&request), None);
    request["usage"] = Value::Null;
    let (total, _) = summarize(&[&request], false);
    assert_eq!(
        (total.reported, total.priced, total.reasoning),
        (0, 0, None)
    );
}

#[test]
fn switching_sessions_drops_filters() {
    let mut usage = Usage {
        period: "turn-1".to_owned(),
        page: 2,
        ..Usage::default()
    };
    usage.session_changed(&mut Host::default());
    assert_eq!((usage.period.as_str(), usage.page), ("all", 0));
    assert_eq!(report::seconds(&request(1)), "0,5 с");
}

#[test]
fn model_totals_keep_first_seen_ties_and_duplicate_requests() {
    let request = |provider: &str, model: &str, input: i64| json!({"model": {"provider": provider, "model": model}, "usage": {"input_tokens": input}});
    let first = request("z", "first", 4);
    let other = request("a", "second", 8);
    let alias_a = request("split/one", "two", 5);
    let alias_b = request("split", "one/two", 6);
    let (total, groups) = report::summarize(&[&first, &other, &alias_a, &first, &alias_b], true);
    assert_eq!((total.requests, total.input), (5, 27));
    let rows: Vec<_> = groups
        .iter()
        .map(|(name, total)| (name.as_str(), total.requests, total.input))
        .collect();
    assert_eq!(
        rows,
        [
            ("split/one/two", 2, 11),
            ("z/first", 2, 8),
            ("a/second", 1, 8),
        ]
    );
}

#[test]
fn totals_distinguish_missing_optional_counts_from_present_zero() {
    let outside = json!({"usage":null, "status":"timeout", "origin":"auxiliary"});
    let empty = json!({"usage":{}, "status":"unfinished"});
    let present =
        json!({"usage": {"cached_input_tokens": "unknown", "reasoning_output_tokens": 0}});
    let (only_missing, groups) = report::summarize(&[&outside, &empty], false);
    assert!(groups.is_empty());
    assert_eq!((only_missing.reported, only_missing.cached), (1, None));
    let (total, groups) = report::summarize(&[&outside, &empty, &present, &present], true);
    assert_eq!(groups.len(), 1);
    for totals in [&total, &groups[0].1] {
        assert_eq!((totals.requests, totals.reported), (4, 3));
        assert_eq!(
            (totals.auxiliary, totals.unfinished, totals.errors),
            (1, 1, 1)
        );
        assert_eq!(
            (totals.cached, totals.written, totals.reasoning),
            (Some(0), None, Some(0))
        );
    }
}

#[test]
fn turn_ids_keep_first_seen_order_and_ignore_outside_turns() {
    let snapshot = json!({"requests": [
        {"turn_id":"β"}, {"turn_id":""}, {"turn_id":"α"}, {"turn_id":"β"},
        {"turn_id":null}, {}, {"turn_id":7}
    ]});
    let (turns, _) = report::picker_options(snapshot.list("requests"));
    assert_eq!(turns.iter().copied().collect::<Vec<_>>(), ["β", "α"]);
    assert_eq!(turns.get_index_of("β"), Some(0));
    assert_eq!(turns.get_index_of("α"), Some(1));
    assert_eq!(turns.get_index_of(""), None);
}

#[test]
fn oldest_filtered_pages_keep_order_and_clamp_to_the_last_match() {
    let entries: Vec<_> = (0..15)
        .map(|i| {
            json!({
                "exchange_id": format!("request-{i}"),
                "status": if i % 2 == 0 { "error" } else { "completed" },
            })
        })
        .collect();
    let requests: Vec<_> = entries.iter().collect();

    for (requested, clamped, expected) in [
        (-1, -1, &["request-0", "request-2", "request-4"][..]),
        (0, 0, &["request-0", "request-2", "request-4"][..]),
        (1, 1, &["request-6", "request-8", "request-10"][..]),
        (2, 2, &["request-12", "request-14"][..]),
        (5, 2, &["request-12", "request-14"][..]),
        (i64::MAX, 2, &["request-12", "request-14"][..]),
    ] {
        let mut page = requested;
        let result =
            report::filtered_page(&requests, "problems", "request", "oldest", &mut page, 3)
                .unwrap();
        assert_eq!((page, result.total, result.pages), (clamped, 8, 3));
        assert_eq!(ids(&result.rows), expected);
    }

    let mut page = i64::MAX;
    let result =
        report::filtered_page(&requests[3..], "problems", "", "oldest", &mut page, 3).unwrap();
    assert_eq!((page, result.total, result.pages), (1, 6, 2));
    assert_eq!(
        ids(&result.rows),
        ["request-10", "request-12", "request-14"]
    );

    let mut page = 2;
    let result =
        report::filtered_page(&requests, "problems", "absent", "oldest", &mut page, 3).unwrap();
    assert_eq!((page, result.total, result.pages), (0, 0, 1));
    assert!(result.rows.is_empty());
}

#[test]
fn ranked_pages_preserve_ties_and_clamp_before_selecting_the_window() {
    let data: Vec<_> = (0..125)
        .map(|i| json!({"exchange_id": i.to_string(), "started_at_ms": if i % 5 == 0 { None } else { Some(7) }}))
        .collect();
    let rows: Vec<_> = data.iter().collect();
    let mut page = 1;
    let middle = report::filtered_page(&rows, "all", "", "newest", &mut page, 20).unwrap();
    let expected: Vec<_> = (26..50)
        .filter(|i| i % 5 != 0)
        .map(|i| i.to_string())
        .collect();
    assert_eq!(ids(&middle.rows), expected);
    assert_eq!((middle.total, middle.pages, page), (125, 7, 1));
    let mut page = i64::MAX;
    let tail = report::filtered_page(&rows, "all", "", "newest", &mut page, 20).unwrap();
    assert_eq!(page, 6);
    assert_eq!(ids(&tail.rows), ["100", "105", "110", "115", "120"]);
}
#[test]
fn borrowed_whole_chat_matches_ranked_and_filtered_pointer_scopes() {
    let rows: Vec<_> = (1..87)
        .map(|n| {
            let mut row = request(n);
            if n % 3 == 0 {
                row["usage"] = Value::Null;
            }
            if n % 5 == 0 {
                row["status"] = json!("error");
            }
            if n % 7 == 0 {
                row["model"]["model"] = json!("gpt-5.6-luna");
            }
            row["started_at_ms"] = json!(n % 19 * 1000);
            row
        })
        .collect();
    for rows in [&rows[..0], &rows[..4], &rows] {
        let all_scope = report::RequestScope::All(rows);
        let subset_scope = report::RequestScope::Subset(rows.iter().collect());
        for order in ["oldest", "newest", "longest", "tokens", "cost"] {
            for (status, query) in [
                ("all", ""),
                ("problems", ""),
                ("missing", "request"),
                ("all", "no match"),
            ] {
                for index in [-1, 0, 2, 77] {
                    let mut a = index;
                    let mut b = index;
                    let (all, totals) = report::page_and_summary(
                        &all_scope, status, query, order, &mut a, 20, true,
                    )
                    .unwrap();
                    let (subset, expected) = report::page_and_summary(
                        &subset_scope,
                        status,
                        query,
                        order,
                        &mut b,
                        20,
                        true,
                    )
                    .unwrap();
                    assert_eq!((a, all.total, all.pages), (b, subset.total, subset.pages));
                    assert_eq!(all.rows.len(), subset.rows.len());
                    assert!(
                        all.rows
                            .iter()
                            .zip(subset.rows.iter())
                            .all(|(&a, &b)| std::ptr::eq(a, b))
                    );
                    assert_eq!(format!("{totals:?}"), format!("{expected:?}"));
                }
            }
        }
    }
}
