//! Badge lines of a quota snapshot (`GET /model/quota`).

use std::borrow::Cow;

use proteus_extension::{Value, ValueExt, local_time};

pub const INFORMATIONAL_SCOPE: &str = "Справочный лимит · применимость к модели неизвестна";

/// Give the same stable title to a bucket even if no useful name was reported.
pub(crate) fn bucket_name(bucket: &Value) -> &str {
    bucket
        .opt_str("name")
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| bucket.str("id"))
}

/// Replace the first decimal point in an already formatted string.
pub(crate) fn decimal_comma(mut text: String) -> String {
    if let Some(dot) = text.find('.') {
        text.replace_range(dot..dot + 1, ",");
    }
    text
}

/// One decimal without a trailing zero, with a decimal comma: `7,5`, `80`.
pub fn number(value: f64) -> String {
    let mut text = format!("{value:.1}");
    text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    decimal_comma(text)
}

pub fn remaining(used: f64) -> f64 {
    (100. - used).clamp(0., 100.)
}

/// Informational windows never determine the enforced ring.
pub fn include_window(limiting: &mut Option<f64>, remaining: f64, informational: bool) {
    if !informational {
        *limiting = Some(limiting.map_or(remaining, |known| known.min(remaining)));
    }
}

/// Extra text only when the reported percentage actually exceeds the limit.
pub fn overage(used: f64) -> Cow<'static, str> {
    if used <= 100. {
        return "".into();
    }
    if used < 100.1 {
        return " · сверх лимита <0,1%".into();
    }
    format!(" · сверх лимита {}%", number(used - 100.)).into()
}

pub fn duration(seconds: Option<i64>, fallback: &str) -> Cow<'_, str> {
    let Some(seconds) = seconds else {
        return Cow::Borrowed(match fallback {
            "monthly" => "Месяц",
            "weekly" => "7 дн.",
            "rolling" => "Скользящее окно",
            "budget" => "Бюджет",
            other => other,
        });
    };
    for (size, label) in [(86400, "дн."), (3600, "ч"), (60, "мин")] {
        if seconds > 0 && seconds % size == 0 {
            return format!("{} {label}", seconds / size).into();
        }
    }
    format!("{seconds} с").into()
}

pub fn reset_label(timestamp: Option<f64>, now: f64) -> Cow<'static, str> {
    match timestamp {
        None => "Время сброса не указано".into(),
        Some(timestamp) if timestamp <= now => "Время сброса прошло · ожидаем новые данные".into(),
        Some(timestamp) => format!("Сброс {}", local_time(timestamp)).into(),
    }
}

/// No timestamp means the provider did not date this snapshot.
pub(crate) fn observed_at(snapshot: &Value) -> Option<f64> {
    snapshot.f64("observed_at")
}

fn display(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}

/// An explicit zero balance may be hidden. A missing balance and an
/// unlimited account carry information independent of the reported number.
pub fn credits(snapshot: &Value, hide_zero: bool) -> Option<&Value> {
    let credits = snapshot.at("credits");
    let balance = credits.at("balance");
    let zero = |balance: &Value| {
        balance.as_f64() == Some(0.)
            || balance.as_str().is_some_and(|text| {
                let text = text.trim();
                // Parsing alone can underflow a nonzero decimal to zero.
                let significand = text.split_once(['e', 'E']).map_or(text, |(value, _)| value);
                text.parse::<f64>().ok() == Some(0.)
                    && !significand.bytes().any(|byte| matches!(byte, b'1'..=b'9'))
            })
    };
    if credits.is_null() || hide_zero && !credits.bool("unlimited") && zero(balance) {
        None
    } else {
        Some(credits)
    }
}

pub fn credit_value(credits: &Value) -> String {
    if credits.bool("unlimited") {
        "без ограничений".to_owned()
    } else if !credits.at("balance").is_null() {
        display(credits.at("balance"))
    } else if credits.bool("available") {
        "доступны".to_owned()
    } else {
        "нет доступных".to_owned()
    }
}

