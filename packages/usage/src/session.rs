use proteus_extension::ui::{Node, card, disclosure, kv, note, row, table};
use proteus_extension::{Value, ValueExt, exact};

pub fn details(snapshot: &Value) -> Value {
    let title = "Сводка сессии: история, инструменты, кэш и сжатие";
    if !snapshot.is_object() {
        return disclosure(
            "session-details",
            title,
            vec![note("Сводка сессии недоступна.")],
        );
    }
    let history = snapshot.at("history");
    let context = snapshot.at("latest_context");
    let tools = snapshot.at("tools");
    let summary = card(
        Some("История"),
        vec![kv(vec![
            ("Сообщений", exact(history.i64("messages"))),
            ("От меня", exact(history.i64("user_messages"))),
            ("От агента", exact(history.i64("assistant_messages"))),
            (
                "Результаты инструментов",
                exact(history.i64("tool_results")),
            ),
            (
                "Токены истории (оценка)",
                exact(history.i64("estimated_tokens")),
            ),
            ("Чанки последнего хода", exact(context.i64("chunks"))),
            (
                "Токены последнего хода (оценка)",
                exact(context.i64("token_estimate")),
            ),
        ])],
    );
    let mut tool_details = vec![kv(vec![
        ("Запущено", exact(tools.i64("requested"))),
        ("Завершено", exact(tools.i64("finished"))),
        ("С ошибкой", exact(tools.i64("failed"))),
    ])];
    let names: Vec<_> = tools
        .list("names")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if !names.is_empty() {
        tool_details.push(note(names.join(", ")));
    }
    let usage = snapshot.at("latest_usage");
    let actual = usage.at("actual");
    let input = actual.i64("input_tokens");
    let cached = actual.i64("cached_input_tokens");
    let hit = match (input, cached) {
        (Some(input), Some(cached)) if input > 0 && (0..=input).contains(&cached) => {
            format!("{:.0}%", cached as f64 / input as f64 * 100.)
        }
        _ => exact(None),
    };
    let cache = card(
        Some("Кэш провайдера · последний запрос"),
        vec![kv(vec![
            ("Вход", exact(input)),
            ("Из кэша", exact(cached)),
            (
                "Записано в кэш",
                exact(actual.i64("cache_creation_input_tokens")),
            ),
            ("Доля из кэша", hit),
        ])],
    );
    let mut body = vec![
        row(vec![summary, card(Some("Инструменты"), tool_details)]).with("gap", "medium"),
        row(vec![cache, compaction(snapshot.at("latest_compaction"))]).with("gap", "medium"),
    ];
    let categories: Vec<_> = usage
        .list("categories")
        .iter()
        .filter_map(|item| {
            let name = item.opt_str("name")?;
            let count = item.i64("tokens").filter(|count| *count > 0)?;
            (!name.starts_with("provider_cache") && !name.is_empty())
                .then(|| vec![category(name), exact(Some(count))])
        })
        .collect();
    if !categories.is_empty() {
        body.push(card(
            Some("Состав входа последнего запроса · оценка"),
            vec![table(&["Категория", "Токены"], categories)],
        ));
    }
    let diagnostics: Vec<_> = snapshot
        .list("diagnostics")
        .iter()
        .filter_map(|item| {
            item.as_str()
                .map(|message| note(message).with("tone", "warning"))
        })
        .collect();
    if !diagnostics.is_empty() {
        body.push(card(Some("Диагностика"), diagnostics));
    }
    disclosure("session-details", title, body)
}

fn compaction(latest: &Value) -> Value {
    if !latest.is_object() {
        return card(Some("Сжатие истории"), vec![note("Сжатий не было")]);
    }
    let report = latest.at("report");
    let change = |before, after| format!("{} → {}", exact(before), exact(after));
    let mut rows = vec![("Статус", latest.opt_str("status").unwrap_or("—").to_owned())];
    if let Some(present) = latest.at("summary_present").as_bool() {
        rows.push((
            "Сводка",
            if present {
                "сохранена"
            } else {
                "нет"
            }
            .to_owned(),
        ));
    }
    if report.is_object() {
        rows.push((
            "Сообщения",
            change(report.i64("input_messages"), report.i64("output_messages")),
        ));
        rows.push((
            "Токены (оценка)",
            change(
                report.i64("original_token_estimate"),
                report.i64("output_token_estimate"),
            ),
        ));
    }
    card(Some("Сжатие истории"), vec![kv(rows)])
}

fn category(name: &str) -> String {
    match name {
        "instructions" => "Инструкции",
        "messages" => "История сообщений",
        "context" => "Эфемерный контекст",
        "tool_calls" => "Вызовы инструментов",
        "tool_results" => "Результаты инструментов",
        "tool_schemas" => "Схемы инструментов",
        "files" => "Файлы",
        "patches" => "Патчи",
        _ => return name.replace('_', " "),
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn provider_cache_is_not_counted_in_the_estimated_prompt_categories() {
        let snapshot = json!({"latest_usage": {
            "actual":{"input_tokens":100,"cached_input_tokens":40},
            "categories":[{"name":"tool_results","tokens":25},
                {"name":"provider_cache_read","tokens":40}]
        }});
        let detail = details(&snapshot);
        let body = detail.list("children");
        assert_eq!(
            body[2]["children"][0]["rows"],
            json!([["Результаты инструментов", "25"]])
        );
        assert!(body[1].to_string().contains("40%"));
    }
}
