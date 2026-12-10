use proteus_extension::ui::{Node, muted, row, select_owned};
use proteus_extension::{Host, Result, Value, json};

use crate::report::Totals;

pub const DISPLAY: &str = "badge_display";
pub const PREFERENCES: &str = "preferences.visual.v1";

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub enum Mode {
    #[default]
    Title,
    Cache,
    Input,
    Output,
    All,
}

const MODES: [(Mode, &str, &str); 5] = [
    (Mode::Title, "title", "Иконка и название"),
    (Mode::Cache, "cache", "Кэш-хит"),
    (Mode::Input, "input", "Вход"),
    (Mode::Output, "output", "Выход"),
    (Mode::All, "all", "Все показатели"),
];

impl Mode {
    pub fn read(host: &Host) -> Self {
        if host.has_feature(PREFERENCES)
            && let Some(id) = host.preferences().get(DISPLAY).and_then(Value::as_str)
            && let Some(&(mode, _, _)) = MODES.iter().find(|(_, option, _)| *option == id)
        {
            return mode;
        }
        Self::default()
    }

    pub fn select(self) -> Value {
        let (_, id, label) = MODES
            .into_iter()
            .find(|(mode, _, _)| *mode == self)
            .unwrap_or(MODES[0]);
        row(vec![
            muted("В строке чата"),
            select_owned(
                DISPLAY,
                label,
                MODES.map(|(_, id, label)| (json!(id), label.to_owned())),
                &json!(id),
                DISPLAY,
            ),
        ])
        .with("gap", "small")
    }

    pub fn save(host: &mut Host, value: &Value) -> Result {
        if host.has_feature(PREFERENCES)
            && let Some(id) = value.as_str()
            && let Some(&(mode, _, _)) = MODES.iter().find(|(_, option, _)| *option == id)
        {
            host.set_visual_preference(DISPLAY, (mode != Self::Title).then(|| json!(id)))?;
        }
        Ok(())
    }

    pub fn face(self, totals: Option<&Totals>) -> Value {
        let cache = || {
            totals
                .and_then(Totals::cache_hit_rate)
                .map_or_else(|| "—".into(), |rate| rate.replace(' ', ""))
        };
        let input = || compact_tokens(totals.and_then(|totals| totals.input));
        let output = || compact_tokens(totals.and_then(|totals| totals.output));
        let text = match self {
            Self::Title => "Объём".into(),
            Self::Cache => cache(),
            Self::Input => input(),
            Self::Output => output(),
            Self::All => format!("Кэш {} · Вх {} · Вых {}", cache(), input(), output()),
        };
        json!({"type":"text", "text":text, "icon":self == Self::Title, "tone":"muted"})
    }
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
        let face = Mode::All.face(Some(&totals));
        assert_eq!(face["text"], "Кэш <0,1% · Вх 23m · Вых —");
        assert_eq!(face["icon"], false);
    }
}
