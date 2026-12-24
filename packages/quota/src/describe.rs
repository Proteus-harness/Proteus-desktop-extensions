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

/// Decimal rounding must not present a partial remainder as empty or full.
pub fn remaining_number(left: f64) -> Cow<'static, str> {
    if left > 0. && left < 0.05 {
        "<0,1".into()
    } else if (99.95..100.).contains(&left) {
        ">99,9".into()
    } else {
        number(left).into()
    }
}

fn remaining(used: f64) -> f64 {
    (100. - used).clamp(0., 100.)
}

pub(crate) fn measured_percent(window: &Value) -> Option<f64> {
    // A negative percentage does not measure spent quota. Keep genuine
    // zero and overages distinct from unavailable telemetry.
    window.f64("used_percent").filter(|used| used.is_finite() && *used >= 0.)
}

/// A missing measurement is not a full window. Cards already name the bucket;
/// standalone badge lines prefix it. Both report the same measured remainder.
pub(crate) fn window_line(window: &Value, now: f64, bucket: Option<&str>) -> Option<(f64, String)> {
    let used = measured_percent(window)?;
    let left = remaining(used);
    let period = duration(window.i64("duration_seconds"), window.str("id"));
    let timestamp = window.f64("resets_at");
    // The badge tooltip keeps the exact local deadline. The open popup
    // counts down from wall time even when the provider's snapshot is old.
    let reset = match (bucket, timestamp) {
        (None, Some(timestamp)) if timestamp > now => countdown(timestamp - now).into(),
        _ => reset_label(timestamp, now),
    };
    let (name, after_name, after_period) = match bucket {
        Some(name) => (name, " · ", ": осталось "),
        None => ("", "", " · осталось "),
    };
    let line = [
        name,
        after_name,
        &period,
        after_period,
        &remaining_number(left),
        "%",
        &overage(used),
        " · ",
        &reset,
    ]
    .concat();
    Some((left, line))
}

/// Informational windows never determine the enforced ring.
pub fn include_window(limiting: &mut Option<f64>, remaining: f64, informational: bool) {
    if !informational {
        *limiting = Some(limiting.map_or(remaining, |known| known.min(remaining)));
    }
}

/// Extra text only when the reported percentage actually exceeds the limit.
fn overage(used: f64) -> Cow<'static, str> {
    if used <= 100. {
        return "".into();
    }
    if used < 100.1 {
        return " · сверх лимита <0,1%".into();
    }
    format!(" · сверх лимита {}%", number(used - 100.)).into()
}

fn duration(seconds: Option<i64>, fallback: &str) -> Cow<'_, str> {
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

fn reset_label(timestamp: Option<f64>, now: f64) -> Cow<'static, str> {
    match timestamp {
        None => "Время сброса не указано".into(),
        Some(timestamp) if timestamp <= now => "Время сброса прошло · ожидаем новые данные".into(),
        Some(timestamp) => format!("Сброс {}", local_time(timestamp)).into(),
    }
}

fn countdown(seconds: f64) -> String {
    if seconds < 60. {
        return "сброс менее чем через минуту".into();
    }
    let minutes = (seconds / 60.).ceil() as u64;
    match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("сброс через {minutes} мин"),
        (hours, 0) => format!("сброс через {hours} ч"),
        (hours, minutes) => format!("сброс через {hours} ч {minutes} мин"),
    }
}

/// No timestamp means the provider did not date this snapshot.
pub(crate) fn observed_at(snapshot: &Value) -> Option<f64> {
    snapshot.f64("observed_at")
}

// Preserve compact non-scalar balances accepted by older views, but do not
// send arbitrary response metadata to a caption. The stack writer stops as
// soon as its one-label budget is exhausted; only a complete value can fit.
fn legacy_balance(balance: &Value) -> Option<String> {
    const CAPTION_BYTES: usize = 256;
    let mut writer = std::io::Cursor::new([0; CAPTION_BYTES]);
    serde_json::to_writer(&mut writer, balance).ok()?;
    let len = writer.position() as usize;
    Some(
        std::str::from_utf8(&writer.get_ref()[..len])
            .ok()?
            .to_owned(),
    )
}

/// Project only the display value and whether the provider supplied an
/// object. A malformed non-null row is diagnostic, not a visible quota.
pub(super) fn credit_caption(snapshot: &Value, hide_zero: bool) -> Option<(bool, Cow<'_, str>)> {
    const UNAVAILABLE: &str = "нет доступных";
    let credits = snapshot.at("credits");
    if credits.is_null() {
        return None;
    }
    if !credits.is_object() {
        return Some((false, UNAVAILABLE.into()));
    }
    if credits.bool("unlimited") {
        return Some((true, "без ограничений".into()));
    }
    let zero = |balance: &Value| {
        balance.as_f64() == Some(0.)
            || balance.as_str().is_some_and(|text| {
                let text = text.trim();
                // A nonzero significand cannot be an explicit zero, even
                // if floating-point parsing would underflow it.
                let significand = text.split_once(['e', 'E']).map_or(text, |(value, _)| value);
                !significand.bytes().any(|byte| matches!(byte, b'1'..=b'9'))
                    && text.parse::<f64>().ok() == Some(0.)
            })
    };
    let balance = credits.at("balance");
    if hide_zero && zero(balance) {
        return None;
    }
    let availability = || {
        Cow::Borrowed(if credits.bool("available") {
            "доступны"
        } else {
            UNAVAILABLE
        })
    };
    let caption = match balance {
        Value::Null => availability(),
        Value::String(text) => Cow::Borrowed(text.as_str()),
        Value::Number(number) => Cow::Owned(number.to_string()),
        value => legacy_balance(value).map_or_else(availability, Cow::Owned),
    };
    Some((true, caption))
}

