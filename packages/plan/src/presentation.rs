use std::borrow::Cow;

use proteus_extension::{Value, ui};
use ui::Node as _;

use super::model::{Status, Step};

/// Real details and the opt-in settings example share every rendering rule.
pub fn details<'a>(steps: impl IntoIterator<Item = impl Into<Step<'a>>>) -> Value {
    ui::stack(
        steps
            .into_iter()
            .map(|step| {
                let Step { text, status } = step.into();
                let label = if text.trim().is_empty() {
                    Cow::Borrowed("Шаг без описания")
                } else {
                    text
                };
                let (icon, icon_tone, text_tone) = match status {
                    Status::Completed => ("circle-check", "success", "muted"),
                    Status::InProgress => ("circle-dot", "warning", "default"),
                    Status::Pending => ("minus", "muted", "default"),
                    Status::Unknown => ("triangle-alert", "warning", "default"),
                };
                let glyph = ui::icon(icon).with("tone", icon_tone);
                let label = ui::text("")
                    .with("text", label.into_owned())
                    .with("tone", text_tone);
                let content = if status == Status::Unknown {
                    vec![glyph, label, ui::muted("Статус неизвестен")]
                } else {
                    vec![glyph, label]
                };
                ui::bar(content).with("border", false)
            })
            .collect(),
    )
    .with("gap", "none")
}

pub const DEMO: &[Step<'static>] = &[
    Step {
        text: Cow::Borrowed("Изучить задачу"),
        status: Status::Completed,
    },
    Step {
        text: Cow::Borrowed("Подготовить изменения"),
        status: Status::InProgress,
    },
    Step {
        text: Cow::Borrowed("Проверить результат"),
        status: Status::Pending,
    },
];

#[cfg(test)]
#[test]
fn owned_and_borrowed_rows_match_without_copying_owned_text() {
    let step = Step {
        text: Cow::Owned("Проверить итог 🧪\r\n".repeat(128)),
        status: Status::InProgress,
    };
    let borrowed = details([&step]);
    let original = step.text.as_ptr();
    let owned = details([step]);
    assert_eq!(borrowed.to_string(), owned.to_string());
    let text = owned["children"][0]["children"][1]["text"]
        .as_str()
        .unwrap();
    assert_eq!(text.as_ptr(), original);
}

#[cfg(test)]
#[test]
fn wide_plan_reserves_exact_child_slots_in_each_detail_row() {
    let statuses = [
        Status::Unknown,
        Status::Completed,
        Status::InProgress,
        Status::Pending,
    ];
    let rows = details((0..512).map(|i| Step {
        text: Cow::Borrowed("Найти причину"),
        status: statuses[i % statuses.len()],
    }));
    let rows = rows["children"].as_array().unwrap();
    assert_eq!(rows.len(), 512);
    for (i, row) in rows.iter().enumerate() {
        let children = row["children"].as_array().unwrap();
        let unknown = i % statuses.len() == 0;
        let count = if unknown { 3 } else { 2 };
        assert_eq!(children.len(), count);
        assert_eq!(children[1]["text"], "Найти причину");
        if unknown {
            assert_eq!(children[2]["text"], "Статус неизвестен");
        }
        assert_eq!(
            children.capacity(),
            count,
            "retained child slots on row {i}"
        );
    }
}
