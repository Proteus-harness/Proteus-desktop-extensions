//! Quota details use the provider's own heading and compact progress rows.

use std::time::Duration;

use proteus_extension::ui::{Node, button, kv, note, progress, row, stack, text};
use proteus_extension::{Value, ValueExt, local, local_time};

use crate::describe::{
    BucketStatus, bucket_name, credit_caption, decimal_comma, include_window, window_line,
};

/// Wake at the next change of an already visible reset label, not every tick
/// of the clock. This deadline is independent of provider freshness.
pub(super) fn next_reset_redraw(snapshot: &Value, now: f64) -> Option<Duration> {
    snapshot
        .list("buckets")
        .iter()
        .flat_map(|bucket| bucket.list("windows"))
        .filter_map(|window| {
            window.f64("used_percent")?;
            let left = window.f64("resets_at")? - now;
            if left <= 0. {
                return None;
            }
            let delay = if left < 60. {
                left
            } else if left == 60. {
                0.
            } else {
                let phase = left % 60.;
                if phase == 0. { 60. } else { phase }
            };
            Some(Duration::from_secs_f64(delay.max(0.05)))
        })
        .min()
}

/// Detail nodes and the enforced remainder for a preview's badge.
pub fn render(snapshot: &Value, now: f64, hide_zero_credits: bool) -> (Vec<Value>, Option<f64>) {
    let mut children = Vec::new();
    let mut limiting = None;
    let mut subtitle = metadata(snapshot, now).map(|metadata| note(format!("· {metadata}")));
    let buckets = snapshot.list("buckets");
    if buckets.is_empty() {
        children.push(heading("Лимиты", subtitle.take()));
    }
    for (index, bucket) in buckets.iter().enumerate() {
        let name = bucket_name(bucket);
        let informational = bucket.bool("informational");
        let mut windows = vec![if index == 0 {
            heading(name, subtitle.take())
        } else {
            text(name)
        }];
        if informational {
            windows.push(note(crate::describe::INFORMATIONAL_SCOPE));
        }
        if let Some(notice) = BucketStatus::reported(bucket).notice() {
            windows.push(note(notice.detail).with("tone", notice.tone));
        } else if bucket.list("windows").is_empty() {
            windows.push(note("Провайдер не сообщил окна лимита"));
        }
        for window in bucket.list("windows") {
            let Some((left, line)) = window_line(window, now, None) else {
                windows.push(note("Провайдер не сообщил расход для этого окна"));
                continue;
            };
            include_window(&mut limiting, left, informational);
            windows.push(note(line));
            windows.push(progress(left, 100.));
            if let Some(amount) = amount(window.at("amount")) {
                windows.push(kv(amount));
            }
        }
        children.push(stack(windows).with("gap", "small"));
    }
    for notice in snapshot.list("notices").iter().filter_map(Value::as_str) {
        children.push(note(notice).with("tone", "warning"));
    }
    if let Some((true, caption)) = credit_caption(snapshot, hide_zero_credits) {
        children.push(text(format!("Кредиты · {caption}")));
    }
    (children, limiting)
}

fn heading(name: &str, trailing: Option<Value>) -> Value {
    let mut items = vec![text(name).with("size", "large")];
    items.extend(trailing);
    row(items).with("gap", "small")
}

pub fn status(message: String, failed: bool) -> Vec<Value> {
    let message = note(message);
    let (retry, message) = if failed {
        let retry = button("Повторить", "refresh")
            .with("variant", "ghost")
            .with("icon", "refresh-cw");
        (Some(retry), message.with("tone", "danger"))
    } else {
        (None, message)
    };
    vec![heading("Лимиты", retry), message]
}

fn metadata(snapshot: &Value, now: f64) -> Option<String> {
    let plan = snapshot
        .opt_str("plan")
        .map(str::trim)
        .filter(|plan| !plan.is_empty());
    let observed = crate::describe::observed_at(snapshot).map(|timestamp| {
        let seen = local(timestamp);
        let today = local(now);
        if (seen.year, seen.month, seen.day) == (today.year, today.month, today.day) {
            format!("{:02}:{:02}", seen.hour, seen.minute)
        } else {
            local_time(timestamp)
        }
    });
    match (plan, observed) {
        (Some(plan), Some(time)) => Some(format!("{plan} · {time}")),
        (Some(plan), None) => Some(plan.to_owned()),
        (None, time) => time,
    }
}

