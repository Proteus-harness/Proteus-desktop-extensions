//! Only the owning view can edit its demo. A live Host is never a write target here.

use crate::settings;
use proteus_extension::{Host, Value, ValueExt, json};

/// One view owns independent navigation and default-effort attempt lifetimes.
#[derive(Default)]
pub(super) struct ModelView {
    pub(super) models_open: bool,
    // The SDK selects the session; the attempt is scoped to this view within it.
    pub(super) fallback_attempt: Option<Box<(String, String)>>,
    // A live picker never allocates a synthetic Host.
    preview: Option<Box<Host>>,
}

impl ModelView {
    pub(super) fn clear_navigation(&mut self) {
        self.models_open = false;
        self.preview = None;
    }

    pub(super) fn retained(&self) -> bool {
        self.models_open || self.preview.is_some() || self.fallback_attempt.is_some()
    }
    fn example(grouped: bool) -> Host {
        let mut host = Host::default();
        if grouped {
            host.features.insert(settings::GROUPED_PICKER.into());
        }
        host.state = Some(json!({"config": {
            "profile":"Пример", "model":{"provider":"openai_codex","name":"Модель A"},
            "model_options":[
                {"provider":"openai_codex","name":"Модель A","default_reasoning_effort":"high"},
                {"provider":"openai_codex","name":"Модель B","default_reasoning_effort":"low"},
                {"provider":"opencode","name":"Модель C","default_reasoning_effort":"low"},
                {"provider":"opencode","name":"Модель D","default_reasoning_effort":"high"}
            ],
            "session_settings":[
                {"id":"model","control":{"type":"select","options":[{"value":"Модель A","name":"Модель A"},{"value":"Модель B","name":"Модель B"}]}},
                {"id":"reasoning_effort","control":{"type":"select","value":"_default","options":[{"value":"_default","name":"По профилю"},{"value":"effort:low","name":"Низкое"},{"value":"effort:high","name":"Высокое"}]}}
            ]
        }}));
        host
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

    pub(super) fn preview(&mut self, grouped: bool) -> (&Host, &mut bool) {
        let sample = self.preview.get_or_insert_with(|| {
            self.models_open = false;
            Box::new(Self::example(grouped))
        });
        (sample, &mut self.models_open)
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
                    && let Some(model) = sample
                        .state
                        .as_mut()
                        .and_then(|state| state.get_mut("config"))
                        .and_then(|config| config.get_mut("model"))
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
                    .or_else(|| settings::effort_choice(sample, value))
                    .cloned()
                else {
                    return;
                };
                if let Some(row) = sample
                    .state
                    .as_mut()
                    .and_then(|state| state["config"]["session_settings"].as_array_mut())
                    .and_then(|rows| {
                        rows.iter_mut()
                            .find(|row| row.str("id") == "reasoning_effort")
                    })
                {
                    row["control"]["value"] = chosen;
                }
            }
            _ => {}
        }
    }
}
