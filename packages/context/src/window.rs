#[cfg(test)]
use crate::context_map::{CELLS, Part, allocate};
use crate::context_map::{COLUMNS, chart};
use proteus_extension::ui::{Node, cells};
use proteus_extension::{Map, Value, ValueExt, tokens};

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

/// Build the complete optional grid; allocation and display share its dimensions.
pub(super) fn grid(
    occupancy: Occupancy,
    maximum: Option<i64>,
    trigger: Option<i64>,
    categories: Vec<Value>,
    can_hide_legend: bool,
) -> Option<Value> {
    let categories = categories.into_iter().filter_map(|mut item| {
        let tokens = item.f64("tokens")?;
        let Value::String(name) = item.get_mut("name")?.take() else {
            return None;
        };
        Some((name, tokens, item.str("source") != "provider"))
    });
    let (parts, basis) = chart(
        occupancy.tokens(),
        occupancy.estimated(),
        maximum,
        trigger,
        categories,
    )?;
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
