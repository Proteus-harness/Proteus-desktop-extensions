use std::{borrow::Cow, cmp::Reverse, collections::BinaryHeap};

use proteus_extension::ui::{Node, cells};
use proteus_extension::{Map, Value, ValueExt, tokens};

const COLUMNS: u8 = 16;
const CELLS: u8 = COLUMNS * 6;
const PALETTE: [&str; 6] = [
    "#6b9eff", "#5cc784", "#d8a21e", "#c08cf0", "#5cc0d8", "#ef8fb7",
];
const FREE: &str = "#2e2e2e";
const RESERVE: &str = "#54383d";

/// Token count and its origin travel together from the session report to the UI.
#[derive(Clone, Copy)]
pub(super) enum Occupancy {
    Measured(i64),
    Estimated(i64),
}

impl Occupancy {
    pub(super) fn read(usage: &Value) -> Option<Self> {
        usage
            .at("actual")
            .i64("input_tokens")
            .map(Self::Measured)
            .or_else(|| usage.i64("estimated_input_tokens").map(Self::Estimated))
    }

    pub(super) fn tokens(self) -> i64 {
        match self {
            Self::Measured(n) | Self::Estimated(n) => n.max(0),
        }
    }

    pub(super) fn estimated(self) -> bool {
        matches!(self, Self::Estimated(_))
    }
}

// Fill can exceed the window limit; only a bounded visual primitive clamps it.
pub fn percent_of(tokens: f64, limit: f64) -> f64 {
    tokens / limit * 100.
}

fn category(name: &str) -> Option<(&'static str, &'static str)> {
    Some(match name {
        "instructions" => ("инструкции", "#6b9eff"),
        "messages" => ("история сообщений", "#5cc784"),
        "context" => ("эфемерный контекст", "#c08cf0"),
        "tool_calls" => ("вызовы инструментов", "#e0975c"),
        "tool_results" => ("результаты инструментов", "#d8a21e"),
        "tool_schemas" => ("схемы инструментов", "#5cc0d8"),
        "files" => ("файлы", "#7fd4b2"),
        "patches" => ("патчи", "#ef8fb7"),
        _ => return None,
    })
}

// A segment cannot occupy more cells than the whole grid. Store its count
// next to the estimate flag rather than keeping a second vector in sync.
#[derive(Default)]
struct Part {
    label: Cow<'static, str>,
    color: &'static str,
    value: f64,
    estimated: bool,
    cells: u8,
}

fn allocate(parts: &mut [Part], total: u8) -> f64 {
    // When capacity is unknown, labels fall back to this measured total.
    let whole: f64 = parts.iter().map(|part| part.value).sum();
    if whole <= 0. {
        return whole;
    }
    let mut remainders = Vec::with_capacity(parts.len());
    let mut used = 0usize;
    for (index, part) in parts.iter_mut().enumerate() {
        let exact = part.value / whole * total as f64;
        part.cells = exact as u8;
        remainders.push((index, exact - part.cells as f64));
        used += usize::from(part.cells);
    }
    let missing = usize::from(total).saturating_sub(used);
    if missing > 0 {
        if missing < remainders.len() {
            remainders.select_nth_unstable_by(missing, |(a_index, a), (b_index, b)| {
                b.total_cmp(a).then_with(|| a_index.cmp(b_index))
            });
        }
        for &(index, _) in remainders.iter().take(missing) {
            parts[index].cells += 1;
        }
    }
    // Only initially multi-cell categories can donate. A recipient
    // gets one cell, so it can never join this set. Build the queue only
    // when a positive category would otherwise be invisible.
    if let Some(first) = parts
        .iter()
        .position(|part| part.value > 0. && part.cells == 0)
    {
        let mut donors: BinaryHeap<_> = remainders
            .into_iter()
            .filter_map(|(index, _)| {
                let cells = parts[index].cells;
                (cells > 1).then_some((cells, Reverse(index)))
            })
            .collect();
        for index in first..parts.len() {
            if parts[index].value <= 0. || parts[index].cells != 0 {
                continue;
            }
            let Some(mut donor) = donors.peek_mut() else {
                break;
            };
            if donor.0 <= 1 {
                break;
            }
            let (_, Reverse(source)) = *donor;
            donor.0 -= 1;
            parts[source].cells = donor.0;
            parts[index].cells = 1;
        }
    }
    whole
}

