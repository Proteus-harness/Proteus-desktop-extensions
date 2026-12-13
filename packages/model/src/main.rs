mod popup;
mod preview;
mod settings;

use std::borrow::Cow;
use std::collections::HashMap;

use proteus_extension::ui::{Node, badge_preview_with};
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, json, run};

use preview::Preview;
use settings::GROUPED_PICKER;

/// Live summaries have no entry. An open model list or a demo owns one view ID.
#[derive(Default)]
struct ModelView {
    models_open: bool,
    // A live picker never allocates a synthetic Host.
    preview: Option<Box<Preview>>,
}

impl ModelView {
    /// A new demo starts at its own home, never at the live picker's last page.
    fn preview(&mut self, grouped: bool) -> (&Host, &mut bool) {
        let sample = self.preview.get_or_insert_with(|| {
            self.models_open = false;
            Box::new(Preview::new(grouped))
        });
        (sample.snapshot(), &mut self.models_open)
    }

    // A late edit never creates a preview and never becomes a session command.
    fn edit_preview(&mut self, action: &str, value: &Value) {
        let Some(sample) = self.preview.as_mut() else {
            return;
        };
        match action {
            "model" => {
                self.models_open = false;
                sample.choose_model(value);
            }
            "effort" => sample.choose_effort(value),
            _ => {}
        }
    }
}

#[derive(Default)]
struct Model {
    views: HashMap<String, ModelView>,
    /// The SDK scopes this instance to one session. Each view only owns the
    /// provider and model for which it already tried the default.
    fallback_attempts: HashMap<String, (String, String)>,
}

impl Model {
    fn view(&mut self, id: &str) -> &mut ModelView {
        self.views.entry(id.to_owned()).or_default()
    }

    fn models_open(&self, id: &str) -> bool {
        self.views.get(id).is_some_and(|view| view.models_open)
    }

    fn close_models(&mut self, id: &str) -> bool {
        let Some(view) = self.views.get_mut(id) else {
            return false;
        };
        let was_open = std::mem::take(&mut view.models_open);
        if view.preview.is_none() {
            self.views.remove(id);
        }
        was_open
    }

    fn apply_fallback_effort(&mut self, host: &mut Host, view: &str) -> Result {
        let writable = host.session.is_some() && host.has_feature("session.settings.v1");
        // A read-only render can only retire an earlier attempt for this view.
        if !writable && !self.fallback_attempts.contains_key(view) {
            return Ok(());
        }
        let Some(control) = host.setting("reasoning_effort") else {
            return Ok(());
        };
        let Some(confirmed) = control.opt_str("value") else {
            return Ok(());
        };
        if confirmed != settings::DEFAULT {
            self.fallback_attempts.remove(view);
            return Ok(());
        }
        if !writable {
            return Ok(());
        }
        let Some(model) = settings::fallback_target(host) else {
            return Ok(());
        };
        if self
            .fallback_attempts
            .get(view)
            .is_some_and(|(old_provider, old_name)| {
                old_provider == model.provider && old_name == model.name
            })
        {
            return Ok(());
        }
        let Some(effort) = model.effort(control.list("options")) else {
            return Ok(());
        };
        let key = (model.provider.into(), model.name.into());
        let update =
            json!({"model": {"provider": model.provider, "model": model.name}, "if_unset": effort});
        host.set_session("reasoning_effort", update)?;
        self.fallback_attempts.insert(view.into(), key);
        Ok(())
    }
}

