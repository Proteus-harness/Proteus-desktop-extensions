//! Presentation shared by Git views. These primitives do not depend on a mounted surface.
use crate::model::Staging;
use proteus_extension::ui::{Node, button, text};
use proteus_extension::{Value, json};

pub(super) fn danger(value: impl ToString) -> Value {
    text(value).with("tone", "danger")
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

/// Zed's `GitStatusIcon`: icon and colour of a file status.
pub(super) fn status_icon(status: &str) -> (&'static str, &'static str) {
    match status {
        "conflict" => ("triangle-alert", "warning"),
        "deleted" => ("square-minus", "danger"),
        "added" | "untracked" => ("square-plus", "success"),
        _ => ("square-dot", "warning"),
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