/// One interpretation of a bucket's reported flags, in badge priority order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BucketStatus {
    #[default]
    Unreported,
    NoNotice,
    Unavailable,
    Exhausted,
}

impl BucketStatus {
    pub(crate) fn reported(bucket: &Value) -> Self {
        let reached = bucket.at("limit_reached").as_bool();
        if reached == Some(true) {
            return Self::Exhausted;
        }
        match (reached, bucket.at("allowed").as_bool()) {
            (_, Some(false)) => Self::Unavailable,
            (None, None) => Self::Unreported,
            _ => Self::NoNotice,
        }
    }

    pub(crate) fn notice(self) -> Option<BucketNotice> {
        Some(match self {
            Self::Unreported | Self::NoNotice => return None,
            Self::Unavailable => BucketNotice {
                line: "использование недоступно",
                detail: "Использование недоступно",
                tone: "warning",
            },
            Self::Exhausted => BucketNotice {
                line: "лимит исчерпан",
                detail: "Лимит исчерпан",
                tone: "danger",
            },
        })
    }
}

/// One visible warning, phrased separately after the bucket name and
/// as a standalone sentence. Status priority is independent of wording.
pub(crate) struct BucketNotice {
    line: &'static str,
    pub(crate) detail: &'static str,
    pub(crate) tone: &'static str,
}

pub(crate) struct BadgeSummary {
    pub(crate) remaining: Option<f64>,
    pub(crate) status: BucketStatus,
    pub(crate) has_visible_quota: bool,
    pub(crate) lines: Vec<String>,
}

