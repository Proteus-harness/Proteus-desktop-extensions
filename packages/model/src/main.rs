mod popup;
mod settings;

use std::borrow::Cow;
use std::collections::HashSet;

use proteus_extension::ui::badge_preview;
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, json, run};

use settings::GROUPED_PICKER;

#[derive(Default)]
struct Model {
    /// Only views that entered the model list hold navigation state.
    models_open: HashSet<String>,
    minimum_attempted: HashSet<(String, String, String)>,
    /// Synthetic selector state belongs to the explicit preview only.
    preview: Option<Host>,
}

impl Model {
    fn initialize_effort(&mut self, host: &mut Host) -> Result {
        let Some(model) = settings::selected_model(host) else {
            return Ok(());
        };
        let Some(value) = settings::minimum_effort_value(host, &model) else {
            return Ok(());
        };
        if let Some(key) = session_model_key(host, &model)
            && self.remember_effort(key)
        {
            host.set_session("reasoning_effort", value)?;
        }
        Ok(())
    }

    fn remember_effort(&mut self, key: (String, String, String)) -> bool {
        self.minimum_attempted.len() < 256 && self.minimum_attempted.insert(key)
    }
}

fn session_model_key(
    host: &Host,
    model: &settings::SelectedModel<'_>,
) -> Option<(String, String, String)> {
    Some((
        host.session.clone()?,
        model.provider?.into(),
        model.name.into(),
    ))
}

impl Extension for Model {
    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        match surface {
            Surface::Preview => {
                let grouped = host.has_feature(GROUPED_PICKER);
                let sample = self.preview.get_or_insert_with(|| preview_host(grouped));
                let body = popup::render(sample, self.models_open.contains(view));
                let selected = settings::selected_model(sample);
                let (text, _) = badge_label(sample, selected, false);
                host.show(view, badge_preview(host, badge_face(&text, false), body));
            }
            Surface::Badge => {
                let (face, lines, hidden) = badge(host);
                host.send_badge(view, "Model и Reasoning", lines, Some(face), hidden);
            }
            Surface::Popup => {
                let models_open = self.models_open.contains(view);
                if !models_open {
                    self.initialize_effort(host)?;
                }
                let root = popup::render(host, models_open);
                host.show(view, root);
            }
            _ => {}
        }
        Ok(())
    }

    fn event(&mut self, _: &mut Host, event: &str) {
        if event == "session_opened" {
            self.models_open.clear();
        }
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.models_open.remove(view);
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        // Every popup (and every preview) has its own view ID.
        if action == "models" {
            self.models_open.insert(view.to_owned());
            return Ok(());
        }
        if action == "back" || action == "escape" && self.models_open.contains(view) {
            self.models_open.remove(view);
            return Ok(());
        }
        if host.surface(view) == Some(Surface::Preview) {
            match action {
                "model" | "effort" => {
                    let grouped = host.has_feature(GROUPED_PICKER);
                    let sample = self.preview.get_or_insert_with(|| preview_host(grouped));
                    let (id, chosen) = match action {
                        "model" => {
                            self.models_open.remove(view);
                            let Some(name) = preview_model(sample, value) else {
                                return Ok(());
                            };
                            ("model", name)
                        }
                        _ => (
                            "reasoning_effort",
                            value
                                .as_u64()
                                .and_then(|index| {
                                    settings::unique_efforts(sample)
                                        .nth(index as usize)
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
            "escape" => host.close_popup(),
            "model" => {
                if let Some(value) = settings::changed_model_value(host, value) {
                    host.set_session("model", value)?;
                }
                self.models_open.remove(view);
            }
            "effort" => {
                // The stepper repeats its edge value; only real changes reach the server.
                let chosen = value
                    .as_u64()
                    .and_then(|index| settings::unique_efforts(host).nth(index as usize))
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

fn badge_face(text: &str, error: bool) -> Value {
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

fn badge(host: &Host) -> (Value, Vec<String>, bool) {
    let selected = settings::selected_model(host);
    let error = settings::catalog_error(host).is_some();
    let pending = host.pending_setting("model").is_some();
    let catalog_notice = error.then(|| {
        if popup::has_groups(host, selected.as_ref()) {
            "Часть моделей недоступна"
        } else {
            "Каталог моделей недоступен"
        }
    });
    let hidden = selected.is_none()
        && !error
        && host.setting("model").is_none()
        && settings::effort_options(host).next().is_none()
        && settings::extra(host).next().is_none()
        && !popup::has_groups(host, None);
    let (text, pending_default) = badge_label(host, selected, pending);
    let mut lines = vec![format!("Профиль {}", settings::config(host).str("profile"))];
    if pending {
        lines.push("Переключаем модель".into());
        if let Some(default) = pending_default {
            lines.push(format!("По умолчанию: {default}"));
        }
    }
    if let Some(notice) = catalog_notice {
        lines.push(notice.into());
    }
    (badge_face(&text, error), lines, hidden)
}

/// Use the target's advertised default both on the badge and in its tooltip.
fn badge_label<'a>(
    host: &'a Host,
    selected: Option<settings::SelectedModel<'a>>,
    pending: bool,
) -> (Cow<'a, str>, Option<&'a str>) {
    let Some(model) = selected else {
        return ("Model".into(), None);
    };
    if pending {
        let default = settings::catalog_efforts(host, &model).default();
        let name = model.name;
        let text = match default {
            Some(default) => format!("{name} · {default}").into(),
            None => name.into(),
        };
        return (text, default);
    }
    if let Some(effort) = settings::badge_effort(host, &model) {
        return (format!("{} · {effort}", model.name).into(), None);
    }
    (model.name.into(), None)
}

fn main() {
    run(Model::default());
}

#[cfg(test)]
mod tests;
