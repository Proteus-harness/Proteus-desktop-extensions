use std::borrow::Cow;

use proteus_extension::{Map, Value, ValueExt, tokens};

pub const COLUMNS: usize = 16;
const CELLS: usize = COLUMNS * 6;
const PALETTE: [&str; 6] = [
    "#6b9eff", "#5cc784", "#d8a21e", "#c08cf0", "#5cc0d8", "#ef8fb7",
];
const FREE: &str = "#2e2e2e";
const RESERVE: &str = "#54383d";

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

fn allocate(
    values: impl ExactSizeIterator<Item = f64> + Clone,
    whole: f64,
    total: usize,
) -> Vec<usize> {
    if whole <= 0. {
        return vec![0; values.len()];
    }
    let mut counts = Vec::with_capacity(values.len());
    let mut remainders = Vec::with_capacity(values.len());
    let mut used = 0usize;
    for (index, value) in values.clone().enumerate() {
        let exact = value / whole * total as f64;
        let count = exact as usize;
        counts.push(count);
        remainders.push((index, exact - count as f64));
        used += count;
    }
    let missing = total.saturating_sub(used);
    if missing > 0 {
        if missing < remainders.len() {
            remainders.select_nth_unstable_by(missing, |(a_index, a), (b_index, b)| {
                b.total_cmp(a).then_with(|| a_index.cmp(b_index))
            });
        }
        for &(index, _) in remainders.iter().take(missing) {
            counts[index] += 1;
        }
    }
    let mut donors_ready = false;
    for (index, value) in values.enumerate() {
        if value > 0. && counts[index] == 0 {
            if !donors_ready {
                // Only initially multi-cell categories can donate. A recipient
                // gets exactly one cell, so it can never join this set.
                remainders.retain(|&(index, _)| counts[index] > 1);
                donors_ready = true;
            }
            let Some(&(donor, _)) = remainders
                .iter()
                .max_by_key(|&&(index, _)| (counts[index], std::cmp::Reverse(index)))
            else {
                break;
            };
            if counts[donor] <= 1 {
                break;
            }
            counts[donor] -= 1;
            counts[index] = 1;
        }
    }
    counts
}

pub fn segments(
    used: i64,
    maximum: Option<i64>,
    trigger: Option<i64>,
    usage: &Value,
) -> Vec<Value> {
    let used = used.max(0) as f64;
    let maximum = maximum.map(|limit| limit as f64);
    let mut parts: Vec<(Cow<'static, str>, &str, f64, bool)> = Vec::new();
    if used > 0. {
        let categories =
            usage.list("categories").iter().filter_map(|item| {
                let tokens = item.f64("tokens")?;
                let name = item.str("name");
                (tokens > 0. && !name.is_empty() && !name.starts_with("provider_cache"))
                    .then_some((name, tokens, item.str("source") != "provider"))
            });
        let mut total = 0.;
        for (index, (name, tokens, estimated)) in categories.enumerate() {
            total += tokens;
            let (label, color) = category(name)
                .map(|(label, color)| (Cow::Borrowed(label), color))
                .unwrap_or_else(|| {
                    (
                        Cow::Owned(name.replace('_', " ")),
                        PALETTE[index % PALETTE.len()],
                    )
                });
            parts.push((label, color, tokens, estimated));
        }
        if parts.is_empty() {
            parts.push(("занято".into(), PALETTE[0], used, false));
        } else {
            let rescaled = used != total;
            for (_, _, value, estimated) in &mut parts {
                *value = used * (*value / total);
                *estimated |= rescaled;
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
                parts.push((label.into(), color, value, false));
            }
        }
    }
    let values = parts.iter().map(|part| part.2);
    let whole: f64 = values.clone().sum();
    let basis = maximum.unwrap_or(whole).max(1.);
    let counts = allocate(values, whole, CELLS);
    parts
        .into_iter()
        .zip(counts)
        .map(|((label, color, value, estimated), count)| {
            let prefix = if estimated { "≈ " } else { "" };
            let amount = tokens(Some(value.round()));
            let amount = if estimated {
                format!("{prefix}{amount}")
            } else {
                amount
            };
            Value::Object(Map::from_iter([
                ("label".into(), label.into_owned().into()),
                ("cells".into(), count.into()),
                ("color".into(), color.into()),
                ("value".into(), amount.into()),
                (
                    "detail".into(),
                    format!("{prefix}{:.1}%", percent_of(value, basis)).into(),
                ),
            ]))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn category_provenance_and_rescaling_do_not_look_like_provider_counts() {
        let usage = json!({"categories":[
            {"name":"messages","tokens":40,"source":"estimated"},
            {"name":"tool_schemas","tokens":50,"source":"provider"},
            {"name":"files","tokens":10},
            {"name":"provider_cache_read","tokens":500,"source":"provider"}
        ]});

        let matching = segments(100, Some(200), None, &usage);
        assert_eq!(matching[0]["value"], "≈ 40");
        assert_eq!(matching[0]["detail"], "≈ 20.0%");
        assert_eq!(matching[1]["value"], "50");
        assert_eq!(matching[1]["detail"], "25.0%");
        assert_eq!(matching[2]["value"], "≈ 10");
        assert_eq!(matching[3]["label"], "свободно");
        assert_eq!(matching[3]["value"], "100");

        let rescaled = segments(80, Some(100), None, &usage);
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
        let generic = segments(80, None, None, &Value::Null);
        assert_eq!(generic[0]["value"], "80");
    }

    #[test]
    fn donations_respect_ties_and_stop_when_no_category_can_spare_a_cell() {
        // The two large categories start at 3 cells each. Give the first
        // tiny categories one cell each, preferring the lower tied donor.
        let values = [100., 1., 100., 1., 1., 1., 1.];
        assert_eq!(allocate(values.into_iter(), 205., 6), [1, 1, 1, 1, 1, 1, 0]);
        assert_eq!(allocate([100., 100., 1.].into_iter(), 201., 6), [2, 3, 1]);
    }

    #[test]
    fn small_nonzero_categories_keep_cells_and_cache_is_not_counted() {
        let usage = json!({"categories":[
            {"name":"messages","tokens":99999}, {"name":"tiny","tokens":1},
            {"name":"provider_cache_read","tokens":50000}
        ]});
        let map = segments(100_000, Some(200_000), Some(180_000), &usage);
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
