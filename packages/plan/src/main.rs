mod cache;
mod model;
mod presentation;
mod settings;

use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, run, ui};
use ui::Node as _;

use settings::Visibility;

#[derive(Default)]
struct Plan {
    mounted: MountedEntries,
    always: cache::Cache,
}

// Row positions, counts and popup all belong to the same mounted revision.
#[derive(Default)]
struct MountedEntries {
    version: Option<(u64, u64)>,
    current: model::CurrentTool,
    popup: cache::MountedPopup<bool>,
}

const UNAVAILABLE: &str = "План недоступен";

fn unavailable_details(message: &str) -> Value {
    ui::stack(vec![
        ui::note(message),
        ui::button("Повторить", "retry_plan").with("icon", "refresh-cw"),
    ])
}

fn show_badge(host: &Host, view: &str, title: Option<&str>, lines: Vec<String>) {
    if let Some(title) = title {
        host.badge(
            view,
            title,
            lines,
            Some(proteus_extension::json!({
                "type":"text", "icon":true, "text":title, "tone":"muted"
            })),
        );
    } else {
        host.hide_badge(view, "План");
    }
}

impl MountedEntries {
    fn prepare(&mut self, snapshot: u64, revision: u64) {
        if self.version == Some((snapshot, revision)) {
            return;
        }
        *self = Self {
            version: Some((snapshot, revision)),
            ..Self::default()
        };
    }
}

impl Extension for Plan {
    fn project_session_state() -> Option<fn(&mut Value)> {
        Some(cache::project_session_state)
    }

    fn project_session_entries() -> Option<fn(&mut [Value])> {
        Some(model::compact_plan_inputs)
    }

    fn ignores_projected_null_tail() -> bool {
        // Both readers use only plan rows and indexed user-turn boundaries.
        // Appending/removing placeholders after them changes neither.
        true
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        // Only mounted badges and popups consume a plan. Rebinding a view
        // to a demo or settings page must release its old shared lookup.
        if !matches!(surface, Surface::Badge | Surface::Popup) {
            self.always.release(host, view);
            let root = match surface {
                Surface::Preview => presentation::details(presentation::DEMO),
                Surface::Page => settings::page(settings::visibility(host.preferences())),
                _ => ui::stack(Vec::new()),
            };
            host.show(view, root);
            return Ok(());
        }

        let snapshot = host.mounted_snapshot_epoch();
        let revision = host.mounted_entries_epoch();
        self.mounted.prepare(snapshot, revision);
        let always = settings::visibility(host.preferences()) == Visibility::Always;
        if always {
            let Some(saved) = self.always.read_mounted(host, view) else {
                // Passive refresh keeps a confirmed plan visible. An explicit
                // retry retires the old error and its button in every popup.
                if surface == Surface::Popup
                    && (!host.is_shown(view) || self.always.is_manual_retry())
                {
                    host.show(view, ui::loading("Загрузка плана…"));
                }
                return Ok(());
            };
            match (surface, saved) {
                (Surface::Badge, Ok(plan)) => {
                    let title = plan.map(|plan| plan.summary());
                    show_badge(host, view, title.as_deref(), Vec::new());
                }
                (Surface::Badge, Err(message)) => {
                    show_badge(host, view, Some(UNAVAILABLE), vec![message.to_owned()]);
                }
                (_, Ok(Some(plan))) => host.show_shared_root(view, plan.popup_root()),
                (_, Ok(None)) => host.show(view, ui::stack(Vec::new())),
                (_, Err(message)) => host.show(view, unavailable_details(message)),
            }
        } else {
            self.always.release(host, view);
            let running = host
                .state
                .as_ref()
                .is_some_and(|state| !state.at("execution").at("active").is_null());
            let turn = self.mounted.current.find(&host.entries, running);
            if surface == Surface::Badge {
                show_badge(host, view, turn.summary().as_deref(), Vec::new());
            } else {
                let root = self.mounted.popup.root(running, || {
                    turn.with_visible_rows(|rows| {
                        presentation::details(model::borrowed_steps(rows))
                    })
                    .unwrap_or_else(|| ui::stack(Vec::new()))
                });
                host.show_shared_root(view, root);
            }
        }
        Ok(())
    }

    fn closed(&mut self, host: &mut Host, view: &str) {
        self.always.release(host, view);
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
        if host.surface(view) == Some(Surface::Page) {
            settings::action(host, action, value)?;
        }
        Ok(())
    }
}

fn main() {
    run(Plan::default());
}

#[cfg(test)]
mod tests;
