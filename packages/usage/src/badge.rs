use proteus_extension::ui::{select_owned, setting_row, stack};
use proteus_extension::{Host, Preferences, Result, Value, exact, json};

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
pub(super) enum Mode {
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
    pub(super) fn read(preferences: &Preferences) -> Self {
        if let Some(id) = preferences.get(DISPLAY).and_then(Value::as_str)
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

    pub(super) fn needs_usage(self) -> bool {
        !matches!(self, Self::Title | Self::Icon)
    }

    pub(super) fn face(self, preferences: &Preferences, totals: Option<&Totals>) -> Value {
        let token_format = || -> fn(Option<i64>) -> String {
            if enabled(preferences, LENGTH, LENGTHS) {
                exact
            } else {
                compact_tokens
            }
        };
        let count = |n| token_format()(Some(n));
        let cache = || {
            totals
                .and_then(Totals::cache_hit_percent)
                .map(|n| format!("{n}%"))
        };
        // None selects the ordinary title face; a missing count is not zero.
        let text = match self {
            Self::Title => None,
            Self::Icon => return json!({"type":"icon", "tone":"muted"}),
            Self::Cache => cache(),
            Self::Input => totals.and_then(|t| t.input).map(count),
            Self::Output => totals.and_then(|t| t.output).map(count),
            Self::All => totals
                .filter(|t| t.input.is_some() || t.output.is_some())
                .map(|t| {
                    let cache = cache().unwrap_or_else(|| "—".into());
                    let tokens = token_format();
                    let input = tokens(t.input);
                    let output = tokens(t.output);
                    if enabled(preferences, LABELS, LABEL_STYLES) {
                        format!("{cache} · {input} · {output}")
                    } else {
                        format!("Cache hit {cache} · Вх {input} · Вых {output}")
                    }
                }),
        };
        json!({"type":"text", "text":text.as_deref().unwrap_or("Объём"), "icon":text.is_none(), "tone":"muted"})
    }
}

fn enabled(preferences: &Preferences, key: &str, choices: [(&str, &str); 2]) -> bool {
    preferences.get(key).and_then(Value::as_str) == Some(choices[1].0)
}

fn choice(preferences: &Preferences, key: &str, label: &str, choices: [(&str, &str); 2]) -> Value {
    let (id, selected) = choices[usize::from(enabled(preferences, key, choices))];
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

pub fn settings(preferences: &Preferences) -> Value {
    stack(vec![
        Mode::read(preferences).select(),
        choice(preferences, LENGTH, "Длина чисел", LENGTHS),
        choice(preferences, LABELS, "Все показатели", LABEL_STYLES),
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
        let face = Mode::All.face(&Preferences::default(), Some(&totals));
        assert_eq!(face["text"], "Cache hit <0,1% · Вх 23m · Вых —");
        assert_eq!(face["icon"], false);
        let preferences = Preferences::from_values(
            [
                (LENGTH.into(), json!("exact")),
                (LABELS.into(), json!("bare")),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap();
        assert_eq!(
            Mode::All.face(&preferences, Some(&totals))["text"],
            "<0,1% · 23\u{202f}000\u{202f}000 · —"
        );
    }
}
