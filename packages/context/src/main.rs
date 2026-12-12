mod view;
mod window;

use std::io;
use std::sync::{Arc, Weak};

use proteus_extension::ui::{badge_preview_with, metric_badge, muted};
use proteus_extension::{
    Extension, Host, Result, Surface, Value, ValueExt, bail, json, run, tokens,
};

const HIDE_BY_DEFAULT: bool = false;
const OPTIONAL_LEGEND: &str = "widgets.cells.legend.v1";
const PREVIEW_USED: u32 = 18_400;
const PREVIEW_MAXIMUM: u32 = 64_000;
const PREVIEW_TRIGGER: u32 = 56_000;

#[derive(Default)]
struct Context {
    /// The SDK owns one Context per session; only usage belongs in the key.
    popup_root: Option<(String, Weak<Value>)>,
}

impl Extension for Context {
    fn project_session_state() -> Option<fn(&mut Value)> {
        // A snapshot can arrive before any view mounts. Keep the full
        // context subtree for the popup key, not the rest of the session.
        Some(|state| {
            if let Some(state) = state.as_object_mut() {
                state.retain(|key, _| key == "context");
            }
        })
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        match surface {
            Surface::Preview => {
                let body =
                    view::Report::read(preview_snapshot()).root(host.has_feature(OPTIONAL_LEGEND));
                let root = badge_preview_with(host, body, || {
                    usage_face(
                        host,
                        PREVIEW_USED.into(),
                        PREVIEW_MAXIMUM.into(),
                        Some(PREVIEW_TRIGGER.into()),
                    )
                    .1
                });
                host.show(view, root);
            }
            Surface::Page => host.show(view, metric_badge::page(host, HIDE_BY_DEFAULT, true)),
            Surface::Popup => {
                let root = self.popup(host, view)?;
                host.show_shared_root(view, root);
            }
            Surface::Badge => present(host, view),
            _ => bail!("Unsupported Context surface"),
        }
        Ok(())
    }

    fn event(&mut self, _: &mut Host, event: &str) {
        if event == "run_settled" {
            self.popup_root = None;
        }
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Page) {
            metric_badge::action(host, action, value, HIDE_BY_DEFAULT, true)?;
        }
        Ok(())
    }
}

fn present(host: &Host, view: &str) {
    let usage = host.state.as_ref().unwrap_or(&Value::Null).at("context");
    let used = usage.f64("used").filter(|used| *used >= 0.);
    let maximum = usage.f64("max").filter(|max| *max > 0.);
    let Some((used, maximum)) = used.zip(maximum) else {
        host.send_badge(
            view,
            "Context",
            vec!["Нет данных о расходе токенов или размере окна контекста.".into()],
            None,
            metric_badge::hide_when_empty(host, HIDE_BY_DEFAULT),
        );
        return;
    };
    let trigger = usage.f64("trigger").filter(|limit| *limit > 0.);
    let (percent, face) = usage_face(host, used, maximum, trigger);
    let mut lines = vec![format!(
        "Занято {} из {}",
        tokens(Some(used)),
        tokens(Some(maximum))
    )];
    if let Some(trigger) = trigger {
        lines.push(format!("Автокомпакт при {}", tokens(Some(trigger))));
    }
    host.badge(view, &format!("Context: {percent:.0}%"), lines, Some(face));
}

fn usage_face(host: &Host, used: f64, maximum: f64, trigger: Option<f64>) -> (f64, Value) {
    let percent = window::percent_of(used, maximum);
    let tone = match trigger {
        Some(trigger) if used >= trigger => "danger",
        Some(trigger) if used >= trigger * 0.8 => "warning",
        _ => "muted",
    };
    (percent, metric_badge::ring(host, percent.min(100.), tone))
}

fn preview_snapshot() -> Value {
    json!({
        "latest_usage": {"max_input_tokens": PREVIEW_MAXIMUM,
            "compaction_trigger_tokens": PREVIEW_TRIGGER, "actual": {"input_tokens": PREVIEW_USED},
            "categories": [{"name":"instructions","tokens":2400},
                {"name":"messages","tokens":12000},{"name":"tool_results","tokens":4000}]}
    })
}

