//! The context chart, shared by Desktop and the Android client. No UI or
//! protocol types: each client supplies the categories from one measurement.
use std::{borrow::Cow, cmp::Reverse, collections::BinaryHeap};

pub(crate) const COLUMNS: u8 = 16;
pub(crate) const CELLS: u8 = COLUMNS * 6;
const PALETTE: [&str; 6] = [
    "#6b9eff", "#5cc784", "#d8a21e", "#c08cf0", "#5cc0d8", "#ef8fb7",
];
const FREE: &str = "#2e2e2e";
const RESERVE: &str = "#54383d";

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
pub(crate) struct Part {
    pub label: Cow<'static, str>,
    pub color: &'static str,
    pub value: f64,
    pub estimated: bool,
    pub cells: u8,
}

pub(crate) fn allocate(parts: &mut [Part], total: u8) -> f64 {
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

/// Categories are (source key, tokens, estimated). The returned basis is
/// the window limit, or the occupied count for a model with no known limit.
pub(crate) fn chart(
    used: i64,
    estimated: bool,
    maximum: Option<i64>,
    trigger: Option<i64>,
    categories: impl Iterator<Item = (String, f64, bool)>,
) -> Option<(Vec<Part>, f64)> {
    let used = used.max(0) as f64;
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
        let categories = categories.filter(|(name, tokens, _)| {
            *tokens > 0. && !name.is_empty() && !name.starts_with("provider_cache")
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
    Some((parts, basis))
}
