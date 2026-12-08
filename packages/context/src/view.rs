use proteus_extension::ui::{Node, cells, metric, note, row};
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
            row(vec![
                metric("Занято", exact(None)),
                metric("Лимит", exact(maximum)),
            ]),
            note("Недостаточно данных о размере окна контекста."),
        ];
    };
    let detail = if actual.is_some() {
        "По данным провайдера"
    } else {
        "Локальная оценка"
    };
    let used = used.max(0);
    let detail = match maximum {
        Some(maximum) => format!(
            "{:.1}% окна · {detail}",
            used as f64 / maximum as f64 * 100.
        ),
        None => detail.to_owned(),
    };
    let mut metrics = vec![
        metric("Занято", exact(Some(used))).with("detail", detail),
        metric(
            "Свободно",
            exact(maximum.map(|limit| (limit - used).max(0))),
        ),
        metric("Лимит", exact(maximum)),
    ];
    if let Some(trigger) = trigger {
        metrics.push(metric("Автокомпакт при", exact(Some(trigger))));
    }
    let segments = crate::window::segments(used, maximum, trigger, usage);
    let mut body = vec![row(metrics).with("gap", "medium")];
    if !segments.is_empty() {
        let grid = cells(segments);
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
        assert_eq!(body[0]["children"][0]["value"], "150");
        assert_eq!(body[0]["children"][1]["value"], "0");
        assert_eq!(body[1]["segments"][0]["cells"], 200);
        assert_eq!(body[1]["legend"], false);
        assert_eq!(body[1]["segments"][0]["label"], "занято");
        let legacy = render(&snapshot, false);
        assert!(legacy[1].get("legend").is_none());
        assert_eq!(legacy[1]["segments"], body[1]["segments"]);
        assert!(
            !body
                .iter()
                .any(|node| node.to_string().contains("not-in-context"))
        );
    }
}
