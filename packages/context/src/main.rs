mod view;
mod window;

use std::io;
use std::sync::{Arc, Weak};

use proteus_extension::ui::{Node, badge_preview, metric_badge, muted, stack};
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
    /// Share the rendered view without retaining it after its last mount.
    popup_root: Option<(String, Weak<Value>)>,
}

impl Extension for Context {
    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        match surface {
            Surface::Preview => {
                let (_, face) = usage_face(
                    host,
                    PREVIEW_USED.into(),
                    PREVIEW_MAXIMUM.into(),
                    Some(PREVIEW_TRIGGER.into()),
                );
                let body = self.map(host, &preview_snapshot());
                host.show(view, badge_preview(host, face, body));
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
    fn map(&self, host: &Host, snapshot: &Value) -> Value {
        stack(view::render(snapshot, host.has_feature(OPTIONAL_LEGEND))).with("gap", "medium")
    }

    fn popup(&mut self, host: &Host, view: &str) -> Result<Arc<Value>> {
        let Some(session) = host.session.as_deref() else {
            return Ok(Arc::new(muted("Сессия не открыта.")));
        };
        // The view follows the window usage the session reports. Unchanged
        // mounted popups share the rendered root rather than rebuilding it.
        let usage = host.state.as_ref().map(|state| state.at("context"));
        if let Some((known, weak)) = &self.popup_root {
            match weak.upgrade() {
                Some(root) if host.is_shown(view) && key_matches(known, session, usage) => {
                    return Ok(root);
                }
                // No mounted view can reuse the old key, even if the next read fails.
                None => self.popup_root = None,
                Some(_) => {}
            }
        }
        // A new view still fetches, even if a previous popup used the same key.
        let snapshot = host.api("/context", &[])?;
        let root = Arc::new(self.map(host, &snapshot));
        let key = match usage {
            Some(usage) => format!("{session}\n{usage}"),
            None => format!("{session}\n"),
        };
        self.popup_root = Some((key, Arc::downgrade(&root)));
        Ok(root)
    }
}

fn key_matches(known: &str, session: &str, usage: Option<&Value>) -> bool {
    let Some(saved_usage) = known
        .strip_prefix(session)
        .and_then(|suffix| suffix.strip_prefix('\n'))
    else {
        return false;
    };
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
    fn borrowed_key_requires_exact_delimiter_and_usage() {
        let stored = "/путь\nchild\nnull";
        assert!(key_matches(stored, "/путь\nchild", Some(&Value::Null)));
        assert!(!key_matches(stored, "/путь", Some(&Value::Null)));
        assert!(!key_matches(stored, "/путь\nchild", None));
        assert!(key_matches("/путь\nchild\n", "/путь\nchild", None));
    }

    #[test]
    fn borrowed_key_keeps_compact_json_identity() {
        let session = "/saved/session";
        let candidates = [
            Value::Null,
            json!({"used":0.0,"max":100,"unknown":["☕\n",null,{"nested":1}]}),
            json!({"used":-0.0,"max":100,"unknown":["☕\n",null,{"nested":1}]}),
            json!({"max":100,"used":0.0,"unknown":["☕\n",null,{"nested":1}]}),
            json!({}),
            json!(""),
        ];
        for stored in &candidates {
            let key = format!("{session}\n{stored}");
            for usage in &candidates {
                assert_eq!(
                    key_matches(&key, session, Some(usage)),
                    stored.to_string() == usage.to_string(),
                );
            }
            assert!(!key_matches(&format!("{key} "), session, Some(stored)));
        }
    }
}

fn main() {
    run(Context::default());
}