impl Context {
    fn popup(&mut self, host: &Host, view: &str) -> Result<Arc<Value>> {
        if host.session.is_none() {
            return Ok(Arc::new(muted("Сессия не открыта.")));
        }
        // The view follows the window usage the session reports. Unchanged
        // mounted popups share the rendered root rather than rebuilding it.
        let usage = host.state.as_ref().map(|state| state.at("context"));
        if let Some((known, weak)) = &self.popup_root {
            match weak.upgrade() {
                Some(root) if host.is_shown(view) && key_matches(known, usage) => {
                    return Ok(root);
                }
                // No mounted view can reuse the old key, even if the next read fails.
                None => self.popup_root = None,
                Some(_) => {}
            }
        }
        // A new view still fetches, even if a previous popup used the same key.
        let report = popup_report(host, usage)?;
        let root = Arc::new(report.root(host.has_feature(OPTIONAL_LEGEND)));
        let key = usage.map(ToString::to_string).unwrap_or_default();
        self.popup_root = Some((key, Arc::downgrade(&root)));
        Ok(root)
    }
}

/// The session hint chooses the inexpensive request, never the displayed
/// value. Keep the full report for its history-only fallback when needed.
fn popup_report(host: &Host, hint: Option<&Value>) -> Result<view::Report> {
    if hint
        .and_then(|state| state.f64("used"))
        .is_some_and(|used| used >= 0.)
    {
        match host.api("/context", &[("view", "usage")]) {
            Ok(snapshot) => {
                // A server which ignores the parameter returned its full report.
                let complete = snapshot.get("history").is_some();
                let report = view::Report::read(snapshot);
                if complete || report.has_window_reading() {
                    return Ok(report);
                }
            }
            // Older routes may reject the query. Do not repeat authorization,
            // transport or server failures against the same endpoint.
            Err(err)
                if !err
                    .downcast_ref::<proteus_extension::ApiError>()
                    .is_some_and(|error| matches!(error.status, 400 | 404)) =>
            {
                return Err(err);
            }
            Err(_) => {}
        }
    }
    host.api("/context", &[]).map(view::Report::read)
}

fn key_matches(saved_usage: &str, usage: Option<&Value>) -> bool {
    let Some(usage) = usage else {
        return saved_usage.is_empty();
    };
    // Use the same compact JSON as the stored key, including field order and
    // the distinction between absent state and a present null context.
    let mut key = KeySuffix(saved_usage.as_bytes());
    serde_json::to_writer(&mut key, usage).is_ok() && key.0.is_empty()
}

struct KeySuffix<'a>(&'a [u8]);

impl io::Write for KeySuffix<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .strip_prefix(bytes)
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod popup_tests {
    use super::*;

    #[test]
    fn keep_only_window_data_even_before_the_first_render() {
        let project = Context::project_session_state().unwrap();
        let mut extension = Context::default();
        let mut host = Host::default();
        for (state, expected) in [
            (None, None),
            (Some(Value::Null), Some(Value::Null)),
            (Some(json!({"config":{}})), Some(json!({}))),
            (
                Some(json!({"context":null,"execution":{}})),
                Some(json!({"context":null})),
            ),
            (
                Some(
                    json!({"config":{"model_options":[{"name":"other"}]}, "pending":{"items":[]},
                "context":{"used":25, "max":100,"custom":"kept"}}),
                ),
                Some(json!({"context":{"used":25, "max":100,"custom":"kept"}})),
            ),
        ] {
            host.state = state;
            if let Some(value) = &mut host.state {
                project(value);
                project(value);
            }
            assert_eq!(host.state, expected);
            for surface in [Surface::Badge, Surface::Page, Surface::Preview] {
                extension.render(&mut host, "view", surface, None).unwrap();
                assert_eq!(host.state, expected);
            }
        }
    }

    #[test]
    fn absent_usage_is_distinct_from_a_null_context() {
        assert!(key_matches("null", Some(&Value::Null)));
        assert!(!key_matches("", Some(&Value::Null)));
        assert!(!key_matches("null", None));
        assert!(key_matches("", None));
    }

    #[test]
    fn borrowed_key_keeps_compact_json_identity() {
        let candidates = [
            Value::Null,
            json!({"used":0.0,"max":100,"unknown":["☕\n",null,{"nested":1}]}),
            json!({"used":-0.0,"max":100,"unknown":["☕\n",null,{"nested":1}]}),
            json!({"max":100,"used":0.0,"unknown":["☕\n",null,{"nested":1}]}),
            json!({}),
            json!(""),
        ];
        for stored in &candidates {
            let key = stored.to_string();
            for usage in &candidates {
                assert_eq!(
                    key_matches(&key, Some(usage)),
                    stored.to_string() == usage.to_string(),
                );
            }
            assert!(!key_matches(&format!("{key} "), Some(stored)));
        }
    }
}

fn main() {
    run(Context::default());
}
