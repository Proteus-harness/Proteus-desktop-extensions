use std::borrow::Cow;

use proteus_extension::{Value, ui};
use ui::Node as _;

use super::model::{Status, Step};

/// Real details and the opt-in settings example share every rendering rule.
pub fn details(steps: &[Step<'_>]) -> Value {
    ui::stack(
        steps
            .iter()
            .map(|step| {
                let (icon, tone) = match step.status {
                    Status::Completed => ("circle-check", "success"),
                    Status::InProgress => ("circle-dot", "warning"),
                    Status::Pending => ("minus", "muted"),
                };
                ui::bar(vec![
                    ui::icon(icon).with("tone", tone),
                    ui::text(&step.text).with(
                        "tone",
                        if step.status == Status::Completed {
                            "muted"
                        } else {
                            "default"
                        },
                    ),
                ])
                .with("border", false)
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
