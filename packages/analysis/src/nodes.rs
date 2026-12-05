//! Widget helpers of the analysis page on top of the closed public schema.

use std::borrow::Cow;

use proteus_extension::ui::Node;
pub use proteus_extension::ui::{row, stack as column};
use proteus_extension::{Map, Value};

/// Disclosures with these suffixes start revealed.
const OPEN: [&str; 4] = [":args", ":output", ":answer", ":summary"];

pub fn label(value: impl Into<String>, tone: &str) -> Value {
    styled_text(value, tone, None)
}

pub fn small(value: impl Into<String>, tone: &str) -> Value {
    styled_text(value, tone, Some("small"))
}

pub fn large(value: impl Into<String>) -> Value {
    styled_text(value, "default", Some("large"))
}

fn styled_text(value: impl Into<String>, tone: &str, size: Option<&str>) -> Value {
    // Keep owned text without retaining spare formatting capacity in the view.
    let text = value.into().into_boxed_str().into_string();
    // Keep the original order and avoid growing an ordered map at field four.
    let mut fields = Map::with_capacity(3 + usize::from(size.is_some()));
    fields.insert("type".into(), "text".into());
    fields.insert("text".into(), Value::String(text));
    fields.insert("tone".into(), tone.into());
    if let Some(size) = size {
        fields.insert("size".into(), size.into());
    }
    Value::Object(fields)
}

pub fn card(title: impl Into<String>, children: Vec<Value>) -> Value {
    Value::Object(Map::from_iter([
        ("type".into(), "card".into()),
        (
            "title".into(),
            title.into().into_boxed_str().into_string().into(),
        ),
        ("children".into(), Value::Array(children)),
    ]))
}

pub fn badge(value: impl Into<String>, tone: &str) -> Value {
    Value::Object(Map::from_iter([
        ("type".into(), "badge".into()),
        (
            "label".into(),
            value.into().into_boxed_str().into_string().into(),
        ),
        ("tone".into(), tone.into()),
    ]))
}

pub fn kv(key: &str, value: impl Into<String>, tone: &str) -> Value {
    row(vec![label(key, "muted"), label(value, tone)])
}

pub fn ghost(title: String, action: &str, value: Value, selected: bool) -> Value {
    Value::Object(Map::from_iter([
        ("type".into(), "button".into()),
        ("label".into(), title.into_boxed_str().into_string().into()),
        ("action".into(), action.into()),
        ("value".into(), value),
        ("variant".into(), "ghost".into()),
    ]))
    .maybe("selected", selected.then_some(true))
}

