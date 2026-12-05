//! Readable texts of messages, responses and decisions.

use std::borrow::Cow;

use proteus_extension::{Value, ValueExt};

use crate::facts::number;

/// A value as Python's `str` shows it; containers as compact JSON.
pub fn plain(value: &Value) -> String {
    plain_ref(value).into_owned()
}

pub(super) fn plain_ref(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => Cow::Borrowed(text),
        Value::Null => Cow::Borrowed("None"),
        Value::Bool(true) => Cow::Borrowed("True"),
        Value::Bool(false) => Cow::Borrowed("False"),
        Value::Number(number) => Cow::Owned(number.to_string()),
        other => Cow::Owned(dumps(other)),
    }
}

/// `field` when present, else `default`, as Python's `dict.get(field, default)`.
pub fn get(value: &Value, field: &str, default: &str) -> String {
    value
        .get(field)
        .map(plain)
        .unwrap_or_else(|| default.to_owned())
}

/// Compact JSON with Python's `", "` and `": "` separators.
pub fn dumps(value: &Value) -> String {
    if !value.is_array() && !value.is_object() {
        return value.to_string();
    }

    let mut out = Vec::new();
    dump_into(&mut out, value);
    String::from_utf8(out).expect("JSON is UTF-8")
}

fn dump_into(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i != 0 {
                    out.extend_from_slice(b", ");
                }
                dump_into(out, item);
            }
            out.push(b']');
        }
        Value::Object(map) => {
            out.push(b'{');
            for (i, (key, value)) in map.iter().enumerate() {
                if i != 0 {
                    out.extend_from_slice(b", ");
                }
                serde_json::to_writer(&mut *out, key).expect("serializing a string to Vec");
                out.extend_from_slice(b": ");
                dump_into(out, value);
            }
            out.push(b'}');
        }
        other => serde_json::to_writer(out, other).expect("serializing a JSON scalar to Vec"),
    }
}

#[cfg(test)]
#[test]
fn dumps_preserves_order_and_spaces_outside_escaped_strings() {
    let value: Value = serde_json::from_str(
        r#"{"z":[-0.0,{"🧪\t":"a:b,[]{}\"\\\n\u0000"}],"":{},"é":[true,null,[]]}"#,
    )
    .unwrap();
    assert_eq!(
        dumps(&value),
        r#"{"z": [-0.0, {"🧪\t": "a:b,[]{}\"\\\n\u0000"}], "": {}, "é": [true, null, []]}"#
    );
}

/// Keep recorded name order, including empty or malformed historical values.
pub fn tool_names(items: &[Value], separator: &str) -> String {
    items
        .iter()
        .map(|item| {
            item.get("name")
                .map(plain_ref)
                .unwrap_or(Cow::Borrowed("?"))
        })
        .collect::<Vec<_>>()
        .join(separator)
}

#[cfg(test)]
#[test]
fn tool_names_distinguish_missing_values_from_empty_or_recorded_json() {
    let items = serde_json::json!([
        {"name":"прочитать🧪"}, {"name":""}, {}, {"name":null},
        {"name":{"nested":[true,null]}}, {"name":"прочитать🧪"}
    ]);
    let items = items.as_array().unwrap();
    assert_eq!(
        tool_names(items, ", "),
        r#"прочитать🧪, , ?, None, {"nested": [true, null]}, прочитать🧪"#
    );
    assert_eq!(
        tool_names(items, "\n"),
        "прочитать🧪\n\n?\nNone\n{\"nested\": [true, null]}\nпрочитать🧪"
    );
    assert!(tool_names(&[], "\n").is_empty());
}

pub fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

pub fn short_id(value: &Value) -> String {
    plain(value).chars().take(8).collect()
}

