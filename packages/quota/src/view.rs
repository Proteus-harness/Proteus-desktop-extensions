//! Quota details reuse the standard extension cards and progress primitives.

use proteus_extension::ui::{Node, card, kv, note, progress, text};
use proteus_extension::{Value, ValueExt, local_time};

use crate::describe::{
    BucketStatus, bucket_name, credit_value, credits, decimal_comma, duration, include_window,
    overage, remaining, remaining_number, reset_label,
};

/// Detail nodes and the enforced remainder for a preview's badge.
pub fn render(
    snapshot: &Value,
    model: Option<&str>,
    now: f64,
    hide_zero_credits: bool,
) -> (Vec<Value>, Option<f64>) {
    let mut children = Vec::new();
    let mut limiting = None;
    for bucket in snapshot.list("buckets") {
        let name = bucket_name(bucket);
        let informational = bucket.bool("informational");
        let mut windows = Vec::new();
        if let Some((message, tone)) = BucketStatus::reported(bucket).notice() {
            windows.push(note(message).with("tone", tone));
        }
        for window in bucket.list("windows") {
            let Some(used) = window.f64("used_percent") else {
                windows.push(note("Провайдер не сообщил расход для этого окна"));
                continue;
            };
            let left = remaining(used);
            include_window(&mut limiting, left, informational);
            let label = duration(window.i64("duration_seconds"), window.str("id"));
            // A labeled Progress adds its own rounded integer; show the exact
            // remainder once, together with the window and reset time.
            windows.push(note(format!(
                "{label} · осталось {}%{} · {}",
                remaining_number(left),
                overage(used),
                reset_label(window.f64("resets_at"), now)
            )));
            windows.push(progress(left, 100.));
            if let Some(amount) = amount(window.at("amount")) {
                windows.push(kv(amount));
            }
        }
        if windows.is_empty() {
            windows.push(note("Провайдер не сообщил окна лимита"));
        }
        // Keep the scope on the existing title: one more widget per bucket
        // would shrink the set of snapshots that fit the client's node budget.
        let scoped =
            informational.then(|| format!("{name} · {}", crate::describe::INFORMATIONAL_SCOPE));
        children.push(card(Some(scoped.as_deref().unwrap_or(name)), windows));
    }
    for notice in snapshot.list("notices").iter().filter_map(Value::as_str) {
        children.push(note(notice).with("tone", "warning"));
    }
    if let Some(credits) =
        credits(snapshot, hide_zero_credits).filter(|credits| credits.is_object())
    {
        children.push(card(Some("Кредиты"), vec![text(credit_value(credits))]));
    }
    children.extend(metadata(snapshot, model));
    (children, limiting)
}

pub fn metadata(snapshot: &Value, model: Option<&str>) -> Option<Value> {
    let populated = |part: &&str| !part.trim().is_empty();
    let model = model.filter(populated);
    let plan = snapshot.opt_str("plan").filter(populated);
    let observed = crate::describe::observed_at(snapshot).map(local_time);

    let mut line = String::new();
    for (prefix, part) in [
        ("", model),
        ("Тариф ", plan),
        ("Данные на ", observed.as_deref()),
    ] {
        let Some(part) = part else { continue };
        let separator = if line.is_empty() { "" } else { " · " };
        line.reserve(separator.len() + prefix.len() + part.len());
        line.push_str(separator);
        line.push_str(prefix);
        line.push_str(part);
    }
    (!line.is_empty()).then(|| note(line))
}