/// Keep Python's splitlines behavior without storing every line just to size the block.
fn height(body: &str, wrap: bool) -> usize {
    // At most 19 wrapped rows fit below the height cap. Each row has at
    // most 110 four-byte scalars, plus at most one three-byte line ending
    // (CRLF is two bytes). Longer wrapped text cannot fit, whatever its lines.
    const MAX_UNSATURATED_BYTES: usize = 19 * (110 * 4 + 3);
    if wrap && body.len() > MAX_UNSATURATED_BYTES {
        return 360;
    }
    let breaks = [
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    let mut rows = 0;
    let mut after_cr = false;
    for segment in body.split_inclusive(breaks) {
        if after_cr && segment == "\n" {
            after_cr = false;
            continue;
        }
        after_cr = segment.ends_with('\r');
        rows += if wrap {
            let line = segment.strip_suffix(breaks).unwrap_or(segment);
            line.chars().count().div_ceil(110).max(1)
        } else {
            1
        };
        // 19 rows give 358 pixels; the twentieth fills the 360-pixel block.
        if rows >= 20 {
            return 360;
        }
    }
    (rows * 18 + 16).clamp(48, 360)
}

/// A heading that reveals a read-only block; JSON values are pretty-printed, text soft-wraps.
pub fn disclosure(key: &str, title: &str, body: &Value) -> Value {
    let wrap = body.is_string();
    let text = match body.as_str() {
        Some(text) => Cow::Borrowed(text),
        None => Cow::Owned(serde_json::to_string_pretty(body).unwrap_or_default()),
    };
    disclosure_with_text(key, title, text, wrap)
}

pub fn disclosure_text(key: &str, title: &str, text: String) -> Value {
    disclosure_with_text(key, title, Cow::Owned(text), true)
}

fn disclosure_with_text(key: &str, title: &str, text: Cow<'_, str>, wrap: bool) -> Value {
    // Native controls remember subsequent toggles.
    let revealed = OPEN.iter().any(|suffix| key.ends_with(suffix));
    let text = if text.is_empty() {
        Cow::Borrowed("—")
    } else {
        text
    };
    let height = height(&text, wrap);
    let text = text.into_owned().into_boxed_str().into_string();
    let block = Value::Object(Map::from_iter([
        ("type".into(), "code".into()),
        ("id".into(), format!("analysis-{key}").into()),
        ("text".into(), Value::String(text)),
        ("language".into(), if wrap { "text" } else { "json" }.into()),
        ("height".into(), height.into()),
    ]))
    .maybe("wrap", wrap.then_some(true));
    proteus_extension::ui::disclosure(key, title, vec![block]).with("open", revealed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_text_moves_owned_labels_and_drops_spare_capacity() {
        let value = "ошибка".repeat(128);
        let ptr = value.as_ptr();
        let node = kv("Причина", value, "danger");
        let text = node["children"][1]["text"].as_str().unwrap();
        assert_eq!(text.as_ptr(), ptr);

        let mut value = String::with_capacity(4096);
        value.push_str("таймаут");
        let node = small(value, "muted");
        let Value::String(text) = &node["text"] else {
            panic!("expected a text widget");
        };
        assert_eq!(text, "таймаут");
        assert_eq!(text.capacity(), text.len());
    }

    #[test]
    fn disclosure_moves_a_tight_body_into_its_native_code_block() {
        let body = "🚀".repeat(1024);
        assert_eq!(body.len(), body.capacity());
        let ptr = body.as_ptr();
        let node = disclosure_text("fixture:answer", "Ответ", body);
        let block = &node["children"][0];
        assert_eq!(block["text"].as_str().unwrap().as_ptr(), ptr);
        assert_eq!(block["height"], 196);
        assert_eq!(block["wrap"], true);
        assert_eq!(node["open"], true);

        let mut slack = String::with_capacity(2048);
        slack.push_str("Пример");
        let node = disclosure_text("fixture:details", "Подробности", slack);
        let Value::String(retained) = &node["children"][0]["text"] else {
            panic!("code block lost its text");
        };
        assert_eq!(retained, "Пример");
        assert_eq!(retained.capacity(), retained.len());
        assert_eq!(node["open"], false);
    }

    #[test]
    fn heights_follow_wrapped_lines() {
        assert_eq!(height("a\r\nb\n\nc\n", false), 88);
        assert_eq!(height("", true), 48);
        assert_eq!(height(&"x".repeat(1000), true), 196);
        assert_eq!(height(&"x\n".repeat(100), false), 360);
    }

    #[test]
    fn height_preserves_breaks_wrapping_and_saturation() {
        for separator in [
            "\n", "\r", "\r\n", "\x0b", "\x0c", "\x1c", "\x1d", "\x1e", "\u{85}", "\u{2028}",
            "\u{2029}",
        ] {
            assert_eq!(height(&separator.repeat(19), false), 358);
            assert_eq!(height(&separator.repeat(20), true), 360);
            let exact = "🦀".repeat(110);
            assert_eq!(
                height(&format!("{exact}{separator}{exact}{separator}"), true),
                52
            );
            assert_eq!(height(&format!("{exact}x{separator}{exact}"), true), 70);
        }
        assert_eq!(height(&"界".repeat(2090), true), 358);
        assert_eq!(height(&"界".repeat(2091), true), 360);
        assert_eq!(height(&"界".repeat(2091), false), 48);
    }
}