/// One interpretation of a bucket's reported flags, in badge priority order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BucketStatus {
    #[default]
    NoNotice,
    Unavailable,
    Exhausted,
}

impl BucketStatus {
    pub(crate) fn reported(bucket: &Value) -> Self {
        if bucket.at("limit_reached").as_bool() == Some(true) {
            Self::Exhausted
        } else if bucket.at("allowed").as_bool() == Some(false) {
            Self::Unavailable
        } else {
            Self::NoNotice
        }
    }

    pub(crate) fn notice(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::NoNotice => None,
            Self::Unavailable => Some(("Использование недоступно", "warning")),
            Self::Exhausted => Some(("Лимит исчерпан", "danger")),
        }
    }
}

pub(crate) struct BadgeSummary {
    pub(crate) remaining: Option<f64>,
    pub(crate) status: BucketStatus,
    pub(crate) lines: Vec<String>,
}

/// Badge text and enforced limits from a single pass over the quota snapshot.
pub(crate) fn describe(snapshot: &Value, now: f64, hide_zero_credits: bool) -> BadgeSummary {
    let mut lines = Vec::new();
    let mut limiting: Option<f64> = None;
    let mut status = BucketStatus::default();
    let plan = snapshot.at("plan");
    if !plan.is_null() {
        lines.push(format!("План: {}", display(plan)));
    }
    for bucket in snapshot.list("buckets") {
        let name = bucket_name(bucket);
        let reported = BucketStatus::reported(bucket);
        let informational = bucket.bool("informational");
        if informational {
            lines.push(format!("{name}: {INFORMATIONAL_SCOPE}"));
        } else {
            status = status.max(reported);
        }
        match reported {
            BucketStatus::Exhausted => lines.push(format!("{name}: лимит исчерпан")),
            BucketStatus::Unavailable => lines.push(format!("{name}: использование недоступно")),
            BucketStatus::NoNotice => {}
        }
        for window in bucket.list("windows") {
            let Some(used) = window.f64("used_percent") else {
                continue;
            };
            let left = remaining(used);
            let seconds = window.i64("duration_seconds");
            include_window(&mut limiting, left, informational);
            let label = duration(seconds, window.str("id"));
            let reset = reset_label(window.f64("resets_at"), now);
            lines.push(format!(
                "{name} · {label}: осталось {}%{} · {reset}",
                number(left),
                overage(used)
            ));
        }
    }
    for notice in snapshot.list("notices").iter().filter_map(Value::as_str) {
        lines.push(notice.to_owned());
    }
    if let Some(credits) = credits(snapshot, hide_zero_credits) {
        lines.push(format!("Кредиты: {}", credit_value(credits)));
    }
    if let Some(time) = observed_at(snapshot) {
        lines.push(format!("Данные на {}", local_time(time)));
    }
    BadgeSummary {
        remaining: limiting,
        status,
        lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn decimal_display_keeps_previous_rounding_at_special_values() {
        for value in [
            0.,
            -0.,
            0.04,
            0.05,
            -0.05,
            99.99,
            127.55,
            f64::MIN,
            f64::MAX,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
        ] {
            let previous = format!("{value:.1}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .replace('.', ",");
            assert_eq!(number(value), previous);
        }
    }

    #[test]
    fn window_formatting_and_missing_provider() {
        assert_eq!(duration(Some(604_800), "w"), "7 дн.");
        assert_eq!(duration(Some(18_000), "w"), "5 ч");
        assert_eq!(duration(Some(90), "w"), "90 с");
        assert_eq!(duration(None, "primary"), "primary");
        assert_eq!(number(remaining(92.5)), "7,5");
        assert_eq!(number(remaining(20.)), "80");
        assert_eq!(number(0.), "0");
        assert_eq!(remaining(130.), 0.);
        assert_eq!(reset_label(None, 10.), "Время сброса не указано");
        assert!(reset_label(Some(5.), 10.).contains("прошло"));
    }

    #[test]
    fn describes_buckets_and_credits() {
        let snapshot = json!({"observed_at": 1_700_000_000, "plan": "pro", "credits": {"unlimited": false, "balance": 12.5},
            "buckets": [{"id": "main", "limit_reached": true, "windows": [
                {"id": "weekly", "duration_seconds": 604_800, "used_percent": 92.5},
                {"id": "other", "duration_seconds": 604_800, "used_percent": 80},
                {"id": "burst", "used_percent": 10, "resets_at": 5}]},
                {"id": "spare", "name": "Spare", "allowed": false, "windows": []}]});
        let BadgeSummary {
            remaining: left,
            lines,
            ..
        } = describe(&snapshot, 10., true);
        assert_eq!(left, Some(7.5));
        assert_eq!(
            lines[..5],
            [
                "План: pro",
                "main: лимит исчерпан",
                "main · 7 дн.: осталось 7,5% · Время сброса не указано",
                "main · 7 дн.: осталось 20% · Время сброса не указано",
                "main · burst: осталось 90% · Время сброса прошло · ожидаем новые данные",
            ]
        );
        assert_eq!(
            lines[5..7],
            ["Spare: использование недоступно", "Кредиты: 12.5"]
        );
        assert!(lines[7].starts_with("Данные на "));
        let BadgeSummary {
            remaining: left,
            lines,
            ..
        } = describe(
            &json!({"observed_at": 0, "buckets": [], "credits": {"unlimited": true}}),
            10.,
            true,
        );
        assert_eq!(
            (left, lines[0].as_str()),
            (None, "Кредиты: без ограничений")
        );
    }
    #[test]
    fn all_enforced_windows_limit_badge_but_informational_budgets_do_not() {
        let snapshot = json!({"observed_at":1700000000,"buckets":[
            {"id":"shared","windows":[{"id":"rolling","used_percent":96},{"id":"weekly","used_percent":21},{"id":"unknown"}]},
            {"id":"budget","informational":true,"windows":[{"id":"budget","used_percent":99}]}]});
        let BadgeSummary {
            remaining: left,
            lines,
            ..
        } = describe(&snapshot, 1700000000., true);
        assert_eq!(left, Some(4.));
        assert!(!lines.iter().any(|line| line.contains("unknown")));
        assert!(lines.iter().any(|line| line.contains("осталось 1%")));
        assert_eq!(
            reset_label(Some(1_700_003_600.), 1_700_000_000.),
            format!("Сброс {}", local_time(1_700_003_600.))
        );
    }

    #[test]
    fn badge_status_ignores_informational_flags_and_picks_highest_severity() {
        let mut snapshot = json!({"buckets":[
            {"id":"advisory","informational":true,"limit_reached":true},
            {"id":"active","allowed":false}
        ]});
        let summary = describe(&snapshot, 0., false);
        assert_eq!(summary.status, BucketStatus::Unavailable);
        assert!(
            summary
                .lines
                .iter()
                .any(|line| line == "advisory: лимит исчерпан")
        );
        snapshot["buckets"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"exhausted","limit_reached":true,"allowed":false}));
        assert_eq!(
            describe(&snapshot, 0., false).status,
            BucketStatus::Exhausted
        );
        snapshot["buckets"].as_array_mut().unwrap().reverse();
        assert_eq!(
            describe(&snapshot, 0., false).status,
            BucketStatus::Exhausted
        );
    }

    #[test]
    fn hides_only_explicit_zero_credit_balances() {
        for (balance, unlimited, zero) in [
            (json!("0"), false, true),
            (json!(" -0.00 "), false, true),
            (json!(0), false, true),
            (json!("0e-3"), false, true),
            (json!("1e-400"), false, false),
            (json!("0.01"), false, false),
            (Value::Null, false, false),
            (json!("unknown"), false, false),
            (json!("0"), true, false),
        ] {
            let snapshot = json!({"credits": {"balance": balance, "unlimited": unlimited}});
            assert_eq!(credits(&snapshot, true).is_none(), zero, "{snapshot}");
            assert!(credits(&snapshot, false).is_some(), "{snapshot}");
        }
    }
}
