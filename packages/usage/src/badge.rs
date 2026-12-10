use proteus_extension::ui::{select_owned, setting_row, stack};
use proteus_extension::{Host, Result, Value, exact, json};

use crate::report::Totals;

const DISPLAY: &str = "badge_display";
const LENGTH: &str = "badge_length";
const LABELS: &str = "badge_labels";
const LENGTHS: [(&str, &str); 2] = [
    ("compact", "Короткие (23m)"),
    ("exact", "Точные (23 000 000)"),
];
const LABEL_STYLES: [(&str, &str); 2] = [("named", "С подписями"), ("bare", "Только числа")];

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Mode {
    #[default]
    Title,
    Icon,
    Cache,
    Input,
    Output,
    All,
}

const MODES: [(Mode, &str, &str); 6] = [
    (Mode::Title, "title", "Иконка и название"),
    (Mode::Icon, "icon", "Только иконка"),
    (Mode::Cache, "cache", "Cache hit"),
    (Mode::Input, "input", "Вход"),
    (Mode::Output, "output", "Выход"),
    (Mode::All, "all", "Все показатели"),
];

impl Mode {
    fn read(host: &Host) -> Self {
        if let Some(id) = host.preferences().get(DISPLAY).and_then(Value::as_str)
            && let Some(&(mode, _, _)) = MODES.iter().find(|(_, option, _)| *option == id)
        {
            return mode;
        }
        Self::default()
    }

    fn select(self) -> Value {
        let (_, id, label) = MODES
            .into_iter()
            .find(|(mode, _, _)| *mode == self)
            .unwrap_or(MODES[0]);
        setting_row(
            "badge-display",
            "В строке чата",
            select_owned(
                DISPLAY,
                label,
                MODES.map(|(_, id, label)| (json!(id), label.to_owned())),
                &json!(id),
                DISPLAY,
            ),
        )
    }

    fn face(self, totals: Option<&Totals>, exact_numbers: bool, bare: bool) -> Value {
        let tokens = if exact_numbers { exact } else { compact_tokens };
        let cache = || {
            totals
                .and_then(Totals::cache_hit_rate)
                .map_or_else(|| "—".into(), |rate| rate.replace(' ', ""))
        };
        let input = || tokens(totals.and_then(|totals| totals.input));
        let output = || tokens(totals.and_then(|totals| totals.output));
        let text = match self {
            Self::Title => "Объём".into(),
            Self::Cache => cache(),
            Self::Input => input(),
            Self::Output => output(),
            Self::All if bare => format!("{} · {} · {}", cache(), input(), output()),
            Self::All => format!("Cache hit {} · Вх {} · Вых {}", cache(), input(), output()),
            Self::Icon => return json!({"type":"icon", "tone":"muted"}),
        };
        json!({"type":"text", "text":text, "icon":self == Self::Title, "tone":"muted"})
    }
}

pub fn needs_usage(host: &Host) -> bool {
    !matches!(Mode::read(host), Mode::Title | Mode::Icon)
}

pub fn face(host: &Host, totals: Option<&Totals>) -> Value {
    let mode = Mode::read(host);
    let has_value = match mode {
        Mode::Title | Mode::Icon => true,
        Mode::Cache => totals.and_then(Totals::cache_hit_rate).is_some(),
        Mode::Input => totals.is_some_and(|totals| totals.input.is_some()),
        Mode::Output => totals.is_some_and(|totals| totals.output.is_some()),
        Mode::All => totals.is_some_and(|totals| totals.input.is_some() || totals.output.is_some()),
    };
    let displayed = if has_value { mode } else { Mode::Title };
    displayed.face(
        totals,
        enabled(host, LENGTH, LENGTHS),
        enabled(host, LABELS, LABEL_STYLES),
    )
}

fn enabled(host: &Host, key: &str, choices: [(&str, &str); 2]) -> bool {
    host.preferences().get(key).and_then(Value::as_str) == Some(choices[1].0)
}

fn choice(host: &Host, key: &str, label: &str, choices: [(&str, &str); 2]) -> Value {
    let (id, selected) = choices[usize::from(enabled(host, key, choices))];
    setting_row(
        key,
        label,
        select_owned(
            key,
            selected,
            choices.map(|(id, label)| (json!(id), label.into())),
            &json!(id),
            key,
        ),
    )
}

pub fn settings(host: &Host) -> Value {
    stack(vec![
        Mode::read(host).select(),
        choice(host, LENGTH, "Длина чисел", LENGTHS),
        choice(host, LABELS, "Все показатели", LABEL_STYLES),
    ])
}

pub fn save(host: &mut Host, action: &str, value: &Value) -> Result {
    let Some(id) = value.as_str() else {
        return Ok(());
    };
    let default = match action {
        DISPLAY if MODES.iter().any(|(_, choice, _)| *choice == id) => MODES[0].1,
        LENGTH if LENGTHS.iter().any(|(choice, _)| *choice == id) => LENGTHS[0].0,
        LABELS if LABEL_STYLES.iter().any(|(choice, _)| *choice == id) => LABEL_STYLES[0].0,
        _ => return Ok(()),
    };
    host.set_visual_preference(action, (id != default).then(|| json!(id)))
}

fn compact_tokens(count: Option<i64>) -> String {
    let Some(count) = count else {
        return "—".into();
    };
    if count < 1_000 {
        return count.to_string();
    }
    let count = u128::from(count as u64);
    let mut scale = 1_000;
    for suffix in ["k", "m", "b", "t", "p", "e"] {
        let tenths = (count * 10 + scale / 2) / scale;
        if tenths < 10_000 {
            let (whole, fraction) = (tenths / 10, tenths % 10);
            return if fraction == 0 {
                format!("{whole}{suffix}")
            } else {
                format!("{whole}.{fraction}{suffix}")
            };
        }
        scale *= 1_000;
    }
    count.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_counts_distinguish_missing_from_zero_and_promote_units_on_rounding() {
        for (count, expected) in [
            (None, "—"),
            (Some(0), "0"),
            (Some(999), "999"),
            (Some(1_250), "1.3k"),
            (Some(999_950), "1m"),
            (Some(23_000_000), "23m"),
            (Some(i64::MAX), "9.2e"),
        ] {
            assert_eq!(compact_tokens(count), expected);
        }
    }

    #[test]
    fn all_metrics_keep_missing_output_and_fractional_cache_hits_distinct() {
        let totals = crate::report::summarize(&[json!({"usage":{
            "input_tokens":23_000_000, "cached_input_tokens":1,
        }})]);
        let face = Mode::All.face(Some(&totals), false, false);
        assert_eq!(face["text"], "Cache hit <0,1% · Вх 23m · Вых —");
        assert_eq!(face["icon"], false);
        assert_eq!(
            Mode::All.face(Some(&totals), true, true)["text"],
            "<0,1% · 23\u{202f}000\u{202f}000 · —"
        );
    }
}
