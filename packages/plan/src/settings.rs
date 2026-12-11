use proteus_extension::{Host, Preferences, Result, Value, json, ui};
use ui::Node as _;

const KEY: &str = "visibility";
const RESET: &str = "reset_visibility";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Visibility {
    #[default]
    Current,
    Always,
}

impl Visibility {
    const CHOICES: [Self; 2] = [Self::Current, Self::Always];

    fn choice(self) -> (&'static str, &'static str) {
        match self {
            Self::Current => ("current", "По наличию"),
            Self::Always => ("always", "Всегда"),
        }
    }

    pub(super) fn parse(id: &str) -> Option<Self> {
        Self::CHOICES.into_iter().find(|mode| mode.choice().0 == id)
    }
}

pub fn visibility(preferences: &Preferences) -> Visibility {
    preferences
        .get(KEY)
        .and_then(Value::as_str)
        .and_then(Visibility::parse)
        .unwrap_or_default()
}

pub fn action(host: &mut Host, action: &str, value: &Value) -> Result {
    let mode = match action {
        KEY => value.as_str().and_then(Visibility::parse),
        RESET => Some(Visibility::default()),
        _ => None,
    };
    if let Some(mode) = mode {
        host.set_visual_preference(
            KEY,
            (mode != Visibility::default()).then(|| json!(mode.choice().0)),
        )?;
    }
    Ok(())
}

pub fn page(visibility: Visibility) -> Value {
    let choices = Visibility::CHOICES.into_iter().map(|mode| {
        let (id, label) = mode.choice();
        (Value::from(id), label.to_owned())
    });
    let (id, label) = visibility.choice();
    let mut row = ui::setting_row(
        "visibility-row",
        "Показывать план",
        ui::select_owned(KEY, label, choices, &Value::from(id), KEY),
    )
    .with(
        "description",
        "По наличию — план текущего хода; завершённый план скрывается после ответа. Всегда — последний план чата, в том числе завершённый. Если агент ещё не создавал план, он не показывается.",
    );
    if visibility != Visibility::default() {
        row = row.with("reset", ui::setting_reset(RESET));
    }
    ui::stack(vec![row])
}
