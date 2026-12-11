use proteus_extension::ui::{Node, note, stack, text};
use proteus_extension::{Value, ValueExt, exact};

use crate::window::Occupancy;

/// Only the data used by this surface survives the backend read.
pub(super) struct Report {
    maximum: Option<i64>,
    reading: Reading,
}

enum Reading {
    Unavailable {
        history_estimate: Option<i64>,
    },
    Window {
        occupancy: Occupancy,
        trigger: Option<i64>,
        categories: Vec<Value>,
    },
}

impl Report {
    pub(super) fn read(mut snapshot: Value) -> Self {
        let mut usage = snapshot
            .get_mut("latest_usage")
            .map(Value::take)
            .unwrap_or_default();
        let maximum = usage.i64("max_input_tokens").filter(|limit| *limit > 0);
        let reading = match Occupancy::read(&usage) {
            Some(occupancy) => Reading::Window {
                occupancy,
                trigger: usage
                    .i64("compaction_trigger_tokens")
                    .filter(|limit| *limit > 0),
                categories: match usage.get_mut("categories") {
                    Some(Value::Array(rows)) if occupancy.tokens() > 0 => std::mem::take(rows),
                    _ => Vec::new(),
                },
            },
            None => Reading::Unavailable {
                history_estimate: snapshot
                    .at("history")
                    .i64("estimated_tokens")
                    .filter(|n| *n >= 0),
            },
        };
        Self { maximum, reading }
    }

    pub(super) fn has_window_reading(&self) -> bool {
        matches!(self.reading, Reading::Window { .. })
    }

    pub(super) fn root(self, can_hide_legend: bool) -> Value {
        stack(rows(self, can_hide_legend)).with("gap", "medium")
    }
}

