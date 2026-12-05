//! Readable details of one analysis step by kind: model, tool, compaction, hooks.

use std::fmt::Write as _;

use proteus_extension::{Value, ValueExt};

use crate::facts::{self, number};
use crate::nodes::{badge, card, disclosure, disclosure_text, kv, label, row, small};
use crate::text::{self, get, plain};

fn instructions_text(blocks: &[Value]) -> String {
    let mut out = String::new();
    for (index, block) in blocks.iter().enumerate() {
        if index != 0 {
            out.push_str("\n\n");
        }
        let kind = text::tagged(block.at("kind"));
        let priority = plain(block.at("priority"));
        writeln!(out, "[{kind} · приоритет {priority}]").expect("writing to a String");
        match block.get("text") {
            Some(Value::String(text)) => out.push_str(text),
            Some(value) => out.push_str(&plain(value)),
            None => {}
        }
    }
    // The disclosure keeps this text. Trim spare capacity without making
    // the view allocate a second assembled string.
    out.into_boxed_str().into_string()
}

fn model(data: &Value, key: &dyn Fn(&str) -> String) -> Vec<Value> {
    let (request, response, failure) =
        (data.at("request"), data.at("response"), data.at("failure"));
    let mut nodes = Vec::new();
    if response.truthy() && response.at("usage").truthy() {
        nodes.push(kv(
            "Tokens",
            text::tokens_text(response.at("usage")),
            "default",
        ));
    }
    if response.truthy() {
        nodes.push(kv(
            "Причина остановки",
            text::finish_text(response),
            "default",
        ));
        let calls = response.list("tool_calls");
        if !calls.is_empty() {
            nodes.push(kv(
                "Вызовы инструментов",
                text::tool_names(calls, ", "),
                "default",
            ));
        }
    }
    nodes.push(kv("exchange", get(data, "exchange_id", "—"), "default"));
    if failure.truthy() {
        let message = get(failure, "message", "");
        nodes.push(label(
            format!(
                "Ошибка модели: {} — {message}",
                text::tagged(failure.at("kind"))
            ),
            "danger",
        ));
    }
    let instructions = request.list("instructions");
    let title = format!("Инструкции · {}", instructions.len());
    nodes.push(disclosure_text(
        &key("instructions"),
        &title,
        instructions_text(instructions),
    ));
    let messages = request.list("messages");
    nodes.push(small(
        format!("Сообщения запроса · {}", messages.len()),
        "muted",
    ));
    for (index, message) in messages.iter().enumerate() {
        let body = text::message_text(message).into_owned();
        let title = format!("{} · {}", text::role(message), text::preview(&body, 90));
        nodes.push(disclosure_text(
            &key(&format!("message-{index}")),
            &title,
            body,
        ));
    }
    let tools = request.list("tools");
    let title = format!("Доступные инструменты · {}", tools.len());
    nodes.push(disclosure_text(
        &key("tools"),
        &title,
        text::tool_names(tools, "\n"),
    ));
    let answer = if response.truthy() {
        response.list("messages")
    } else if data.at("messages").truthy() {
        data.list("messages")
    } else {
        failure.list("completed_messages")
    };
    let answer = match answer {
        [message] => text::message_text(message).into_owned(),
        [first, second] => {
            let [first, second] = [first, second].map(text::message_text);
            match first {
                std::borrow::Cow::Borrowed(first) => [first, second.as_ref()].join("\n\n"),
                std::borrow::Cow::Owned(mut first) => {
                    first.reserve_exact(2 + second.len());
                    first.push_str("\n\n");
                    first.push_str(&second);
                    first
                }
            }
        }
        messages => messages
            .iter()
            .map(text::message_text)
            .collect::<Vec<_>>()
            .join("\n\n"),
    };
    let answer = if answer.is_empty() {
        "Ответ не записан.".to_owned()
    } else {
        answer
    };
    nodes.push(disclosure_text(&key("answer"), "Записанный ответ", answer));
    nodes
}

fn tool(data: &Value, key: &dyn Fn(&str) -> String) -> Vec<Value> {
    let (call, result, resolution) = (data.at("call"), data.at("result"), data.at("resolution"));
    let mut nodes = vec![
        kv("call", get(call, "id", "—"), "default"),
        disclosure(&key("args"), "Аргументы", call.at("args")),
    ];
    if data.at("approval_reason").truthy() {
        nodes.push(kv(
            "Запрос подтверждения",
            plain(data.at("approval_reason")),
            "default",
        ));
    }
    if resolution.truthy() {
        let allowed = matches!(resolution.str("decision"), "allowed" | "approved");
        nodes.push(kv(
            "Решение",
            text::resolution_text(resolution),
            if allowed { "default" } else { "danger" },
        ));
    }
    if result.is_null() {
        nodes.push(label(
            "Результат не записан. Это не значит, что внешнего эффекта не было.",
            "warning",
        ));
        return nodes;
    }
    if result.at("error").truthy() {
        nodes.push(label(plain(result.at("error")), "danger"));
    }
    let empty = Value::String(String::new());
    let output = result.get("output").unwrap_or(&empty);
    nodes.push(disclosure(&key("output"), "Результат", output));
    nodes
}

