use proteus_extension::ui::{Node, cells, note, text};
use proteus_extension::{Value, ValueExt, exact};

pub fn render(snapshot: &Value, can_hide_legend: bool) -> Vec<Value> {
    let usage = snapshot.at("latest_usage");
    let actual = usage.at("actual").i64("input_tokens");
    let used = actual
        .or_else(|| usage.i64("estimated_input_tokens"))
        .or_else(|| snapshot.at("history").i64("estimated_tokens"));
    let maximum = usage.i64("max_input_tokens").filter(|limit| *limit > 0);
    let trigger = usage
        .i64("compaction_trigger_tokens")
        .filter(|limit| *limit > 0);
    let Some(used) = used else {
        return vec![
            text(format!("Занято — / {}", exact(maximum))),
            note("Недостаточно данных о размере окна контекста."),
        ];
    };
    let used = used.max(0);
    let headline = match maximum {
        Some(maximum) => format!(
            "Занято {} / {} · {:.1}%",
            exact(Some(used)),
            exact(Some(maximum)),
            used as f64 / maximum as f64 * 100.
        ),
        None => format!("Занято {}", exact(Some(used))),
    };
    let footer = [
        maximum.map(|limit| format!("Свободно {}", exact(Some((limit - used).max(0))))),
        trigger.map(|limit| format!("Автокомпакт {}", exact(Some(limit)))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    let segments = crate::window::segments(used, maximum, trigger, usage);
    let mut body = vec![text(headline)];
    if !footer.is_empty() {
        body.push(note(footer));
    }
    if actual.is_none() {
        body.push(note("Локальная оценка"));
    }
    if !segments.is_empty() {
        let grid = cells(segments).with("columns", crate::window::COLUMNS);
        body.push(if can_hide_legend {
            grid.with("legend", false)
        } else {
            grid
        });
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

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
}
