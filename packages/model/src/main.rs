mod popup;
mod preview;
mod settings;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;

use proteus_extension::ui::{Node, badge_preview_with};
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, json, run};

use preview::ModelView;
use settings::GROUPED_PICKER;

#[derive(Default)]
struct Model {
    views: HashMap<String, ModelView>,
    // SDK instances are session-scoped. The last click wins even if its
    // popup closes; a preview never dispatches a live edit.
    queued: Option<Value>,
    // One conditional setting belongs to the session, not the badge that sent it.
    fallback_attempt: Option<FallbackAttempt>,
}

struct FallbackAttempt {
    provider: String,
    name: String,
    effort: String,
}

impl Model {
    fn legacy_activity_busy(activity: &Value) -> Option<bool> {
        activity.opt_str("status").map(|status| status != "idle")
    }

    fn busy(host: &Host) -> bool {
        host.state.as_ref().is_some_and(|state| {
            state
                .at("model_run_active")
                .as_bool()
                .or_else(|| Self::legacy_activity_busy(state.at("activity")))
                .unwrap_or(false)
        })
    }

    fn submit_queued(&mut self, host: &mut Host) -> Result {
        if self.queued.is_some()
            && !Self::busy(host)
            && host.state.as_ref().is_some_and(|s| s.bool("connected"))
        {
            let value = self.queued.take().unwrap();
            if settings::changed_model_value(host, &value).is_some() {
                self.write_model(host, value)?;
            }
        }
        Ok(())
    }

    fn write_model(&mut self, host: &mut Host, value: Value) -> Result {
        if let Err(error) = host.set_session("model", value.clone()) {
            // No command ID was allocated when the SDK declined for local
            // backpressure. Keep only the newest click, from either entry
            // point; admitted commands and remote refusals are never retried.
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::WouldBlock)
            {
                self.queued = Some(value);
            }
            return Err(error);
        }
        Ok(())
    }

    fn view(&mut self, id: &str) -> &mut ModelView {
        self.views.entry(id.to_owned()).or_default()
    }

    #[cfg(test)]
    fn models_open(&self, id: &str) -> bool {
        self.views.get(id).is_some_and(|view| view.models_open)
    }

    fn update_view<T>(&mut self, id: &str, update: impl FnOnce(&mut ModelView) -> T) -> Option<T> {
        let state = self.views.get_mut(id)?;
        let result = update(state);
        if !state.retained() {
            self.views.remove(id);
        }
        Some(result)
    }

    fn close_models(&mut self, id: &str) -> bool {
        self.update_view(id, |state| std::mem::take(&mut state.models_open))
            .unwrap_or(false)
    }

    fn fallback<'a>(
        &mut self,
        selection: &settings::ModelSelection<'a>,
    ) -> Option<settings::FallbackEffort<'a>> {
        let host = selection.source.live()?;
        let writable = host.session.is_some() && host.has_feature("session.settings.v1");
        if !writable && self.fallback_attempt.is_none() {
            return None;
        }
        // Only a confirmed route change may arm a different attempt. A failed
        // optimistic model choice can return to the same unconfigured route.
        if !selection.pending()
            && let Some(model) = selection.current.as_ref().filter(|m| m.provider.is_some())
            && self
                .fallback_attempt
                .as_ref()
                .is_some_and(|attempt| !model.matches(&attempt.provider, &attempt.name))
        {
            self.fallback_attempt = None;
        }
        let control = host.setting("reasoning_effort")?;
        if control.opt_str("value")? != settings::DEFAULT {
            self.fallback_attempt = None;
            return None;
        }
        if !writable {
            return None;
        }
        let target = settings::fallback_effort(selection, control)?;
        // A refusal of this exact suggestion is not a retry instruction.
        // An actual change to the fallback level can be considered once.
        (!self.fallback_attempt.as_ref().is_some_and(|attempt| {
            attempt.provider == target.provider
                && attempt.name == target.name
                && attempt.effort == target.effort
        }))
        .then_some(target)
    }
}