fn compaction(data: &Value, key: &dyn Fn(&str) -> String) -> Vec<Value> {
    let report = data.at("report");
    let messages = format!(
        "{} → {} · версия истории {}",
        plain(report.at("input_messages")),
        plain(report.at("output_messages")),
        plain(data.at("history_revision"))
    );
    let mut nodes = vec![
        kv("Сообщения", messages, "default"),
        kv("Tokens", text::compaction_tokens(report), "default"),
    ];
    if !report.at("trigger_tokens").is_null() {
        nodes.push(kv("Порог", number(report.at("trigger_tokens")), "default"));
    }
    if report.at("reason").truthy() {
        nodes.push(kv("Причина", plain(report.at("reason")), "default"));
    }
    if report.at("skipped_reason").truthy() {
        nodes.push(kv(
            "Пропущено",
            plain(report.at("skipped_reason")),
            "warning",
        ));
    }
    if report.at("summary").truthy() {
        nodes.push(disclosure(&key("summary"), "Сводка", report.at("summary")));
    }
    nodes
}

fn hook(data: &Value, key: &dyn Fn(&str) -> String) -> Vec<Value> {
    let trace = data.at("trace");
    let mut nodes = vec![small("Обработчики", "muted")];
    if trace.list("steps").is_empty() {
        nodes.push(label("Обработчиков нет.", "muted"));
    }
    for item in trace.list("steps") {
        let failed = item.at("outcome").str("status") == "failed";
        let outcome = if failed {
            badge("ошибка", "danger")
        } else {
            badge("принят", "success")
        };
        nodes.push(row(vec![
            label(get(item, "module_id", "?"), "default"),
            outcome,
        ]));
        if failed {
            nodes.push(label(get(item.at("outcome"), "message", ""), "danger"));
        }
    }
    nodes.push(disclosure(
        &key("input"),
        "Входные данные",
        trace.at("input"),
    ));
    nodes.push(disclosure(
        &key("chain"),
        "Результат цепочки",
        trace.at("output"),
    ));
    nodes
}

pub fn step_card(step: &Value) -> Value {
    let sequence = plain(step.at("sequence"));
    let key = |name: &str| format!("{sequence}:{name}");
    let projected = facts::Step::new(step);
    let data = projected.data;
    let state = projected.status();
    let timing = format!(
        "{} · {}",
        facts::duration(step.at("started_at_ms"), step.at("finished_at_ms")),
        proteus_extension::local_timestamp_millis(step.f64("started_at_ms"))
    );
    let mut nodes = vec![row(vec![
        badge(state, facts::tone(state)),
        small(timing, "muted"),
    ])];
    nodes.extend(match projected.kind {
        "model" => model(data, &key),
        "tool" => tool(data, &key),
        "compaction" => compaction(data, &key),
        _ => hook(data, &key),
    });
    nodes.push(disclosure(&key("raw"), "Полная запись", step));
    let or_dash = |field: &str| {
        Some(step.at(field))
            .filter(|value| value.truthy())
            .map(plain)
            .unwrap_or_else(|| "—".to_owned())
    };
    nodes.push(small(
        format!(
            "Запись {sequence} · execution {} · thread {}",
            or_dash("execution_id"),
            or_dash("thread_id")
        ),
        "muted",
    ));
    card(
        format!(
            "{} · {}",
            facts::kind_name(projected.kind),
            projected.title()
        ),
        nodes,
    )
}

#[cfg(test)]
mod instruction_tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn instruction_lines_preserve_text_and_legacy_malformed_values() {
        let make = |body: Value| json!({"kind":{"developer":{}}, "priority":false, "text":body});
        let prefix = "[developer · приоритет False]\n";
        for (input, expected) in [
            (json!("  Ж🧩\r\n   "), "  Ж🧩\r\n   "),
            (json!(""), ""),
            (Value::Null, "None"),
            (json!(true), "True"),
            (json!(-1.25), "-1.25"),
            (
                json!({"b":[true,null],"a":1}),
                r#"{"b": [true, null], "a": 1}"#,
            ),
            (
                json!(r#"{"b":[true,null],"a":1}"#),
                r#"{"b":[true,null],"a":1}"#,
            ),
        ] {
            assert_eq!(
                instructions_text(&[make(input)]),
                format!("{prefix}{expected}")
            );
        }
        assert_eq!(
            instructions_text(&[json!({"kind":{"developer":{}}, "priority":false})]),
            prefix
        );
    }
}
