mod popup;
mod settings;

use proteus_extension::ui::badge_preview;
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, json, run};

use settings::{DEFAULT, GROUPED_PICKER};

#[derive(Default)]
struct Model {
    /// The popup lists models instead of the reasoning stepper.
    models_open: bool,
    /// Synthetic selector state belongs to the explicit preview only.
    preview: Option<Host>,
}

impl Extension for Model {
    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        match surface {
            Surface::Preview => {
                let grouped = host.has_feature(GROUPED_PICKER);
                let sample = self.preview.get_or_insert_with(|| preview_host(grouped));
                let body = popup::render(sample, self.models_open);
                host.show(view, badge_preview(host, badge_face(sample, false), body));
            }
            Surface::Badge => {
                let error = settings::catalog_error(host).is_some();
                let face = badge_face(host, error);
                let mut lines = vec![format!("Профиль {}", settings::config(host).str("profile"))];
                if host.pending_setting("model").is_some() {
                    lines.push("Переключаем модель".into());
                    if let Some(default) = settings::selected_model(host)
                        .and_then(|model| settings::catalog_efforts(host, &model).default())
                    {
                        lines.push(format!("По умолчанию: {default}"));
                    }
                }
                if error {
                    let selected = settings::selected_model(host);
                    lines.push(
                        if popup::has_groups(host, selected.as_ref()) {
                            "Часть моделей недоступна"
                        } else {
                            "Каталог моделей недоступен"
                        }
                        .into(),
                    );
                }
                host.send_badge(view, "Model и Reasoning", lines, Some(face), hidden(host));
            }
            Surface::Popup => {
                let root = popup::render(host, self.models_open);
                host.show(view, root);
            }
            _ => {}
        }
        Ok(())
    }

    fn event(&mut self, _: &mut Host, event: &str) {
        if event == "session_opened" {
            self.models_open = false;
        }
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Preview) {
            match action {
                "models" => self.models_open = true,
                "back" | "escape" => self.models_open = false,
                "model" | "effort" | "effort_reset" => {
                    let grouped = host.has_feature(GROUPED_PICKER);
                    let sample = self.preview.get_or_insert_with(|| preview_host(grouped));
                    let (id, chosen) = match action {
                        "model" => {
                            self.models_open = false;
                            let Some(name) = preview_model(sample, value) else {
                                return Ok(());
                            };
                            ("model", name)
                        }
                        "effort_reset" => ("reasoning_effort", json!(DEFAULT)),
                        _ => (
                            "reasoning_effort",
                            value
                                .as_u64()
                                .and_then(|index| {
                                    settings::efforts(sample)
                                        .get(index as usize)
                                        .map(|option| option.at("value").clone())
                                })
                                .unwrap_or(Value::Null),
                        ),
                    };
                    if let Some(rows) = sample
                        .state
                        .as_mut()
                        .and_then(|state| state["config"]["session_settings"].as_array_mut())
                    {
                        for row in rows.iter_mut().filter(|row| row.str("id") == id) {
                            row["control"]["value"] = chosen.clone();
                        }
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        match action {
            "escape" if self.models_open => {
                self.models_open = false;
            }
            "escape" => host.close_popup(),
            "models" => self.models_open = true,
            "back" => self.models_open = false,
            "model" => {
                if let Some(value) = settings::changed_model_value(host, value) {
                    host.set_session("model", value)?;
                }
                self.models_open = false;
            }
            "effort" => {
                let efforts = settings::efforts(host);
                // The stepper repeats its edge value; only real changes reach the server.
                let chosen = value
                    .as_u64()
                    .and_then(|index| efforts.get(index as usize))
                    .map(|option| option.at("value"));
                if let Some(chosen) = chosen.filter(|chosen| {
                    *chosen
                        != host
                            .setting_value_ref("reasoning_effort")
                            .unwrap_or(&Value::Null)
                }) {
                    host.set_session("reasoning_effort", chosen.clone())?;
                }
            }
            "effort_reset" if host.pending_setting("model").is_none() => {
                if host
                    .setting_value_ref("reasoning_effort")
                    .and_then(Value::as_str)
                    != Some(DEFAULT)
                {
                    host.set_session("reasoning_effort", DEFAULT.into())?;
                }
            }
            _ => {
                if host.pending_setting("model").is_none()
                    && let Some(id) = action.strip_prefix("setting:")
                {
                    host.set_session(id, value.clone())?;
                }
            }
        }
        Ok(())
    }
}

fn badge_face(host: &Host, error: bool) -> Value {
    let text = label(host);
    json!({"type":"text", "caret":true, "text":text, "tone":if error { "warning" } else { "muted" }})
}

fn preview_host(grouped: bool) -> Host {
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
            {"id":"model","control":{"type":"select","value":"Модель A","options":[{"value":"Модель A","name":"Модель A"},{"value":"Модель B","name":"Модель B"}]}},
            {"id":"reasoning_effort","control":{"type":"select","value":"_default","options":[{"value":"_default","name":"По профилю"},{"value":"effort:low","name":"Низкое"},{"value":"effort:high","name":"Высокое"}]}}
        ]
    }}));
    host
}

fn preview_model(host: &mut Host, value: &Value) -> Option<Value> {
    let name = value.opt_str("model").or_else(|| value.as_str())?;
    let model = host.state.as_mut()?.get_mut("config")?.get_mut("model")?;
    model["name"] = json!(name);
    if let Some(provider) = value.opt_str("provider") {
        model["provider"] = json!(provider);
    }
    Some(json!(name))
}

/// Badge text: the model and its explicit effort, or the advertised default
/// while selection is waiting for Core.
fn label(host: &Host) -> String {
    let Some(model) = settings::selected_model(host) else {
        return "Model".to_owned();
    };
    if host.pending_setting("model").is_some() {
        return match settings::catalog_efforts(host, &model).default() {
            Some(default) => format!("{} · {default}", model.name),
            None => model.name,
        };
    }
    let name = model.name;
    if settings::by_profile(host) {
        return name;
    }
    let efforts = settings::efforts(host);
    if efforts.is_empty() {
        return name;
    }
    format!(
        "{name} · {}",
        efforts[settings::effort_position(host, &efforts)].str("name")
    )
}

fn hidden(host: &Host) -> bool {
    settings::model_name(host).is_none()
        && settings::catalog_error(host).is_none()
        && host.setting("model").is_none()
        && settings::efforts(host).is_empty()
        && settings::extra(host).next().is_none()
        && !popup::has_groups(host, None)
}

fn main() {
    run(Model::default());
}

#[cfg(test)]
mod tests;