impl Extension for Model {
    fn project_session_state() -> Option<fn(&mut Value)> {
        // The session list's activity can lag execution updates. Keep just
        // the authoritative active flag, not the run or its diagnostics.
        Some(|state| {
            if let Some(state) = state.as_object_mut() {
                let activity = state.remove("activity");
                let active = state
                    .remove("execution")
                    .map(|execution| !execution.at("active").is_null());
                // A command acknowledgement can reproject an already narrowed
                // state. Preserve its authority rather than treating a missing
                // raw activity object as a newly idle session.
                let retained = state.get("model_run_active").and_then(Value::as_bool);
                let legacy = activity.as_ref().and_then(Self::legacy_activity_busy);
                if let Some(active) = active.or(retained).or(legacy) {
                    state.insert("model_run_active".into(), active.into());
                }
                for name in ["pending", "context", "generation_metrics"] {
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

    fn session_state_render_key() -> Option<fn(&Value) -> &Value> {
        Some(|state| state)
    }

    fn ordered_render_key() -> bool {
        true
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        if matches!(surface, Surface::Badge | Surface::Popup) {
            self.submit_queued(host)?;
        }
        if !matches!(surface, Surface::Preview | Surface::Popup) {
            self.update_view(view, ModelView::clear_navigation);
            if surface == Surface::Badge {
                let mut selection = settings::model_selection(&*host);
                if self.queued.is_none()
                    && let Some(target) = self.fallback(&selection)
                {
                    let attempt = FallbackAttempt {
                        provider: target.provider.into(),
                        name: target.name.into(),
                        effort: target.effort.into(),
                    };
                    let update = json!({
                        "model": {"provider": target.provider, "model": target.name},
                        "if_unset": target.effort
                    });
                    host.set_session("reasoning_effort", update)?;
                    self.fallback_attempt = Some(attempt);
                    // Only a successful write changed the host's pending settings.
                    selection = settings::model_selection(&*host);
                }
                if self.queued.is_some() {
                    selection = settings::selection_with_queue(&*host, self.queued.as_ref());
                }
                let (face, lines, hidden) = selected_badge(selection);
                host.send_badge(view, "Model и Reasoning", lines, Some(face), hidden);
            }
            return Ok(());
        }

        // A live home page needs no stored entry. A view ID may switch from
        // demo to live without a close: retire its sample and navigation first.
        let demo = surface == Surface::Preview;
        let mut home = false;
        let (source, models_open) = if demo {
            self.views
                .entry(view.to_owned())
                .or_default()
                .preview(host.has_feature(GROUPED_PICKER))
        } else {
            (
                settings::Source::Live(host),
                self.views.get_mut(view).map_or(&mut home, ModelView::live),
            )
        };
        let selection =
            settings::selection_with_queue(source, if demo { None } else { self.queued.as_ref() });
        let mut root =
            popup::render_selected(&selection, models_open, popup::StepStyle::from_host(host));
        if demo {
            root = badge_preview_with(host, root, || {
                let name = selection.current.as_ref().map(|model| model.name);
                badge_face(badge_label(name, selection.badge_effort()), false)
            });
        } else if !*models_open {
            self.update_view(view, ModelView::clear_navigation);
        }
        host.show(view, root);
        Ok(())
    }

    // The SDK closes the affected views on a real session change. Another
    // window opening this session does not end the lifetime of our picker.
    fn closed(&mut self, _: &mut Host, view: &str) {
        self.views.remove(view);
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
        // A cross-provider change can be queued locally before Core owns a
        // pending model setting. The popup already hides the old controls;
        // don't apply a click from them to the provider that is still active.
        if self.queued.is_some() && (action == "effort" || action.starts_with("setting:")) {
            return Ok(());
        }
        match action {
            "escape" => host.close_popup(),
            "model" => {
                let target = settings::changed_model_value(host, value);
                if Self::busy(host)
                    && (self.queued.is_some()
                        || value.opt_str("provider").is_some_and(|p| {
                            settings::config(host).at("model").opt_str("provider") != Some(p)
                        }))
                {
                    // A cross-provider switch rebinds the adapter. Core only
                    // admits this while idle. Clicking the live row cancels.
                    self.queued = target.cloned();
                } else {
                    self.queued = None;
                    if let Some(value) = target {
                        self.write_model(host, value.clone())?;
                    }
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
                    && settings::can_change_extra(host, id, value)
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

#[cfg(test)]
fn badge(host: &Host) -> (Value, Vec<String>, bool) {
    selected_badge(settings::model_selection(host))
}

fn selected_badge(selection: settings::ModelSelection<'_>) -> (Value, Vec<String>, bool) {
    let source = selection.source;
    let pending = selection.pending();
    let selected = selection.current.as_ref();
    let catalog_notice = settings::catalog_error(source)
        .map(|_| settings::catalog_problem_title(settings::model_menu(&selection).is_some()));
    let error = catalog_notice.is_some();
    let hidden = selected.is_none() && !error && !settings::has_badge_source(&selection);
    let effort = selection.badge_effort();
    let text = badge_label(selected.map(|model| model.name), effort);
    let mut lines = vec![format!("Профиль {}", source.config().str("profile"))];
    if pending {
        lines.push(
            if selection.queued {
                "После завершения ответа"
            } else {
                "Переключаем модель"
            }
            .into(),
        );
        if let Some(default) = effort {
            lines.push(format!("По умолчанию: {default}"));
        }
    }
    if let Some(notice) = catalog_notice {
        lines.push(notice.into());
    }
    if let Some(provider) = selected.and_then(|m| m.provider) {
        lines.push(format!("Провайдер: {provider}"));
    }
    let text = if selection.queued {
        Cow::Owned(format!("→ {text}"))
    } else {
        text
    };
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