pub fn preview(text: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut remaining = limit;
    for ch in text.chars() {
        if remaining == 0 {
            break;
        }
        if ch.is_whitespace() {
            if out.is_empty() || out.ends_with(' ') {
                continue;
            }
            out.push(' ');
        } else {
            out.push(ch);
        }
        remaining -= 1;
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Name of an externally tagged serde enum: `"other"` or `{"retryable": {...}}`.
pub fn tagged(value: &Value) -> String {
    match value.as_object() {
        Some(map) if map.len() == 1 => map.keys().next().cloned().unwrap_or_default(),
        _ => plain(value),
    }
}

fn tool_result_text(call_id: &str, output: &str) -> String {
    let output = output.trim_end();
    let separator = if output.is_empty() { ":" } else { ":\n" };
    ["Результат ", call_id, separator, output].concat()
}

fn part_text(part: &Value) -> Cow<'_, str> {
    let (name, body) = match part.as_object() {
        Some(map) if map.len() == 1 => map
            .iter()
            .next()
            .map(|(name, body)| (name.as_str(), body))
            .unwrap_or(("", part)),
        _ => ("", part),
    };
    let body = if body.is_object() { body } else { &Value::Null };
    match name {
        "Text" => Cow::Borrowed(body.str("text").trim()),
        "Reasoning" | "ReasoningSummary" => Cow::Borrowed(""),
        "ToolCall" => {
            let call = body.at("call");
            let name = call
                .get("name")
                .map(plain_ref)
                .unwrap_or(Cow::Borrowed("?"));
            let mut line = format!("Вызов {name}: ").into_bytes();
            dump_into(&mut line, call.at("args"));
            let line = String::from_utf8(line).expect("JSON and formatted prefix are UTF-8");
            // A single owned part can be passed straight through to the node.
            Cow::Owned(line.into_boxed_str().into_string())
        }
        "ToolResult" => {
            let result = body.at("result");
            let output = [result.at("output"), result.at("error")]
                .into_iter()
                .find(|value| value.truthy());
            let output = output.map(plain_ref).unwrap_or_default();
            Cow::Owned(tool_result_text(&get(result, "call_id", ""), &output))
        }
        "FileRef" => {
            let path = get(body, "path", "");
            let content = body.at("content");
            if content.truthy() {
                Cow::Owned(["Файл ", &path, "\n", &plain_ref(content)].concat())
            } else {
                Cow::Owned(["Файл ", &path].concat())
            }
        }
        "Image" => Cow::Borrowed("[изображение]"),
        _ => Cow::Owned(pretty(part)),
    }
}

#[cfg(test)]
#[test]
fn tool_call_text_matches_recorded_name_and_args_for_all_json_kinds() {
    use serde_json::json;
    let mut calls = vec![
        json!({}),
        json!(null),
        json!({ "args": null }),
        json!({"name": null}),
        json!({"name": ""}),
    ];
    for name in [
        json!("проверка 🦀"),
        json!({"z": [false, null], "a": "Z"}),
        json!(true),
    ] {
        for args in [
            json!(null),
            json!(false),
            json!(-0.0),
            json!("é\t\n🦀"),
            json!([null, true, "", {"k": "x"}]),
            json!({"z": "x".repeat(4096), "a": {"nested": null}}),
        ] {
            calls.push(json!({"name": name, "args": args}));
        }
    }
    for call in calls {
        let expected = format!(
            "Вызов {}: {}",
            get(&call, "name", "?"),
            dumps(call.at("args"))
        );
        let message = json!({"parts": [{"payload": {"ToolCall": {"call": call}}}]});
        assert_eq!(message_text(&message), expected);
    }
}

/// Presentation text of a canonical message without reasoning; raw JSON when it has none.
pub fn message_text(message: &Value) -> Cow<'_, str> {
    let mut parts = message
        .list("parts")
        .iter()
        .map(|part| part_text(part.at("payload")))
        .filter(|text| !text.is_empty());
    let Some(first) = parts.next() else {
        return Cow::Owned(pretty(message));
    };
    let Some(second) = parts.next() else {
        return match first {
            Cow::Owned(text) => Cow::Owned(text.into_boxed_str().into_string()),
            borrowed => borrowed,
        };
    };
    let Some(third) = parts.next() else {
        // Two displayed parts need neither a list nor a growing buffer.
        let joined = match first {
            Cow::Owned(mut text) => {
                text.reserve_exact(1 + second.len());
                text.push('\n');
                text.push_str(&second);
                text
            }
            Cow::Borrowed(text) => [text, &second].join("\n"),
        };
        return Cow::Owned(joined);
    };
    Cow::Owned(
        [first, second, third]
            .into_iter()
            .chain(parts)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

#[cfg(test)]
#[test]
fn single_text_part_preserves_trim_and_empty_fallback() {
    let mut message =
        serde_json::json!({"parts": [{"payload": {"Text": {"text": "\u{2003}🧪 e\u{0301}\r\n"}}}]});
    let text = message_text(&message);
    assert!(matches!(text, Cow::Borrowed("🧪 e\u{0301}")));
    message["parts"][0]["payload"]["Text"]["text"] = serde_json::json!("\u{2003}\t");
    assert_eq!(message_text(&message), pretty(&message));
}

#[cfg(test)]
#[test]
fn two_visible_parts_keep_order_and_separator_across_ignored_parts() {
    let text = serde_json::json!({"payload":{"Text":{"text":" \u{2003} 🦀 \r\n"}}});
    let call =
        serde_json::json!({"payload":{"ToolCall":{"call":{"name":"проверить","args":{"b":true}}}}});
    let ignored = serde_json::json!({"payload":{"Reasoning":{"text":"ignored"}}});
    let expected = "Вызов проверить: {\"b\": true}";
    for (parts, output) in [
        (
            vec![&text, &ignored, &call, &ignored],
            format!("🦀\n{expected}"),
        ),
        (
            vec![&call, &ignored, &text, &ignored],
            format!("{expected}\n🦀"),
        ),
        (
            vec![&text, &ignored, &call, &text],
            format!("🦀\n{expected}\n🦀"),
        ),
    ] {
        assert_eq!(message_text(&serde_json::json!({"parts":parts})), output);
    }
}

pub fn role(message: &Value) -> String {
    let role = message.at("role");
    let name = match role.as_str() {
        Some("System") => "Система",
        Some("Developer") => "Разработчик",
        Some("User") => "Пользователь",
        Some("Assistant") => "Ассистент",
        Some("Tool") => "Инструмент",
        _ => return plain(role),
    };
    name.to_owned()
}

pub fn finish_text(response: &Value) -> String {
    let reason = response.at("finish_reason");
    let name = match reason.as_str() {
        Some("Stop") => "остановка".to_owned(),
        Some("ToolCalls") => "вызов инструментов".to_owned(),
        Some("Length") => "лимит длины".to_owned(),
        Some("ContentFilter") => "фильтр содержимого".to_owned(),
        Some("Error") => "ошибка".to_owned(),
        Some("Unknown") => "неизвестно".to_owned(),
        _ => plain(reason),
    };
    let end = match response.at("end_turn").as_bool() {
        Some(true) => "да",
        Some(false) => "нет",
        None => "не указан",
    };
    format!("{name} · конец хода: {end}")
}

pub fn tokens_text(usage: &Value) -> String {
    let mut parts = vec![
        format!("вход {}", number(usage.at("input_tokens"))),
        format!("выход {}", number(usage.at("output_tokens"))),
    ];
    for (key, name) in [
        ("cached_input_tokens", "из кэша"),
        ("cache_creation_input_tokens", "запись в кэш"),
        ("reasoning_output_tokens", "рассуждения"),
    ] {
        if !usage.at(key).is_null() {
            parts.push(format!("{name} {}", number(usage.at(key))));
        }
    }
    parts.join(" · ")
}

pub fn compaction_tokens(report: &Value) -> String {
    let (before, after) = (
        report.at("original_token_estimate"),
        report.at("output_token_estimate"),
    );
    match (before.is_null(), after.is_null()) {
        (false, false) => format!("{} → {}", number(before), number(after)),
        (false, true) => number(before),
        _ => "нет данных".to_owned(),
    }
}

pub fn resolution_text(resolution: &Value) -> String {
    let decision = resolution
        .get("decision")
        .map(plain_ref)
        .unwrap_or_default();
    let text = match decision.as_ref() {
        "allowed" => "Разрешён",
        "approved" => "Подтверждён пользователем",
        "approval_denied" => "Отклонён пользователем",
        "policy_denied" => "Запрещён политикой",
        "hook_blocked" => "Заблокирован хуком",
        "validation_failed" => "Аргументы не прошли проверку",
        "unsupported" => "Не поддерживается",
        other => other,
    };
    let reason = resolution.at("reason");
    if reason.truthy() {
        [text, ": ", &plain_ref(reason)].concat()
    } else {
        text.to_owned()
    }
}
