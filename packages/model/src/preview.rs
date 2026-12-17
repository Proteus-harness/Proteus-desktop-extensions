//! Only the owning view can edit its demo. A live Host is never a write target here.

use crate::settings;
use proteus_extension::{Value, ValueExt, json};

/// One view owns independent navigation and default-effort attempt lifetimes.
#[derive(Default)]
pub(super) struct ModelView {
    pub(super) models_open: bool,
    // The SDK selects the session; the attempt is scoped to this view within it.
    pub(super) fallback_attempt: Option<Box<(String, String)>>,
    preview: Option<Box<Example>>,
}

struct Example {
    config: Value,
    grouped: bool,
}

impl Example {
    fn source(&self) -> settings::Source<'_> {
        settings::Source::Example {
            config: &self.config,
            grouped: self.grouped,
        }
    }
}

impl ModelView {
    pub(super) fn clear_navigation(&mut self) {
        self.models_open = false;
        self.preview = None;
    }

    pub(super) fn retained(&self) -> bool {
        self.models_open || self.preview.is_some() || self.fallback_attempt.is_some()
    }
    fn example(grouped: bool) -> Example {
        Example {
            grouped,
            config: json!({
                "profile":"Пример", "model":{"provider":"openai_codex","name":"Модель A"},
                "model_options":[
                    {"provider":"openai_codex","name":"Модель A","default_reasoning_effort":"high"},
                    {"provider":"openai_codex","name":"Модель B","default_reasoning_effort":"low"},
                    {"provider":"opencode","name":"Модель C","default_reasoning_effort":"low"},
                    {"provider":"opencode","name":"Модель D","default_reasoning_effort":"high"}
                ],
                "controls":{
                    "model":{"options":[{"value":"Модель A","name":"Модель A"},{"value":"Модель B","name":"Модель B"}]},
                    "reasoning_effort":{"value":"_default","options":[{"value":"_default","name":"По профилю"},{"value":"effort:low","name":"Низкое"},{"value":"effort:high","name":"Высокое"}]}
                }
            }),
        }
    }

    #[cfg(test)]
    pub(super) fn is_preview(&self) -> bool {
        self.preview.is_some()
    }

    // A view can change surface without closing. Never carry a child page
    // across the live/demo boundary, even if the two menus look alike.
    pub(super) fn live(&mut self) -> &mut bool {
        if self.preview.take().is_some() {
            self.models_open = false;
        }
        &mut self.models_open
    }

    pub(super) fn preview(&mut self, grouped: bool) -> (settings::Source<'_>, &mut bool) {
        let sample = self.preview.get_or_insert_with(|| {
            self.models_open = false;
            Box::new(Self::example(grouped))
        });
        (sample.source(), &mut self.models_open)
    }

    // Late edits cannot create a demo or become session commands.
    pub(super) fn edit_preview(&mut self, action: &str, value: &Value) {
        let Some(sample) = self.preview.as_mut() else {
            return;
        };
        match action {
            "model" => {
                self.models_open = false;
                // Only config.model owns the choice. The select just lists offers.
                if let Some(name) = value.opt_str("model").or_else(|| value.as_str())
                    && let Some(model) = sample.config.get_mut("model")
                {
                    model["name"] = json!(name);
                    if let Some(provider) = value.opt_str("provider") {
                        model["provider"] = json!(provider);
                    }
                }
            }
            "effort" => {
                // Null resets the demo; an invalid step is not a reset.
                let Some(chosen) = value
                    .is_null()
                    .then_some(value)
                    .or_else(|| settings::effort_choice(sample.source(), value))
                    .cloned()
                else {
                    return;
                };
                sample.config["controls"]["reasoning_effort"]["value"] = chosen;
            }
            _ => {}
        }
    }
}
