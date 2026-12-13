mod cache;
mod model;
mod presentation;
mod settings;

use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, run, ui};
use ui::Node as _;

use settings::Visibility;

#[derive(Default)]
struct Plan {
    current_popup: presentation::CurrentPopup,
    current: model::CurrentTool,
    always: cache::Cache,
    compacted_entries: Option<(u64, u64)>,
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

impl Plan {
    fn compact_inputs(&mut self, snapshot: u64, revision: u64, entries: &mut [Value]) {
        let start = match self.compacted_entries {
            Some(prev) if prev == (snapshot, revision) => return,
            // Resolving or finishing a live tool replaces its whole row,
            // including the original args. Revisit only the tail on a splice.
            Some((epoch, _)) if epoch == snapshot => entries.len().saturating_sub(1),
            // A fresh snapshot can contain resolved calls anywhere.
            _ => 0,
        };
        model::compact_plan_inputs(&mut entries[start..]);
        self.compacted_entries = Some((snapshot, revision));
    }
}

impl Extension for Plan {
    fn project_session_state() -> Option<fn(&mut Value)> {
        Some(cache::project_session_state)
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        // Only mounted badges and popups consume a plan. Rebinding a view
        // to a demo or settings page must release its old shared lookup.
        if !matches!(surface, Surface::Badge | Surface::Popup) {
            self.always.release(view);
            let root = match surface {
                Surface::Preview => presentation::details(presentation::DEMO),
                Surface::Page => settings::page(settings::visibility(host.preferences())),
                _ => ui::stack(Vec::new()),
            };
            host.show(view, root);
            return Ok(());
        }

        let entries = host.mounted_entries_epoch();
        self.compact_inputs(host.mounted_snapshot_epoch(), entries, &mut host.entries);
        let always = settings::visibility(host.preferences()) == Visibility::Always;
        if let Some(cache) = self.always.for_view(view, always) {
            match (surface, cache.always(host)) {
                (Surface::Badge, Ok(plan)) => {
                    let title = plan.map(|plan| plan.summary());
                    show_badge(host, view, title.as_deref(), Vec::new());
                }
                (Surface::Badge, Err(message)) => {
                    show_badge(host, view, Some(UNAVAILABLE), vec![message.to_owned()]);
                }
                (_, Ok(Some(plan))) => {
                    let root = plan.popup_root(|snapshot| presentation::details(&snapshot.steps));
                    host.show_shared_root(view, root);
                }
                (_, Ok(None)) => host.show(view, ui::stack(Vec::new())),
                (_, Err(message)) => host.show(view, unavailable_details(message)),
            }
        } else {
            let running = host
                .state
                .as_ref()
                .is_some_and(|state| !state.at("execution").at("active").is_null());
            let turn = self.current.find(&host.entries, entries, running);
            if surface == Surface::Badge {
                show_badge(host, view, turn.summary().as_deref(), Vec::new());
            } else {
                let root = self.current_popup.root(entries, running, || {
                    turn.snapshot().map_or_else(
                        || ui::stack(Vec::new()),
                        |plan| presentation::details(plan.steps),
                    )
                });
                host.show_shared_root(view, root);
            }
        }
        Ok(())
    }

    fn session_changed(&mut self, _: &mut Host) {
        self.compacted_entries = None;
        self.current = model::CurrentTool::default();
        self.current_popup = presentation::CurrentPopup::default();
        self.always.clear();
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.always.release(view);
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