impl Extension for Model {
    fn project_session_state() -> Option<fn(&mut Value)> {
        // Fallback checks connected + activity.status, not the run payload.
        // Pending edits live in Host::pending_setting, not the chat queue.
        Some(|state| {
            if let Some(state) = state.as_object_mut() {
                for name in ["pending", "execution", "context"] {
                    state.remove(name);
                }
                if let Some(Value::Object(config)) = state.get_mut("config") {
                    // Keep the picker inputs and unknown fields. Routing belongs to
                    // Host; effort choices come from the catalog and session controls,
                    // not the diagnostic copy in config.reasoning.
                    config.retain(|key, value| match key.as_str() {
                        "display_text" => !value.is_string(),
                        "registered_tools" | "tools_enabled" | "modules" | "components"
                        | "config_path" | "config_files" | "cwd" | "session_dir"
                        | "module_epoch" | "activity" | "permission_mode" | "reasoning" => false,
                        _ => true,
                    });
                    settings::release_descriptions(config.get_mut("model_options"));
                    // Mode owns these two selectors. Keep the order and duplicates of
                    // every other row, including controls supplied by other packages.
                    if let Some(Value::Array(rows)) = config.get_mut("session_settings") {
                        rows.retain_mut(|row| {
                            if row.at("control").str("type") != "select" {
                                return true;
                            }
                            let id = row.str("id");
                            if settings::mode_id(id) {
                                return false;
                            }
                            if id == "model" {
                                settings::release_descriptions(row["control"].get_mut("options"));
                            }
                            true
                        });
                    }
                }
            }
        })
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        // A render may rebind a live view ID without a close. Demo configuration
        // and the real selector must never inherit each other's navigation.
        if surface != Surface::Preview
            && (surface != Surface::Popup
                || self
                    .views
                    .get(view)
                    .is_some_and(|state| state.preview.is_some()))
        {
            self.views.remove(view);
        }
        match surface {
            Surface::Preview => {
                let grouped = host.has_feature(GROUPED_PICKER);
                let (sample, models_open) = self.view(view).preview(grouped);
                let selection = settings::model_selection(sample);
                let body = popup::render_selected(
                    &selection,
                    models_open,
                    popup::StepStyle::from_host(host),
                );
                let root = badge_preview_with(host, body, || {
                    let selected = selection.current.as_ref();
                    let effort = selection.badge_effort();
                    let text = badge_label(selected.map(|model| model.name), effort);
                    badge_face(text, false)
                });
                host.show(view, root);
            }
            Surface::Badge => {
                self.apply_fallback_effort(host, view)?;
                let (face, lines, hidden) = badge(host);
                host.send_badge(view, "Model и Reasoning", lines, Some(face), hidden);
            }
            Surface::Popup => {
                let was_open = self.models_open(view);
                let mut child = was_open;
                let root = popup::render_view(host, &mut child);
                if was_open && !child {
                    self.close_models(view);
                }
                host.show(view, root);
            }
            _ => {}
        }
        Ok(())
    }

    // The SDK closes the affected views on a real session change. Another
    // window opening this session does not end the lifetime of our picker.
    fn closed(&mut self, _: &mut Host, view: &str) {
        self.views.remove(view);
        self.fallback_attempts.remove(view);
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        // The badge is only an anchor. A queued popup edit may outlive a
        // rebind of its view ID; it no longer owns a session control.
        let surface = host.surface(view);
        if surface == Some(Surface::Badge) {
            return Ok(());
        }
        // Every popup (and every preview) has its own view ID.
        if action == "models" {
            self.view(view).models_open = true;
            return Ok(());
        }
        match action {
            "back" => {
                self.close_models(view);
                return Ok(());
            }
            "escape" if self.close_models(view) => return Ok(()),
            _ => {}
        }
        if surface == Some(Surface::Preview) {
            if let Some(state) = self.views.get_mut(view) {
                state.edit_preview(action, value);
            }
            return Ok(());
        }
        match action {
            "escape" => host.close_popup(),
            "model" => {
                if let Some(value) = settings::changed_model_value(host, value) {
                    host.set_session("model", value.clone())?;
                }
                self.close_models(view);
            }
            "effort" => {
                if let Some(chosen) = settings::changed_effort_value(host, value) {
                    host.set_session("reasoning_effort", chosen.clone())?;
                }
            }
            _ => {
                if let Some(id) = action.strip_prefix("setting:")
                    && settings::can_change_extra(host, id)
                {
                    host.set_session(id, value.clone())?;
                }
            }
        }
        Ok(())
    }
}

fn badge_face(text: Cow<'_, str>, error: bool) -> Value {
    json!({"type":"text", "caret":true})
        .with("text", text)
        .with("tone", if error { "warning" } else { "muted" })
}

fn badge(host: &Host) -> (Value, Vec<String>, bool) {
    let selection = settings::model_selection(host);
    let pending = selection.pending();
    let selected = selection.current.as_ref();
    let catalog_notice = settings::catalog_error(host)
        .map(|_| settings::catalog_problem_title(settings::model_menu(&selection).is_some()));
    let error = catalog_notice.is_some();
    let hidden = selected.is_none() && !error && !settings::has_badge_source(&selection);
    let effort = selection.badge_effort();
    let text = badge_label(selected.map(|model| model.name), effort);
    let mut lines = vec![format!("Профиль {}", settings::config(host).str("profile"))];
    if pending {
        lines.push("Переключаем модель".into());
        if let Some(default) = effort {
            lines.push(format!("По умолчанию: {default}"));
        }
    }
    if let Some(notice) = catalog_notice {
        lines.push(notice.into());
    }
    (badge_face(text, error), lines, hidden)
}

fn badge_label<'a>(name: Option<&'a str>, effort: Option<&str>) -> Cow<'a, str> {
    match (name, effort) {
        (None, _) => "Model".into(),
        (Some(name), None) => name.into(),
        (Some(name), Some(effort)) => [name, " · ", effort].concat().into(),
    }
}

fn main() {
    run(Model::default());
}

#[cfg(test)]
mod tests;
