//! The editable example belongs to its preview. Renderers only borrow its snapshot.

use crate::settings::GROUPED_PICKER;
use proteus_extension::{Host, Value, ValueExt, json};

pub(super) struct Preview(Host);

impl Preview {
    pub(super) fn new(grouped: bool) -> Self {
        let mut host = Host::default();
        if grouped {
            host.features.insert(GROUPED_PICKER.into());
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
        Self(host)
    }

    pub(super) fn snapshot(&self) -> &Host {
        &self.0
    }

    // The sample owns its selected route in config.model. The model select
    // contributes choices only; the same selection must not be written twice.
    pub(super) fn choose_model(&mut self, value: &Value) {
        if let Some(name) = value.opt_str("model").or_else(|| value.as_str())
            && let Some(model) = self
                .0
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

    pub(super) fn choose_effort(&mut self, step: &Value) {
        // Null resets the demo; an invalid step is not a reset.
        let Some(chosen) = step
            .is_null()
            .then_some(step)
            .or_else(|| crate::settings::effort_choice(&self.0, step))
            .cloned()
        else {
            return;
        };
        if let Some(row) = self
            .0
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
}