/// Build the complete optional grid; allocation and display share its dimensions.
pub(super) fn grid(
    occupancy: Occupancy,
    maximum: Option<i64>,
    trigger: Option<i64>,
    categories: Vec<Value>,
    can_hide_legend: bool,
) -> Option<Value> {
    let used = occupancy.tokens() as f64;
    let maximum = maximum.map(|limit| limit as f64);
    let mut parts = Vec::new();
    let part = |label, color, value, estimated| Part {
        label,
        color,
        value,
        estimated,
        cells: 0,
    };
    if used > 0. {
        // Release each input row before building the widget tree. Unknown
        // labels without separators can become the displayed text directly.
        let categories =
            categories.into_iter().filter_map(|mut item| {
                let tokens = item.f64("tokens")?;
                let Value::String(name) = item.get_mut("name")?.take() else {
                    return None;
                };
                (tokens > 0. && !name.is_empty() && !name.starts_with("provider_cache"))
                    .then_some((name, tokens, item.str("source") != "provider"))
            });
        let mut total = 0.;
        for (index, (name, tokens, estimated)) in categories.enumerate() {
            total += tokens;
            let (label, color) = match category(&name) {
                Some((label, color)) => (Cow::Borrowed(label), color),
                None => {
                    let label = if name.contains('_') {
                        name.replace('_', " ")
                    } else {
                        name
                    };
                    (Cow::Owned(label), PALETTE[index % PALETTE.len()])
                }
            };
            parts.push(part(label, color, tokens, estimated));
        }
        if parts.is_empty() {
            let estimated = occupancy.estimated();
            parts.push(part("занято".into(), PALETTE[0], used, estimated));
        } else {
            let rescaled = used != total;
            for part in &mut parts {
                part.value = used * (part.value / total);
                part.estimated |= rescaled;
            }
        }
    }
    if let Some(maximum) = maximum {
        let reserve = trigger
            .map(|trigger| trigger as f64)
            .filter(|trigger| *trigger > 0. && *trigger < maximum)
            .map(|trigger| maximum - trigger)
            .unwrap_or(0.)
            .min((maximum - used).max(0.));
        let free = (maximum - used - reserve).max(0.);
        // The summary already calls the full headroom «Свободно».
        let free_label = if reserve > 0. {
            "до автокомпакта"
        } else {
            "свободно"
        };
        for (label, color, value) in [
            (free_label, FREE, free),
            ("резерв автокомпакта", RESERVE, reserve),
        ] {
            if value > 0. {
                parts.push(part(label.into(), color, value, false));
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    let whole = allocate(&mut parts, CELLS);
    let basis = maximum.unwrap_or(whole).max(1.);
    let segments = parts
        .into_iter()
        .map(|part| {
            let prefix = if part.estimated { "≈ " } else { "" };
            let amount = tokens(Some(part.value.round()));
            let amount = if part.estimated {
                format!("{prefix}{amount}")
            } else {
                amount
            };
            Value::Object(Map::from_iter([
                ("label".into(), part.label.into_owned().into()),
                ("cells".into(), part.cells.into()),
                ("color".into(), part.color.into()),
                ("value".into(), amount.into()),
                (
                    "detail".into(),
                    format!("{prefix}{:.1}%", percent_of(part.value, basis)).into(),
                ),
            ]))
        })
        .collect();
    let grid = cells(segments).with("columns", COLUMNS);
    Some(if can_hide_legend {
        grid.with("legend", false)
    } else {
        grid
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn category_provenance_and_rescaling_do_not_look_like_provider_counts() {
        let categories = vec![
            json!({"name":"messages","tokens":40,"source":"estimated"}),
            json!({"name":"tool_schemas","tokens":50,"source":"provider"}),
            json!({"name":"files","tokens":10}),
            json!({"name":"provider_cache_read","tokens":500,"source":"provider"}),
        ];

        let matching = grid(
            Occupancy::Measured(100),
            Some(200),
            None,
            categories.clone(),
            false,
        )
        .unwrap();
        let matching = matching.list("segments");
        assert_eq!(matching[0]["value"], "≈ 40");
        assert_eq!(matching[0]["detail"], "≈ 20.0%");
        assert_eq!(matching[1]["value"], "50");
        assert_eq!(matching[1]["detail"], "25.0%");
        assert_eq!(matching[2]["value"], "≈ 10");
        assert_eq!(matching[3]["label"], "свободно");
        assert_eq!(matching[3]["value"], "100");

        let rescaled = grid(Occupancy::Measured(80), Some(100), None, categories, false).unwrap();
        let rescaled = rescaled.list("segments");
        assert_eq!(rescaled[1]["value"], "≈ 40");
        assert_eq!(rescaled[1]["detail"], "≈ 40.0%");
        assert_eq!(rescaled[3]["value"], "20");
        assert_eq!(
            rescaled
                .iter()
                .map(|part| part.i64("cells").unwrap())
                .sum::<i64>(),
            CELLS as i64
        );
        let generic = grid(Occupancy::Measured(80), None, None, Vec::new(), false).unwrap();
        let generic = generic.list("segments");
        assert_eq!(generic[0]["value"], "80");
    }

    #[test]
    fn donations_respect_ties_and_stop_when_no_category_can_spare_a_cell() {
        // The two large categories start at 3 cells each. Give the first
        // tiny categories one cell each, preferring the lower tied donor.
        fn six<const N: usize>(values: [f64; N]) -> ([u8; N], f64) {
            let mut parts = values.map(|value| Part {
                value,
                ..Part::default()
            });
            let sum = allocate(&mut parts, 6);
            (parts.map(|part| part.cells), sum)
        }
        assert_eq!(
            six([100., 1., 100., 1., 1., 1., 1.]),
            ([1, 1, 1, 1, 1, 1, 0], 205.)
        );
        assert_eq!(six([100., 100., 1.]), ([2, 3, 1], 201.));
    }

    #[test]
    fn small_nonzero_categories_keep_cells_and_cache_is_not_counted() {
        let categories = vec![
            json!({"name":"messages","tokens":99999}),
            json!({"name":"tiny","tokens":1}),
            json!({"name":"provider_cache_read","tokens":50000}),
        ];
        let map = grid(
            Occupancy::Measured(100_000),
            Some(200_000),
            Some(180_000),
            categories,
            false,
        )
        .unwrap();
        let map = map.list("segments");
        assert_eq!(
            map.iter().map(|part| part.str("label")).collect::<Vec<_>>(),
            [
                "история сообщений",
                "tiny",
                "до автокомпакта",
                "резерв автокомпакта"
            ]
        );
        assert_eq!(map[1]["cells"], 1);
        assert_eq!(map[3]["detail"], "10.0%");
        assert_eq!(
            map.iter()
                .map(|part| part.i64("cells").unwrap())
                .sum::<i64>(),
            CELLS as i64
        );
    }
}