/// Badge text and enforced limits from a single pass over the quota snapshot.
pub(crate) fn describe(snapshot: &Value, now: f64, hide_zero_credits: bool) -> BadgeSummary {
    let mut lines = Vec::new();
    let mut limiting: Option<f64> = None;
    let mut status = BucketStatus::default();
    // Plan and timestamp describe the snapshot, not a reported quota.
    let mut has_visible_quota = false;
    // Match the popup's plan caption: only nonblank provider text.
    if let Some(plan) = snapshot
        .opt_str("plan")
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
    {
        lines.push(format!("План: {plan}"));
    }
    for bucket in snapshot.list("buckets") {
        let name = bucket_name(bucket);
        let reported = BucketStatus::reported(bucket);
        let informational = bucket.bool("informational");
        has_visible_quota |= informational || reported != BucketStatus::Unreported;
        if informational {
            lines.push(format!("{name}: {INFORMATIONAL_SCOPE}"));
        } else {
            status = status.max(reported);
        }
        if let Some(notice) = reported.notice() {
            lines.push(format!("{name}: {}", notice.line));
        }
        for window in bucket.list("windows") {
            if let Some((left, line)) = window_line(window, now, Some(name)) {
                has_visible_quota = true;
                include_window(&mut limiting, left, informational);
                lines.push(line);
            }
        }
    }
    for notice in snapshot.list("notices").iter().filter_map(Value::as_str) {
        has_visible_quota = true;
        lines.push(notice.to_owned());
    }
    if let Some((reported, caption)) = credit_caption(snapshot, hide_zero_credits) {
        has_visible_quota |= reported;
        lines.push(format!("Кредиты: {caption}"));
    }
    if let Some(time) = observed_at(snapshot) {
        lines.push(format!("Данные на {}", local_time(time)));
    }
    BadgeSummary {
        remaining: limiting,
        status,
        has_visible_quota,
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
    fn popup_counts_down_total_hours_without_reporting_an_early_reset() {
        let window = json!({"id":"weekly","used_percent":89,"resets_at":1_800_000_000});
        for (seconds, expected) in [
            (7. * 86400., "сброс через 168 ч"),
            (3660., "сброс через 1 ч 1 мин"),
            (3600.2, "сброс через 1 ч 1 мин"),
            (3600., "сброс через 1 ч"),
            (60., "сброс через 1 мин"),
            (59., "сброс менее чем через минуту"),
            (0., "Время сброса прошло · ожидаем новые данные"),
            (-60., "Время сброса прошло · ожидаем новые данные"),
        ] {
            let (_, line) = window_line(&window, 1_800_000_000. - seconds, None).unwrap();
            assert_eq!(line, format!("7 дн. · осталось 11% · {expected}"));
        }
        let (_, tip) = window_line(&window, 1_799_000_000., Some("Codex")).unwrap();
        assert!(tip.ends_with(&format!("Сброс {}", local_time(1_800_000_000.))));
    }

    #[test]
    fn quota_badge_and_popup_distinguish_negative_usage_from_zero_usage() {
        for (used, expected) in [
            (json!(-1), None),
            (json!(-0.001), None),
            (Value::Null, None),
            (json!(0), Some(100.)),
            (json!(-0.0), Some(100.)),
            (json!(25.5), Some(74.5)),
            (json!(112), Some(0.)),
        ] {
            let snapshot = json!({"buckets":[{"id":"codex","windows":[
                {"id":"weekly","used_percent":used}
            ]}]});
            let badge = describe(&snapshot, 10., true);
            let (popup, popup_remaining) = crate::view::render(&snapshot, 10., true);
            assert_eq!(badge.remaining, expected, "badge: {used}");
            assert_eq!(badge.has_visible_quota, expected.is_some(), "badge: {used}");
            assert_eq!(popup_remaining, expected, "popup: {used}");
            let text = serde_json::to_string(&popup).unwrap();
            assert_eq!(
                text.contains("Провайдер не сообщил расход для этого окна"),
                expected.is_none(),
                "popup: {used}"
            );
            assert_eq!(text.contains("\"type\":\"progress\""), expected.is_some());
        }
    }

    #[test]
    fn metadata_only_bucket_does_not_keep_the_badge_visible() {
        let missing = json!({
            "observed_at": 1_700_000_000, "plan": "pro", "credits": null,
            "buckets": [{"id":"codex", "name":"Codex", "windows": [],
                         "allowed":null, "limit_reached":null}]
        });
        let summary = describe(&missing, 1_700_000_000., true);
        assert!(!summary.has_visible_quota);
        assert_eq!(summary.remaining, None);
        assert_eq!(summary.status, BucketStatus::Unreported);

        let mut changed = missing.clone();
        changed["buckets"][0]["windows"] = json!([{"id":"daily","used_percent":100}]);
        let exhausted = describe(&changed, 1_700_000_000., true);
        assert!(exhausted.has_visible_quota);
        assert_eq!(exhausted.remaining, Some(0.));

        changed = missing.clone();
        changed["buckets"][0]["allowed"] = json!(true);
        let explicit = describe(&changed, 1_700_000_000., true);
        assert!(explicit.has_visible_quota);
        assert_eq!(explicit.status, BucketStatus::NoNotice);
        changed["buckets"][0]["allowed"] = json!(false);
        assert_eq!(
            describe(&changed, 1_700_000_000., true).status,
            BucketStatus::Unavailable
        );

        changed = missing.clone();
        changed["notices"] = json!(["Часть данных недоступна"]);
        assert!(describe(&changed, 1_700_000_000., true).has_visible_quota);

        changed = missing;
        changed["credits"] = json!({"available":false,"unlimited":false,"balance":"0"});
        assert!(!describe(&changed, 1_700_000_000., true).has_visible_quota);
        assert!(describe(&changed, 1_700_000_000., false).has_visible_quota);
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
    fn quota_badge_does_not_publish_large_structured_metadata() {
        let archive = "irrelevant provider metadata".repeat(4096);
        let snapshot = json!({
            "plan": {"diagnostic": archive},
            "credits": {"available": true, "balance": [archive]},
            "buckets": [{"id":"weekly","windows":[{"id":"weekly","used_percent":40}]}]
        });
        let summary = describe(&snapshot, 10., true);
        assert_eq!(summary.remaining, Some(60.));
        assert!(summary.has_visible_quota);
        assert_eq!(
            summary.lines.len(),
            2,
            "only the measured window and credit availability"
        );
        assert_eq!(summary.lines[1], "Кредиты: доступны");
        assert_eq!(
            credit_caption(&snapshot, true),
            Some((true, Cow::Borrowed("доступны"))),
        );

        let scalar = json!({"plan":" pro ", "credits":{"available":false,"balance":12.5}});
        let summary = describe(&scalar, 10., true);
        assert_eq!(summary.lines, ["План: pro", "Кредиты: 12.5"]);
    }

    #[test]
    fn hides_only_explicit_zero_credit_balances() {
        for (balance, unlimited, zero) in [
            (json!("0"), false, true),
            (json!(" -0.00 "), false, true),
            (json!(0), false, true),
            (json!("0e-3"), false, true),
            (json!("+0.000E+10"), false, true),
            (json!("0e-"), false, false),
            (json!("1e-400"), false, false),
            (json!("0.01"), false, false),
            (Value::Null, false, false),
            (json!("unknown"), false, false),
            (json!("0"), true, false),
        ] {
            let snapshot = json!({"credits": {"balance": balance, "unlimited": unlimited}});
            assert_eq!(
                credit_caption(&snapshot, true).is_none(),
                zero,
                "{snapshot}"
            );
            assert!(credit_caption(&snapshot, false).is_some(), "{snapshot}");
        }
    }
}
