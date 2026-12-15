use proteus_extension::ui::{select_owned, setting_row, stack};
use proteus_extension::{Host, Preferences, Result, Value, exact, json};

use crate::report::Totals;

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Title,
    Icon,
    Cache,
    Input,
    Output,
    All,
}

// A setting owns the wire key, the options offered to the user, and
// their typed meanings. The first row is both the fallback and reset choice.
type Choice<T> = (&'static str, &'static str, T);

struct Setting<T: 'static> {
    key: &'static str,
    row: &'static str,
    title: &'static str,
    choices: &'static [Choice<T>],
}

const DISPLAY: Setting<Mode> = Setting {
    key: "badge_display",
    row: "badge-display",
    title: "В строке чата",
    choices: &[
        ("title", "Иконка и название", Mode::Title),
        ("icon", "Только иконка", Mode::Icon),
        ("cache", "Cache hit", Mode::Cache),
        ("input", "Вход", Mode::Input),
        ("output", "Выход", Mode::Output),
        ("all", "Все показатели", Mode::All),
    ],
};
const LENGTH: Setting<fn(Option<i64>) -> String> = Setting {
    key: "badge_length",
    row: "badge_length",
    title: "Длина чисел",
    choices: &[
        ("compact", "Короткие (23m)", compact_tokens),
        ("exact", "Точные (23 000 000)", exact),
    ],
};
const LABELS: Setting<bool> = Setting {
    key: "badge_labels",
    row: "badge_labels",
    title: "Все показатели",
    choices: &[
        ("named", "С подписями", false),
        ("bare", "Только числа", true),
    ],
};

impl<T: Copy> Setting<T> {
    fn index(&self, value: &Value) -> Option<usize> {
        let id = value.as_str()?;
        self.choices.iter().position(|&(key, _, _)| key == id)
    }

    fn selected(&self, preferences: &Preferences) -> Choice<T> {
        let index = preferences
            .get(self.key)
            .and_then(|value| self.index(value))
            .unwrap_or(0);
        self.choices[index]
    }

    fn row(&self, preferences: &Preferences) -> Value {
        let (value, label, _) = self.selected(preferences);
        let options = self
            .choices
            .iter()
            .map(|&(id, label, _)| (json!(id), label.into()));
        setting_row(
            self.row,
            self.title,
            select_owned(self.key, label, options, &json!(value), self.key),
        )
    }

    fn action(&self, key: &str, value: &Value) -> Option<usize> {
        if key == self.key {
            self.index(value)
        } else {
            None
        }
    }
}

fn choice(action: &str, value: &Value) -> Option<usize> {
    DISPLAY
        .action(action, value)
        .or_else(|| LENGTH.action(action, value))
        .or_else(|| LABELS.action(action, value))
}

impl Mode {
    pub(super) fn read(preferences: &Preferences) -> Self {
        DISPLAY.selected(preferences).2
    }

    pub(super) fn needs_usage(self) -> bool {
        !matches!(self, Self::Title | Self::Icon)
    }

    pub(super) fn face(self, preferences: &Preferences, totals: &Totals) -> Value {
        let token_format = || LENGTH.selected(preferences).2;
        let count = |n| token_format()(Some(n));
        let cache = || totals.cache_hit_percent().map(|n| format!("{n}%"));
        // None selects the ordinary title face; a missing count is not zero.
        let text = match self {
            Self::Title => None,
            Self::Icon => return json!({"type":"icon", "tone":"muted"}),
            Self::Cache => cache(),
            Self::Input => totals.input.map(count),
            Self::Output => totals.output.map(count),
            Self::All if totals.input.is_none() && totals.output.is_none() => None,
            Self::All => {
                let cache = cache().unwrap_or_else(|| "—".into());
                let tokens = token_format();
                let input = tokens(totals.input);
                let output = tokens(totals.output);
                Some(if LABELS.selected(preferences).2 {
                    format!("{cache} · {input} · {output}")
                } else {
                    format!("Cache hit {cache} · Вх {input} · Вых {output}")
                })
            }
        };
        json!({"type":"text", "text":text.as_deref().unwrap_or("Объём"), "icon":text.is_none(), "tone":"muted"})
    }
}

pub fn settings(preferences: &Preferences) -> Value {
    stack(vec![
        DISPLAY.row(preferences),
        LENGTH.row(preferences),
        LABELS.row(preferences),
    ])
}

pub fn save(host: &mut Host, action: &str, value: &Value) -> Result {
    if let Some(index) = choice(action, value) {
        host.set_visual_preference(action, (index != 0).then(|| value.clone()))?;
    }
    Ok(())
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
    fn only_offered_choices_are_writable_and_the_first_resets() {
        let page = settings(&Preferences::default());
        for row in page["children"].as_array().unwrap() {
            let control = &row["control"];
            let action = control["action"].as_str().unwrap();
            for (index, option) in control["options"].as_array().unwrap().iter().enumerate() {
                assert_eq!(choice(action, &option["value"]), Some(index));
                assert_eq!(option["selected"], index == 0);
            }
            for unknown in [json!(""), json!(false), Value::Null] {
                assert_eq!(choice(action, &unknown), None);
            }
        }
    }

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
        let face = Mode::All.face(&Preferences::default(), &totals);
        assert_eq!(face["text"], "Cache hit <0,1% · Вх 23m · Вых —");
        assert_eq!(face["icon"], false);
        let preferences = Preferences::from_values(
            [
                (LENGTH.key.into(), json!("exact")),
                (LABELS.key.into(), json!("bare")),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap();
        assert_eq!(
            Mode::All.face(&preferences, &totals)["text"],
            "<0,1% · 23\u{202f}000\u{202f}000 · —"
        );
    }
}