fn rows(report: Report, can_hide_legend: bool) -> Vec<Value> {
    let Report { maximum, reading } = report;
    let (occupancy, trigger, categories) = match reading {
        Reading::Window {
            occupancy,
            trigger,
            categories,
        } => (occupancy, trigger, categories),
        Reading::Unavailable { history_estimate } => {
            let mut body = vec![
                text(format!("Занято — / {}", exact(maximum))),
                note("Нет данных о расходе окна контекста."),
            ];
            // History is a separate estimate, not a sample of the model's input.
            if let Some(history) = history_estimate {
                body.push(note(format!(
                    "Оценка истории чата: {} токенов.",
                    exact(Some(history))
                )));
            }
            return body;
        }
    };
    let used = occupancy.tokens();
    let headline = match maximum {
        Some(maximum) => format!(
            "Занято {} / {} · {:.1}%",
            exact(Some(used)),
            exact(Some(maximum)),
            crate::window::percent_of(used as f64, maximum as f64)
        ),
        None => format!("Занято {}", exact(Some(used))),
    };
    let free = maximum.map(|limit| (limit - used).max(0));
    let grid = crate::window::grid(occupancy, maximum, trigger, &categories, can_hide_legend);
    let mut body = vec![text(headline)];
    if maximum.is_none() {
        body.push(note(if grid.is_none() {
            "Размер окна контекста неизвестен."
        } else {
            "Размер окна контекста неизвестен. Карта показывает только занятые токены."
        }));
    }
    if free.is_some() || trigger.is_some() {
        body.push(note(std::fmt::from_fn(|formatter| {
            if let Some(free) = free {
                write!(formatter, "Свободно {}", exact(Some(free)))?;
            }
            if let Some(trigger) = trigger {
                let separator = if free.is_some() { " · " } else { "" };
                write!(formatter, "{separator}Автокомпакт {}", exact(Some(trigger)))?;
            }
            Ok(())
        })));
    }
    if occupancy.estimated() {
        body.push(note("Локальная оценка"));
    }
    body.extend(grid);
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    fn render(snapshot: &Value, can_hide_legend: bool) -> Vec<Value> {
        rows(Report::read(snapshot.clone()), can_hide_legend)
    }

    #[test]
    fn measured_projection_moves_categories_and_preserves_history_only_zero() {
        let mut source = json!({"latest_usage":{"actual":{"input_tokens":5},
            "categories":[{"name":"messages","tokens":5}]},"history":{"estimated_tokens":8}});
        let pointer = source["latest_usage"]["categories"]
            .as_array()
            .unwrap()
            .as_ptr();
        let Reading::Window { categories, .. } = Report::read(source.take()).reading else {
            panic!("missing measured reading")
        };
        assert_eq!(categories.as_ptr(), pointer);
        let zero = json!({"latest_usage":{"actual":{"input_tokens":0},
            "categories":[{"name":"messages","tokens":5}]}});
        assert!(matches!(Report::read(zero).reading,
            Reading::Window { categories, .. } if categories.is_empty()));
        assert!(matches!(
            Report::read(json!({"history":{"estimated_tokens":0}})).reading,
            Reading::Unavailable {
                history_estimate: Some(0)
            }
        ));
    }

    #[test]
    fn renders_window_usage_without_session_details() {
        let snapshot = json!({
            "history": {"estimated_tokens": 10},
            "tools": {"names": ["not-in-context"]},
            "latest_usage": {"actual": {"input_tokens": 150, "cached_input_tokens": 30},
                "max_input_tokens": 100, "compaction_trigger_tokens": 80}
        });
        let body = render(&snapshot, true);
        assert_eq!(body[0]["text"], "Занято 150 / 100 · 150.0%");
        let (badge_percent, ring) =
            crate::usage_face(&proteus_extension::Host::default(), 150., 100., Some(80.));
        assert_eq!(badge_percent, 150.);
        assert_eq!(ring["percent"], 100.);
        assert_eq!(ring["tone"], "danger");
        assert_eq!(body[1]["text"], "Свободно 0 · Автокомпакт 80");
        assert_eq!(body[2]["segments"][0]["cells"], 96);
        assert_eq!(body[2]["columns"], 16);
        assert_eq!(body[2]["legend"], false);
        assert_eq!(body[2]["segments"][0]["label"], "занято");
        let legacy = render(&snapshot, false);
        assert!(legacy[2].get("legend").is_none());
        assert_eq!(legacy[2]["segments"], body[2]["segments"]);
        assert!(
            !body
                .iter()
                .any(|node| node.to_string().contains("not-in-context"))
        );
    }

    #[test]
    fn unknown_window_does_not_make_the_usage_map_look_like_a_full_window() {
        let mut snapshot = json!({
            "latest_usage": {
                "estimated_input_tokens": 24,
                "max_input_tokens": null,
                "categories": [{"name":"messages","tokens":24}]
            }
        });
        let body = render(&snapshot, true);
        assert_eq!(body[0]["text"], "Занято 24");
        assert_eq!(
            body[1]["text"],
            "Размер окна контекста неизвестен. Карта показывает только занятые токены."
        );
        assert_eq!(body[3]["segments"][0]["cells"], 96);

        snapshot["latest_usage"]["max_input_tokens"] = json!(100);
        let body = render(&snapshot, true);
        assert_eq!(body[0]["text"], "Занято 24 / 100 · 24.0%");
        assert_eq!(body[1]["text"], "Свободно 76");

        snapshot["latest_usage"]["max_input_tokens"] = Value::Null;
        snapshot["latest_usage"]["estimated_input_tokens"] = json!(0);
        let body = render(&snapshot, false);
        assert_eq!(body[0]["text"], "Занято 0");
        assert_eq!(body[1]["text"], "Размер окна контекста неизвестен.");
        assert_eq!(body.len(), 3);
    }

    #[test]
    fn labels_total_headroom_and_distance_to_compaction_separately() {
        let mut snapshot = json!({
            "latest_usage": {"actual": {"input_tokens": 20},
                "max_input_tokens": 100, "compaction_trigger_tokens": 80}
        });
        let body = render(&snapshot, true);
        assert_eq!(body[1]["text"], "Свободно 80 · Автокомпакт 80");
        let segments = &body[2]["segments"];
        assert_eq!(segments[1]["label"], "до автокомпакта");
        assert_eq!(segments[1]["value"], "60");
        assert_eq!(segments[2]["label"], "резерв автокомпакта");
        assert_eq!(segments[2]["value"], "20");

        snapshot["latest_usage"]["compaction_trigger_tokens"] = Value::Null;
        let body = render(&snapshot, false);
        assert_eq!(body[1]["text"], "Свободно 80");
        assert_eq!(body[2]["segments"][1]["label"], "свободно");
        assert_eq!(body[2]["segments"][1]["value"], "80");
    }

    #[test]
    fn history_alone_is_not_a_measurement_of_the_context_window() {
        let mut snapshot = json!({
            "history": {"messages": 2, "user_messages": 1, "assistant_messages": 1,
                "system_messages": 0, "tool_results": 0, "estimated_tokens": 240},
            "latest_usage": null,
            "diagnostics": ["token usage telemetry unavailable"]
        });
        let body = render(&snapshot, true);
        assert_eq!(body[0]["text"], "Занято — / —");
        assert_eq!(body[2]["text"], "Оценка истории чата: 240 токенов.");
        assert_eq!(body.len(), 3);
        assert!(!body.iter().any(|node| node["type"] == "cells"));

        snapshot["history"]["estimated_tokens"] = json!(0);
        let body = render(&snapshot, false);
        assert_eq!(body[0]["text"], "Занято — / —");
        assert_eq!(body[2]["text"], "Оценка истории чата: 0 токенов.");
        assert!(!body.iter().any(|node| node["type"] == "cells"));
    }

    #[test]
    fn generic_occupied_segment_keeps_the_same_source_as_the_caption() {
        let mut snapshot = json!({"latest_usage": {
            "estimated_input_tokens": 30, "max_input_tokens": 100,
            "categories": [{"name":"provider_cache_read","tokens":900}]
        }});
        for (actual, value, detail, cells, estimated) in [
            (Value::Null, "≈ 30", "≈ 30.0%", 29, true),
            (json!({"input_tokens":30}), "30", "30.0%", 29, false),
        ] {
            snapshot["latest_usage"]["actual"] = actual;
            let body = render(&snapshot, true);
            let grid = body.iter().find(|node| node["type"] == "cells").unwrap();
            let occupied = &grid["segments"][0];
            assert_eq!(occupied["label"], "занято");
            assert_eq!(occupied["value"], value);
            assert_eq!(occupied["detail"], detail);
            assert_eq!(occupied["cells"], cells);
            assert_eq!(
                body.iter().any(|node| node["text"] == "Локальная оценка"),
                estimated
            );
        }
    }

    #[test]
    fn actual_or_estimated_input_usage_keeps_its_own_occupancy() {
        let mut snapshot = json!({
            "history": {"estimated_tokens": 240},
            "latest_usage": {"estimated_input_tokens": 30, "max_input_tokens": 100}
        });
        let estimated = render(&snapshot, true);
        assert_eq!(estimated[0]["text"], "Занято 30 / 100 · 30.0%");
        assert_eq!(estimated[2]["text"], "Локальная оценка");
        assert_eq!(estimated[3]["type"], "cells");

        snapshot["latest_usage"]["actual"] = json!({"input_tokens": 0});
        let measured_zero = render(&snapshot, true);
        assert_eq!(measured_zero[0]["text"], "Занято 0 / 100 · 0.0%");
        assert_eq!(measured_zero[2]["type"], "cells");
    }
}
