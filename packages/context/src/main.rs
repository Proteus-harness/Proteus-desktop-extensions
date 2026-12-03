mod view;
mod window;

use std::io;
use std::sync::Arc;

use proteus_extension::ui::{Node, badge_preview, metric_badge, muted, stack};
use proteus_extension::{
    Extension, Host, Result, Surface, Value, ValueExt, bail, json, run, tokens,
};

const HIDE_BY_DEFAULT: bool = false;
const PREVIEW_USED: u32 = 18_400;
const PREVIEW_MAXIMUM: u32 = 64_000;
const PREVIEW_TRIGGER: u32 = 56_000;

#[derive(Default)]
struct Context {
    /// The rendered view with the session and window usage it was read for.
    popup_root: Option<(String, Arc<Value>)>,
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
                let body = stack(view::render(&preview_snapshot())).with("gap", "medium");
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
            // History, tool results and provider cache details can change
            // even when the composer badge's window counters are identical.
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
            vec!["Появится после первого запроса к модели.".into()],
            None,
            metric_badge::hide_when_empty(host, HIDE_BY_DEFAULT),
        );
        return;
    };
    let trigger = usage.f64("trigger");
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
    let percent = (used / maximum * 100.).min(100.);
    let tone = match trigger {
        Some(trigger) if used >= trigger => "danger",
        Some(trigger) if used >= trigger * 0.8 => "warning",
        _ => "muted",
    };
    (percent, metric_badge::ring(host, percent, tone))
}

fn preview_snapshot() -> Value {
    json!({
        "history": {"messages": 12, "user_messages": 4, "assistant_messages": 4, "tool_results": 4, "estimated_tokens": PREVIEW_USED},
        "tools": {"requested": 4, "finished": 4, "failed": 0, "names": ["read_file", "shell"]},
        "diagnostics": [],
        "latest_context": {"chunks": 8, "token_estimate": PREVIEW_USED},
        "latest_usage": {"source": "provider", "phase": "request", "model_provider": "Пример", "model_name": "Модель", "max_input_tokens": PREVIEW_MAXIMUM, "compaction_trigger_tokens": PREVIEW_TRIGGER,
            "actual": {"input_tokens": PREVIEW_USED, "cached_input_tokens": 12000, "cache_creation_input_tokens": 0},
            "categories": [{"name":"instructions","tokens":2400},{"name":"messages","tokens":12000},{"name":"tool_results","tokens":4000}]},
        "latest_compaction": {"status": "Готово", "summary_present": true, "report": {"changed": true, "input_messages": 24, "output_messages": 12, "original_token_estimate": 32000, "output_token_estimate": PREVIEW_USED}}
    })
}

impl Context {
    fn popup(&mut self, host: &Host, view: &str) -> Result<Arc<Value>> {
        let Some(session) = host.session.as_deref() else {
            return Ok(Arc::new(muted("Сессия не открыта.")));
        };
        // The view follows the window usage the session reports. Unchanged
        // mounted popups share the rendered root rather than rebuilding it.
        let usage = host.state.as_ref().map(|state| state.at("context"));
        if host.is_shown(view)
            && let Some((known, root)) = &self.popup_root
            && key_matches(known, session, usage)
        {
            return Ok(Arc::clone(root));
        }
        // A new view still fetches, even if a previous popup used the same key.
        let snapshot = host.api("/context", &[])?;
        let root = Arc::new(stack(view::render(&snapshot)).with("gap", "medium"));
        let key = match usage {
            Some(usage) => format!("{session}\n{usage}"),
            None => format!("{session}\n"),
        };
        self.popup_root = Some((key, Arc::clone(&root)));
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