fn amount(value: &Value) -> Option<Vec<(&'static str, String)>> {
    let used = value.f64("used")?;
    let limit = value.f64("limit")?;
    let unit = value.opt_str("unit")?;
    let format = |n: f64| decimal_comma(format!("{n:.2} {unit}"));
    Some(vec![
        ("Потрачено", format(used)),
        ("Лимит", format(limit)),
        ("Осталось", format((limit - used).max(0.))),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn informational_bucket_explains_scope_without_hiding_reported_status() {
        use crate::describe::{INFORMATIONAL_SCOPE, describe};
        let sample = |informational| {
            json!({"observed_at": 1, "buckets": [
                {"id":"primary", "windows":[{"id":"daily","used_percent":25}]},
                {"id":"shared","informational":informational,"limit_reached":true,"windows":[{"id":"weekly","used_percent":99}]}
            ]})
        };
        for informational in [false, true] {
            let snapshot = sample(informational);
            let crate::describe::BadgeSummary {
                remaining, lines, ..
            } = describe(&snapshot, 1., true);
            assert_eq!(remaining, Some(if informational { 75. } else { 1. }));
            assert_eq!(
                lines.contains(&format!("shared: {INFORMATIONAL_SCOPE}")),
                informational
            );
            assert!(lines.contains(&"shared: лимит исчерпан".to_owned()));
            let (cards, preview_left) = render(&snapshot, None, 1., true);
            assert_eq!(preview_left, remaining);
            let shared = &cards[1]["children"];
            let expected = if informational {
                format!("shared · {INFORMATIONAL_SCOPE}")
            } else {
                "shared".to_owned()
            };
            assert_eq!(cards[1]["title"], expected);
            assert_eq!(shared.as_array().unwrap().len(), 3);
            assert!(
                shared
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|node| node["text"] == "Лимит исчерпан")
            );
        }
    }

    #[test]
    fn blank_bucket_names_use_the_same_id_in_badge_and_details() {
        for (name, expected) in [
            (Value::Null, "bucket-a"),
            (json!(""), "bucket-a"),
            (json!(" \t"), "bucket-a"),
            (json!(" Лимит β "), " Лимит β "),
        ] {
            let snapshot = json!({"observed_at": 1700000000, "buckets": [{
                "id": "bucket-a",
                "name": name,
                "allowed": false
            }]});
            let (cards, _) = render(&snapshot, None, 1700000000., true);
            let summary = crate::describe::describe(&snapshot, 1700000000., true);
            assert_eq!(cards[0]["title"], expected);
            assert_eq!(
                summary.lines[0],
                format!("{expected}: использование недоступно")
            );
            assert_eq!(cards[0]["children"][0]["text"], "Использование недоступно");
        }
    }

    #[test]
    fn reports_amounts_notices_and_unknown_reset_without_inventing_values() {
        let snapshot = json!({"observed_at":1700000000,"notices":["Budgets Read required"],"buckets":[
            {"id":"shared","name":"Общий лимит","windows":[{"id":"monthly","used_percent":20}]},
            {"id":"budget","windows":[{"id":"budget","used_percent":25,"amount":{"used":12.5,"limit":50,"unit":"USD"}}]}]});
        let (nodes, _) = render(&snapshot, None, 1700000000., true);
        let row = &nodes[0]["children"];
        assert_eq!(
            row[0]["text"],
            "Месяц · осталось 80% · Время сброса не указано"
        );
        let bar = &row[1];
        assert!(bar.get("label").is_none());
        assert_eq!(bar["value"].as_f64(), Some(80.));
        let rendered = serde_json::to_string(&nodes).unwrap();
        for text in [
            "80%",
            "Месяц",
            "Время сброса не указано",
            "12,50 USD",
            "37,50 USD",
            "Budgets Read required",
        ] {
            assert!(rendered.contains(text), "missing {text}");
        }
        assert!(!rendered.contains("Сброс 1970"));
        assert_eq!(amount(&Value::Null), None);
    }

    #[test]
    fn fractional_remainders_and_overage_remain_visible_in_both_quota_surfaces() {
        let snapshot = |used: f64| {
            json!({"observed_at": 1_700_000_000,
        "buckets": [{"id":"shared","windows":[{"id":"weekly","used_percent": used}]}]})
        };
        for (used, expected) in [
            (0.0, "100%"),
            (0.01, ">99,9%"),
            (0.04, ">99,9%"),
            (0.06, "99,9%"),
            (99.0, "1%"),
            (99.94, "0,1%"),
            (99.96, "<0,1%"),
            (92.5, "7,5%"),
            (100.0, "0%"),
            (100.04, "0% · сверх лимита <0,1%"),
            (100.1, "0% · сверх лимита 0,1%"),
            (125.0, "0% · сверх лимита 25%"),
            (127.5, "0% · сверх лимита 27,5%"),
        ] {
            let data = snapshot(used);
            let crate::describe::BadgeSummary {
                remaining: left,
                lines,
                ..
            } = crate::describe::describe(&data, 1_700_000_000., true);
            assert_eq!(left, Some((100.0_f64 - used).max(0.0)));
            assert_eq!(
                lines[0],
                format!("shared · 7 дн.: осталось {expected} · Время сброса не указано")
            );
            let (nodes, preview_left) = render(&data, None, 1_700_000_000., true);
            assert_eq!(preview_left, left);
            let children = &nodes[0]["children"];
            assert_eq!(children[1]["type"], "progress");
            assert!(children[1].get("label").is_none());
            assert_eq!(children[1]["value"].as_f64(), left);
            assert_eq!(children[1]["max"], 100.0);
            assert_eq!(
                children[0]["text"],
                format!("7 дн. · осталось {expected} · Время сброса не указано")
            );
        }
    }

    #[test]
    fn metadata_joins_only_the_available_labels_without_trimming_them() {
        let date = local_time(1_700_000_000.);
        for (model, snapshot, expected) in [
            (
                Some(" \t"),
                json!({"plan": "  ", "observed_at": "invalid"}),
                None,
            ),
            (Some(" модель "), Value::Null, Some(" модель ".to_owned())),
            (
                None,
                json!({"plan": " pro "}),
                Some("Тариф  pro ".to_owned()),
            ),
            (
                None,
                json!({"observed_at": 1_700_000_000}),
                Some(format!("Данные на {date}")),
            ),
            (
                Some("Модель β"),
                json!({"plan": " ", "observed_at": 1_700_000_000}),
                Some(format!("Модель β · Данные на {date}")),
            ),
            (
                Some("Модель β"),
                json!({"plan": "pro", "observed_at": 1_700_000_000}),
                Some(format!("Модель β · Тариф pro · Данные на {date}")),
            ),
        ] {
            assert_eq!(metadata(&snapshot, model), expected.map(note));
        }
    }

    #[test]
    fn badge_and_details_show_the_same_optional_observation_time() {
        for (snapshot, time) in [
            (json!({}), None),
            (json!({"observed_at":null}), None),
            (json!({"observed_at":"invalid"}), None),
            (json!({"observed_at":0}), Some(0.)),
            (json!({"observed_at":1_700_000_000}), Some(1_700_000_000.)),
        ] {
            let expected = time.map(|time| format!("Данные на {}", local_time(time)));
            let badge = crate::describe::describe(&snapshot, 10., true);
            let lines = badge
                .lines
                .iter()
                .filter(|line| line.starts_with("Данные на "))
                .map(String::as_str)
                .collect::<Vec<_>>();
            assert_eq!(lines, expected.as_deref().into_iter().collect::<Vec<_>>());
            assert_eq!(metadata(&snapshot, None), expected.map(note));
        }
    }

    #[test]
    fn amount_localizes_only_the_number_not_the_unit() {
        for unit in ["USD", "руб.", "усл. ед.", "USD.h"] {
            let value = json!({"used":12.5,"limit":50.0,"unit":unit});
            let rows = amount(&value).unwrap();
            assert_eq!(
                rows,
                vec![
                    ("Потрачено", format!("12,50 {unit}")),
                    ("Лимит", format!("50,00 {unit}")),
                    ("Осталось", format!("37,50 {unit}"))
                ]
            );
        }
    }
}
