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
        model::discard_shadowed_arguments(&mut entries[start..]);
        self.compacted_entries = Some((snapshot, revision));
    }
}

impl Extension for Plan {
    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        // The tool projection and execution are Plan's only session inputs.
        // Do not park the catalog, pending requests, and unrelated activity in
        // this process when the SDK switches to another mounted session.
        if let Some(Value::Object(state)) = &mut host.state {
            state.retain(|name, _| name == "execution");
        }
        if surface == Surface::Preview {
            self.always.release(view);
            // The host opens this only on demand. It owns no retained data and
            // never reads entries, session state, preferences, or the server.
            host.show(view, presentation::details(presentation::DEMO));
            return Ok(());
        }
        if matches!(surface, Surface::Badge | Surface::Popup) {
            self.compact_inputs(
                host.mounted_snapshot_epoch(),
                host.mounted_entries_epoch(),
                &mut host.entries,
            );
        }
        let visibility = settings::visibility(host.preferences());
        let always = self.always.for_view(
            view,
            visibility == Visibility::Always && matches!(surface, Surface::Badge | Surface::Popup),
        );
        match surface {
            Surface::Page => {
                host.show(view, settings::page(visibility));
            }
            Surface::Badge | Surface::Popup => {
                let Some(always) = always else {
                    let running = host
                        .state
                        .as_ref()
                        .is_some_and(|state| !state.at("execution").at("active").is_null());
                    let turn =
                        self.current
                            .find(&host.entries, host.mounted_entries_epoch(), running);
                    if surface == Surface::Badge {
                        show_badge(host, view, turn.summary());
                    } else {
                        let root =
                            self.current_popup
                                .root(host.mounted_entries_epoch(), running, || {
                                    turn.snapshot().map_or_else(
                                        || ui::stack(Vec::new()),
                                        |plan| presentation::details(plan.steps),
                                    )
                                });
                        host.show_shared_root(view, root);
                    }
                    return Ok(());
                };
                let plan = match always.always(host) {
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
                    Surface::Badge => show_badge(host, view, plan.map(|plan| plan.summary())),
                    _ => {
                        if let Some(plan) = plan {
                            let root =
                                plan.popup_root(|snapshot| presentation::details(&snapshot.steps));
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
