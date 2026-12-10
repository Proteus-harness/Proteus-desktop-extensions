mod cache;
mod model;
mod presentation;
mod settings;

use std::collections::HashSet;

use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, run, ui};
use ui::Node as _;

use model::Visibility;

#[derive(Default)]
struct Plan {
    current: model::CurrentTool,
    always: cache::Cache,
    // Cache ownership follows the live views, not whichever window rendered last.
    always_views: HashSet<String>,
}

impl Plan {
    fn set_always_view(&mut self, view: &str, always: bool) {
        if always {
            if !self.always_views.contains(view) {
                self.always_views.insert(view.to_owned());
            }
        } else if self.always_views.remove(view) && self.always_views.is_empty() {
            self.always.clear();
        }
    }
}

const UNAVAILABLE: &str = "План недоступен";

fn unavailable_details(message: &str) -> Value {
    ui::stack(vec![
        ui::note(message),
        ui::button("Повторить", "retry_plan").with("icon", "refresh-cw"),
    ])
}

fn show_badge(host: &mut Host, view: &str, title: Option<String>) {
    if let Some(title) = title {
        host.badge(
            view,
            &title,
            Vec::new(),
            Some(proteus_extension::json!({
                "type":"text", "icon":true, "text":title, "tone":"muted"
            })),
        );
    } else {
        host.hide_badge(view, "План");
    }
}

impl Extension for Plan {
    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        if surface == Surface::Preview {
            self.set_always_view(view, false);
            // The host opens this only on demand. It owns no retained data and
            // never reads entries, session state, preferences, or the server.
            host.show(view, presentation::details(presentation::DEMO));
            return Ok(());
        }
        let visibility = settings::visibility(host.preferences());
        self.set_always_view(
            view,
            visibility == Visibility::Always && matches!(surface, Surface::Badge | Surface::Popup),
        );
        match surface {
            Surface::Page => {
                host.show(view, settings::page(visibility));
            }
            Surface::Badge | Surface::Popup => {
                if visibility != Visibility::Always {
                    let running = host
                        .state
                        .as_ref()
                        .is_some_and(|state| !state.at("execution").at("active").is_null());
                    let tool =
                        self.current
                            .find(&host.entries, host.session_event_epoch(), running);
                    if surface == Surface::Badge {
                        show_badge(host, view, model::current_summary(tool, running));
                    } else {
                        let root = model::current_turn(tool, running).map_or_else(
                            || ui::stack(Vec::new()),
                            |plan| presentation::details(plan.steps),
                        );
                        host.show(view, root);
                    }
                    return Ok(());
                }
                let snapshot = match self.always.always(host) {
                    Ok(snapshot) => snapshot,
                    Err(message) => {
                        if surface == Surface::Badge {
                            host.badge(
                                view,
                                UNAVAILABLE,
                                vec![message.to_owned()],
                                Some(proteus_extension::json!({
                                    "type":"text", "icon":true, "text":UNAVAILABLE, "tone":"muted"
                                })),
                            );
                        } else {
                            host.show(view, unavailable_details(message));
                        }
                        return Ok(());
                    }
                };
                match surface {
                    Surface::Badge => {
                        show_badge(host, view, snapshot.map(model::Snapshot::summary))
                    }
                    _ => {
                        if let Some(root) = self
                            .always
                            .popup_root(|plan| presentation::details(&plan.steps))
                        {
                            host.show_shared_root(view, root);
                        } else {
                            host.show(view, ui::stack(Vec::new()));
                        }
                    }
                }
            }
            _ => host.show(view, ui::stack(Vec::new())),
        }
        Ok(())
    }

    fn session_changed(&mut self, _: &mut Host) {
        self.current = model::CurrentTool::default();
        self.always.clear();
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.set_always_view(view, false);
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if action == "retry_plan" && host.surface(view) == Some(Surface::Popup) {
            if settings::visibility(host.preferences()) == Visibility::Always {
                // The SDK rerenders this process's open surfaces after the
                // action. Their shared cache admits exactly one new read.
                self.always.retry();
            }
            return Ok(());
        }
        if host.surface(view) != Some(Surface::Page) {
            return Ok(());
        }
        match action {
            "visibility" => {
                if let Some(mode) = value.as_str().and_then(Visibility::parse) {
                    settings::save(host, mode)?;
                }
            }
            "reset_visibility" => {
                host.set_visual_preference("visibility", None)?;
            }
            _ => {}
        }
        Ok(())
    }
}

fn main() {
    run(Plan::default());
}

#[cfg(test)]
mod tests;
