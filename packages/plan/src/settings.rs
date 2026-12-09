use proteus_extension::{Host, Preferences, Result, Value, json, ui};
use ui::Node as _;

use crate::model::Visibility;

pub fn visibility(preferences: &Preferences) -> Visibility {
    preferences
        .get("visibility")
        .and_then(Value::as_str)
        .and_then(Visibility::parse)
        .unwrap_or_default()
}

pub fn save(host: &mut Host, visibility: Visibility) -> Result {
    host.set_visual_preference(
        "visibility",
        (visibility != Visibility::Current).then(|| json!(visibility.value())),
    )
}

fn label(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Current => "По наличию",
        Visibility::Always => "Всегда",
    }
}

pub fn page(visibility: Visibility) -> Value {
    let choices = [Visibility::Current, Visibility::Always]
        .into_iter()
        .map(|mode| (Value::from(mode.value()), label(mode).to_owned()));
    let selected = Value::from(visibility.value());
    let mut row = ui::setting_row(
        "visibility-row",
        "Показывать план",
        ui::select_owned(
            "visibility",
            label(visibility),
            choices,
            &selected,
            "visibility",
        ),
    )
    .with(
        "description",
        "По наличию — план текущего хода; завершённый план скрывается после ответа. Всегда — последний план чата, в том числе завершённый. Если агент ещё не создавал план, он не показывается.",
    );
    if visibility != Visibility::default() {
        row = row.with("reset", ui::setting_reset("reset_visibility"));
    }
    ui::stack(vec![row])
}