fn amount(value: &Value) -> Option<Vec<(&'static str, String)>> {
    let used = value.f64("used")?;
    let limit = value.f64("limit")?;
    let unit = value.opt_str("unit")?;
    let format = |n: f64| {
        // Like the percent label, a positive provider amount rounded to
        // zero is not evidence that nothing was spent or nothing remains.
        if n > 0. && n < 0.005 {
            format!("<0,01 {unit}")
        } else {
            decimal_comma(format!("{n:.2} {unit}"))
        }
    };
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
    fn reset_clock_wakes_only_at_a_visible_label_boundary() {
        let delay = |left| {
            next_reset_redraw(
                &json!({"buckets":[{"windows":[
                    {"used_percent":10,"resets_at":1000. + left},
                    {"resets_at":1000.001},
                    {"used_percent":10,"resets_at":999.},
                ]}]}),
                1000.,
            )
        };
        for (left, ms) in [
            (179.5, 59_500),
            (120., 60_000),
            (61., 1_000),
            (60., 50),
            (59.5, 59_500),
            (1.25, 1_250),
            (0.01, 50),
        ] {
            assert_eq!(delay(left), Some(Duration::from_millis(ms)), "{left}");
        }
        assert_eq!(delay(0.), None);
    }

    #[test]
    fn credits_diagnostics_do_not_authorize_a_popup_card() {
        use crate::describe::describe;

        for (credits, hide, expected, reported) in [
            (Value::Null, true, None, false),
            (json!(false), true, Some("нет доступных"), false),
            (json!([0]), false, Some("нет доступных"), false),
            (json!({"available":true}), true, Some("доступны"), true),
            (json!({"balance":"0", "available":true}), true, None, false),
            (
                json!({"balance":"0", "available":true}),
                false,
                Some("0"),
                true,
            ),
            (
                json!({"balance":" -0.0e-999 ", "available":true}),
                true,
                None,
                false,
            ),
            (json!({"balance":"1e-999"}), true, Some("1e-999"), true),
            (
                json!({"unlimited":true, "balance":0}),
                true,
                Some("без ограничений"),
                true,
            ),
            (json!({"balance":[0,true]}), true, Some("[0,true]"), true),
        ] {
            let snapshot = json!({"credits":credits});
            let summary = describe(&snapshot, 0., hide);
            assert_eq!(summary.has_visible_quota, reported, "{snapshot}");
            let badge = expected.map(|label| format!("Кредиты: {label}"));
            assert_eq!(summary.lines.first(), badge.as_ref(), "{snapshot}");
            let (cards, remainder) = render(&snapshot, 0., hide);
            let popup = expected
                .filter(|_| reported)
                .map(|label| format!("Кредиты · {label}"));
            let card = cards.get(1).and_then(|node| node.opt_str("text"));
            assert_eq!(card, popup.as_deref(), "{snapshot}");
            assert_eq!(remainder, None, "{snapshot}");
        }
    }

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
            let (cards, preview_left) = render(&snapshot, 1., true);
            assert_eq!(preview_left, remaining);
            let shared = &cards[1]["children"];
            assert_eq!(shared[0]["text"], "shared");
            assert_eq!(shared[1]["text"] == INFORMATIONAL_SCOPE, informational);
            assert_eq!(
                shared.as_array().unwrap().len(),
                4 + usize::from(informational)
            );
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
    fn the_budget_table_distinguishes_sub_cent_values_and_confirmed_zero() {
        for (used, limit, expected_spent, expected_left) in [
            (0., 1., "0,00 USD", "1,00 USD"),
            (0.0004, 1., "<0,01 USD", "1,00 USD"),
            (0.997, 1., "1,00 USD", "<0,01 USD"),
            (0.006, 1., "0,01 USD", "0,99 USD"),
            (1., 1., "1,00 USD", "0,00 USD"),
            (1.15, 1., "1,15 USD", "0,00 USD"),
        ] {
            let snapshot = json!({"buckets":[{"id":"quoted", "windows":[{
                "id":"budget", "used_percent":100. * used / limit,
                "amount":{"used":used,"limit":limit,"unit":"USD"}
            }]}]});
            let (nodes, remaining) = render(&snapshot, 1_700_000_000., true);
            let window = &nodes[0]["children"];
            assert_eq!(window[3]["type"], "table");
            assert_eq!(
                window[3]["rows"],
                json!([
                    ["Потрачено", expected_spent],
                    ["Лимит", "1,00 USD"],
                    ["Осталось", expected_left]
                ]),
                "used={used} limit={limit}"
            );
            assert_eq!(remaining, Some((100.0_f64 - 100. * used / limit).max(0.)));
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
            let (cards, _) = render(&snapshot, 1700000000., true);
            let summary = crate::describe::describe(&snapshot, 1700000000., true);
            assert_eq!(cards[0]["children"][0]["children"][0]["text"], expected);
            assert_eq!(
                summary.lines[0],
                format!("{expected}: использование недоступно")
            );
            assert_eq!(cards[0]["children"][1]["text"], "Использование недоступно");
        }
    }

    #[test]
    fn reports_amounts_notices_and_unknown_reset_without_inventing_values() {
        let snapshot = json!({"observed_at":1700000000,"notices":["Budgets Read required"],"buckets":[
            {"id":"shared","name":"Общий лимит","windows":[{"id":"monthly","used_percent":20}]},
            {"id":"budget","windows":[{"id":"budget","used_percent":25,"amount":{"used":12.5,"limit":50,"unit":"USD"}}]}]});
        let (nodes, _) = render(&snapshot, 1700000000., true);
        let row = &nodes[0]["children"];
        assert_eq!(
            row[1]["text"],
            "Месяц · осталось 80% · Время сброса не указано"
        );
        let bar = &row[2];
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
            let (nodes, preview_left) = render(&data, 1_700_000_000., true);
            assert_eq!(preview_left, left);
            let children = &nodes[0]["children"];
            assert_eq!(children[2]["type"], "progress");
            assert!(children[2].get("label").is_none());
            assert_eq!(children[2]["value"].as_f64(), left);
            assert_eq!(children[2]["max"], 100.0);
            assert_eq!(
                children[1]["text"],
                format!("7 дн. · осталось {expected} · Время сброса не указано")
            );
        }
    }

    #[test]
    fn header_shows_only_the_plan_and_local_time_beside_the_provider() {
        let now = 1_700_000_000.;
        let snapshot = json!({"plan":" prolite ", "observed_at":now, "buckets":[{
            "id":"codex", "name":"Codex", "windows":[{
                "id":"weekly","used_percent":89,"resets_at":now + 124. * 3600. + 600.
            }]
        }]});
        let (nodes, left) = render(&snapshot, now, true);
        assert_eq!(left, Some(11.));
        assert_eq!(nodes.len(), 1);
        let rows = nodes[0].list("children");
        assert_eq!(rows.len(), 3);
        let header = rows[0].list("children");
        assert_eq!(header[0]["text"], "Codex");
        let seen = local(now);
        assert_eq!(
            header[1]["text"],
            format!("· prolite · {:02}:{:02}", seen.hour, seen.minute)
        );
        assert_eq!(header.len(), 2);
        assert_eq!(header[0]["size"], "large");
        assert_eq!(header[1]["tone"], "muted");
        assert_eq!(
            rows[1]["text"],
            "7 дн. · осталось 11% · сброс через 124 ч 10 мин"
        );
        assert_eq!(rows[2]["type"], "progress");
        let (later, _) = render(&snapshot, now + 2. * 86400., true);
        let rows = later[0].list("children");
        assert_eq!(rows[0].list("children").len(), 2);
        assert_eq!(
            rows[0]["children"][1]["text"],
            format!("· prolite · {}", local_time(now))
        );
        assert_eq!(
            rows[1]["text"],
            "7 дн. · осталось 11% · сброс через 76 ч 10 мин"
        );
    }

    #[test]
    fn credits_only_snapshot_has_no_empty_header_slot() {
        let snapshot = json!({"plan":" ", "observed_at":"missing", "credits":{"balance":2}});
        assert_eq!(metadata(&snapshot, 10.), None);
        assert_eq!(
            metadata(&json!({"plan": " pro "}), 10.).as_deref(),
            Some("pro")
        );
        let (nodes, left) = render(&snapshot, 10., true);
        assert_eq!(left, None);
        assert_eq!(nodes[0]["children"][0]["text"], "Лимиты");
        assert_eq!(nodes[0].list("children").len(), 1);
        assert_eq!(nodes[1]["text"], "Кредиты · 2");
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
            assert_eq!(metadata(&snapshot, 1_800_000_000.), time.map(local_time));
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
