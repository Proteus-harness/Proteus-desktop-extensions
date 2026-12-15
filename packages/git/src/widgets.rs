//! Presentation shared by Git views. These primitives do not depend on a mounted surface.
use crate::model::Staging;
use proteus_extension::ui::{Node, button, text};
use proteus_extension::{Value, ValueExt, json};

pub(super) fn danger(value: impl ToString) -> Value {
    text(value).with("tone", "danger")
}

// The diff response owns its path, while status comes from the file list.
pub(super) fn file_header(path: &str, entry: &Value, message: Option<&str>) -> Value {
    json!({"path":path, "status":entry.str("status"), "message":message})
}

pub(super) fn diff_info(data: &Value, entry: Option<&Value>) -> Value {
    let message = match data.str("kind") {
        "binary" => Some("Двоичный файл"),
        "too_large" => Some("Diff превышает предел 512 КБ"),
        "unavailable" => Some("Diff недоступен"),
        _ => None,
    };
    file_header(data.str("path"), entry.unwrap_or(&Value::Null), message)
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
