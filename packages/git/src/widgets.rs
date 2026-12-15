//! Presentation shared by Git views. These primitives do not depend on a mounted surface.
use crate::model::Staging;
use proteus_extension::ui::{Node, button, text};
use proteus_extension::{Value, ValueExt, json};

pub(super) fn danger(value: impl ToString) -> Value {
    text(value).with("tone", "danger")
}

/// The page counter and its published file list serialize the same fields.
#[derive(serde::Serialize)]
pub(super) struct FileHeader<'a> {
    path: &'a str,
    status: &'a str,
    message: Option<&'a str>,
}

impl From<FileHeader<'_>> for Value {
    fn from(header: FileHeader<'_>) -> Self {
        serde_json::to_value(header).expect("file header contains only strings and null")
    }
}

// The diff response owns its path, while status comes from the file list.
pub(super) fn file_header<'a>(
    path: &'a str,
    entry: &'a Value,
    message: Option<&'a str>,
) -> FileHeader<'a> {
    FileHeader {
        path,
        status: entry.str("status"),
        message,
    }
}

pub(super) fn diff_info<'a>(data: &'a Value, entry: Option<&'a Value>) -> FileHeader<'a> {
    let message = match data.str("kind") {
        "binary" => Some("Двоичный файл"),
        "too_large" => Some("Diff превышает предел 512 КБ"),
        "unavailable" => Some("Diff недоступен"),
        _ => None,
    };
    file_header(data.str("path"), entry.unwrap_or(&Value::Null), message)
}

/// Inline commit headers show the email beside the time. The inspector
/// owns a separate, copyable email row.
pub(super) fn commit_author(commit: &Value, inline: bool) -> Value {
    use proteus_extension::ValueExt as _;

    let email = commit.str("email");
    let date = crate::history_data::commit_time(commit.f64("time"));
    let id = crate::history_data::github_id(email).map(|id| id.get());
    let detail = if inline {
        format!("{email}  ·  {date}")
    } else {
        date
    };
    proteus_extension::ui::person(commit.str("author"), &detail)
        .maybe("inline", inline.then_some(true))
        .maybe("github_user_id", id)
}

/// Menus and diff buttons act on the whole file, not on a staging section.
pub(super) fn stage_action(
    node: impl FnOnce(&str, &str) -> Value,
    path: &str,
    staging: Staging,
) -> Value {
    let (label, action, icon) = match staging {
        Staging::Staged => ("Unstage", "unstage", "minus"),
        _ => ("Stage", "stage", "plus"),
    };
    node(label, action)
        .with("value", json!([path]))
        .with("icon", icon)
}

/// Display only. Operations use the original file status, not its presentation.
pub(super) struct FileStatus<'a> {
    pub label: &'a str,
    pub icon: &'static str,
    pub tone: &'static str,
    pub strike: bool,
}

pub(super) fn file_status(status: &str) -> FileStatus<'_> {
    let (label, icon, tone, strike) = match status {
        "conflict" => ("конфликт", "triangle-alert", "warning", false),
        "deleted" => ("удалён", "square-minus", "danger", true),
        "added" => ("добавлен", "square-plus", "success", false),
        "untracked" => ("новый", "square-plus", "success", false),
        "renamed" => ("переименован", "square-dot", "warning", false),
        "modified" => ("изменён", "square-dot", "warning", false),
        other => (other, "square-dot", "warning", false),
    };
    FileStatus {
        label,
        icon,
        tone,
        strike,
    }
}

pub(super) fn icon_button(icon: &str, action: &str, value: impl Into<Value>, hint: &str) -> Value {
    button("", action)
        .with("value", value.into())
        .with("variant", "ghost")
        .with("icon", icon)
        .with("hint", hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_header_uses_same_escaped_bytes_for_measurement_and_rendering() {
        let names = ["", "src/Юникод 🧪.rs", "a\0b\tcd\r\n"];
        let snapshots = [
            Value::Null,
            json!({"status":"modified"}),
            json!({"status":42}),
            json!({"status":"custom \"\n雪"}),
        ];
        for path in names {
            for entry in &snapshots {
                for message in [None, Some(""), Some("Загрузка… \"\r\n")] {
                    let expected =
                        json!({"path": path, "status": entry.str("status"), "message": message});
                    let bytes = expected.to_string();
                    let header = file_header(path, entry, message);
                    assert_eq!(serde_json::to_string(&header).unwrap(), bytes);
                    assert_eq!(crate::cache::encoded_bytes(&header, bytes.len() - 1), None);
                    assert_eq!(
                        crate::cache::encoded_bytes(&header, bytes.len()),
                        Some(bytes.len())
                    );
                    assert_eq!(Value::from(header).to_string(), bytes);
                }
            }
        }
    }

    #[test]
    fn danger_preserves_exact_wire_shape() {
        assert_eq!(
            danger("Ошибка").to_string(),
            r#"{"type":"text","text":"Ошибка","tone":"danger"}"#,
        );
    }

    #[test]
    fn icon_button_preserves_exact_wire_shape() {
        assert_eq!(
            icon_button("x", "close_commit_details", Value::Null, "Закрыть сведения").to_string(),
            r#"{"type":"button","label":"","action":"close_commit_details","value":null,"variant":"ghost","icon":"x","hint":"Закрыть сведения"}"#,
        );
        assert_eq!(
            icon_button("copy", "copy", "src/λ.rs", "Копировать путь").to_string(),
            r#"{"type":"button","label":"","action":"copy","value":"src/λ.rs","variant":"ghost","icon":"copy","hint":"Копировать путь"}"#,
        );
    }
}
