use proteus_extension::{Value, json, ui};
use ui::Node as _;

use super::model::{Snapshot, Status};

/// Real details and the opt-in settings example share every rendering rule.
pub fn details(plan: &Snapshot<'_>) -> Value {
    ui::stack(
        plan.steps
            .iter()
            .map(|step| {
                let (icon, tone) = match step.status {
                    Status::Completed => ("circle-check", "success"),
                    Status::InProgress => ("circle-dot", "warning"),
                    Status::Pending => ("minus", "muted"),
                };
                ui::row(vec![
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
            })
            .collect(),
    )
}

pub fn demo() -> Snapshot<'static> {
    Snapshot::from_tool_owned(&json!({"args":{"plan":[
        {"step":"Изучить задачу", "status":"completed"},
        {"step":"Подготовить изменения", "status":"in_progress"},
        {"step":"Проверить результат", "status":"pending"}
    ]}}))
}
