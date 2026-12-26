mod context_map;
mod view;
mod window;

use std::io;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use proteus_extension::ui::{Node, badge_preview_with, button, loading, metric_badge, muted, row};
use proteus_extension::{
    ApiError, Extension, Host, HttpPending, Result, Surface, Value, ValueExt, ViewReaders, bail,
    json, run, tokens,
};

const CONTEXT_STATE: &str = "context";
const HIDE_BY_DEFAULT: bool = false;
const OPTIONAL_LEGEND: &str = "widgets.cells.legend.v1";
const PREVIEW_USED: u32 = 18_400;
const PREVIEW_MAXIMUM: u32 = 64_000;
const PREVIEW_TRIGGER: u32 = 56_000;
const RETRY_DELAY: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Context {
    /// The SDK owns one instance per session. A popup or a retry lives only
    /// while at least one view shows it.
    popups: ViewReaders,
    read: Option<PopupRead>,
}

struct PopupRead {
    origin: Option<String>,
    usage: String,
    usage_observation: (u64, bool),
    phase: PopupPhase,
}

enum PopupPhase {
    Reading {
        compact: bool,
        retry: Option<(Arc<Value>, Instant)>,
    },
    Ready(Arc<Value>),
}

impl Extension for Context {
    fn project_session_state() -> Option<fn(&mut Value)> {
        // A snapshot can arrive before any view mounts. Keep the full
        // context subtree for the popup key, not the rest of the session.
        Some(|state| {
            if let Some(state) = state.as_object_mut() {
                state.retain(|key, _| key == CONTEXT_STATE);
            }
        })
    }

    fn session_state_render_key() -> Option<fn(&Value) -> &Value> {
        // The SDK has already narrowed this state to the context subtree.
        // Keep its shape (including a missing vs. explicit null field).
        Some(|state| state)
    }

    fn ordered_render_key() -> bool {
        // Match the popup's existing exact JSON identity for the usage hint.
        true
    }

    fn poll(&self) -> Option<Duration> {
        self.retry_at()
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    fn poll_ready(&self) -> bool {
        self.poll() == Some(Duration::ZERO)
    }

    fn poll_during_input() -> bool {
        true
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        if surface != Surface::Popup {
            self.release_popup(host, view);
            // This timer belongs to a failed popup read, not the live badge
            // state or the settings view. Those still render on input/state changes.
            if host.is_poll_render() && matches!(surface, Surface::Badge | Surface::Page) {
                return Ok(());
            }
        }
        match surface {
            Surface::Preview => {
                let body = view::root(preview_snapshot(), host.has_feature(OPTIONAL_LEGEND));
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
                let root = self.popup(host, view);
                host.show_shared_root(view, root);
            }
            Surface::Badge => present(host, view),
            _ => bail!("Unsupported Context surface"),
        }
        Ok(())
    }

    fn event(&mut self, host: &mut Host, event: &str) {
        if matches!(event, "session_opened" | "run_settled") {
            self.invalidate(host, false);
        }
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Page) {
            metric_badge::action(host, action, value, HIDE_BY_DEFAULT, true)?;
        } else if host.surface(view) == Some(Surface::Popup)
            && action == "refresh"
            && self.retry_at().is_some()
        {
            // Only the failed report owns the retry button. An older click
            // must not discard a successful report or restart a pending read.
            self.invalidate(host, true);
        }
        Ok(())
    }

    fn closed(&mut self, host: &mut Host, view: &str) {
        self.release_popup(host, view);
    }
}

fn context_hint(host: &Host) -> Option<&Value> {
    host.state.as_ref().map(|state| state.at(CONTEXT_STATE))
}

// A compact report can be useful even when the window size is unknown.
// The badge additionally needs the positive maximum before showing a ring.
fn hinted_usage(hint: &Value) -> Option<f64> {
    hint.f64("used").filter(|used| *used >= 0.)
}

fn present(host: &Host, view: &str) {
    let usage = context_hint(host).unwrap_or(&Value::Null);
    let used = hinted_usage(usage);
    let maximum = usage.f64("max").filter(|max| *max > 0.);
    let Some(used) = used else {
        host.send_badge(
            view,
            "Context",
            vec!["Нет данных о расходе токенов.".into()],
            None,
            metric_badge::hide_when_empty(host, HIDE_BY_DEFAULT),
        );
        return;
    };
    let trigger = usage.f64("trigger").filter(|limit| *limit > 0.);
    let mut lines = Vec::new();
    let (title, face) = if let Some(maximum) = maximum {
        let (percent, face) = usage_face(host, used, maximum, trigger);
        lines.push(format!(
            "Занято {} из {}",
            tokens(Some(used)),
            tokens(Some(maximum))
        ));
        (format!("Context: {percent:.0}%"), Some(face))
    } else {
        // Never invent a capacity or present an absolute count as a percentage.
        // Older clients keep the normal icon with the exact count on hover.
        lines.push(format!(
            "Занято {} токенов",
            proteus_extension::exact(Some(used as i64))
        ));
        lines.push("Размер окна контекста неизвестен".into());
        let face = host
            .has_feature("surfaces.badge.count.v1")
            .then(|| json!({"type":"count","value":used as u32}));
        ("Контекст".to_owned(), face)
    };
    if let Some(trigger) = trigger {
        lines.push(format!("Автокомпакт при {}", tokens(Some(trigger))));
    }
    host.badge(view, &title, lines, face);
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
    fn retry_at(&self) -> Option<Instant> {
        let PopupPhase::Reading { retry, .. } = &self.read.as_ref()?.phase else {
            return None;
        };
        retry.as_ref().map(|(_, at)| *at)
    }

    fn invalidate(&mut self, host: &Host, manual: bool) {
        host.invalidate_http_reads();
        if manual || self.retry_at().is_none() {
            self.read = None;
        }
    }

    fn release_popup(&mut self, host: &Host, view: &str) {
        if self.popups.release(view) {
            self.invalidate(host, true);
        }
    }

    fn popup(&mut self, host: &Host, view: &str) -> Arc<Value> {
        if host.session.as_deref().is_none_or(str::is_empty) {
            self.release_popup(host, view);
            return Arc::new(muted("Сессия не открыта."));
        }
        self.popups.acquire(host, view);
        let origin = host.server.as_ref().map(|server| &server.origin);
        let usage = context_hint(host);
        // The SDK advances this epoch before replacing the session state.
        // A config-only reply can create state before a snapshot but cannot
        // change its context field, so track presence separately.
        let observation = (host.session_event_epoch(), usage.is_some());
        if self.read.as_ref().is_none_or(|read| {
            read.origin.as_ref() != origin
                || (read.usage_observation != observation && !key_matches(&read.usage, usage))
        }) {
            host.invalidate_http_reads();
            let compact = usage.and_then(hinted_usage).is_some();
            // Same-server backoff survives a new hint, but the next read uses
            // the new hint's route rather than the old fallback choice.
            let retry = self.read.take().and_then(|read| match read.phase {
                PopupPhase::Reading { retry, .. } if read.origin.as_ref() == origin => retry,
                _ => None,
            });
            self.read = Some(PopupRead {
                origin: origin.cloned(),
                usage: usage.map(ToString::to_string).unwrap_or_default(),
                usage_observation: observation,
                phase: usage
                    .and_then(|hint| inline_report(hint, host.has_feature(OPTIONAL_LEGEND)))
                    .map(|root| PopupPhase::Ready(Arc::new(root)))
                    .unwrap_or(PopupPhase::Reading { compact, retry }),
            });
        }
        let read = self.read.as_mut().unwrap();
        read.usage_observation = observation;
        read.root(host)
    }
}

// A current host ships the chart with its badge sample. Older hosts only
// supply a number; without provenance we must not label it as measured.
fn inline_report(hint: &Value, legend: bool) -> Option<Value> {
    let breakdown = hint.get("breakdown")?;
    let estimated = breakdown.get("estimated")?.as_bool()?;
    let categories = breakdown.get("categories")?.as_array()?;
    let used = hint.i64("used").filter(|n| *n >= 0)?;
    let mut usage = json!({
        "max_input_tokens":hint.at("max"),
        "compaction_trigger_tokens":hint.at("trigger"),
        "categories":categories,
    });
    if estimated {
        usage["estimated_input_tokens"] = used.into()
    } else {
        usage["actual"] = json!({"input_tokens":used})
    };
    Some(view::root(json!({"latest_usage":usage}), legend))
}

impl PopupRead {
    fn root(&mut self, host: &Host) -> Arc<Value> {
        let (compact, retry) = match &mut self.phase {
            PopupPhase::Ready(root) => return Arc::clone(root),
            PopupPhase::Reading { compact, retry } => (compact, retry),
        };
        if let Some((root, at)) = retry
            && Instant::now() < *at
        {
            return Arc::clone(root);
        }
        match Self::snapshot(host, compact) {
            Ok((snapshot, report)) => {
                // Once projected, this session's views only need the root.
                host.invalidate_http_reads();
                let root =
                    Arc::new(report.shared_root(snapshot, host.has_feature(OPTIONAL_LEGEND)));
                self.phase = PopupPhase::Ready(Arc::clone(&root));
                root
            }
            Err(error) if error.is::<HttpPending>() => {
                *retry = None;
                static LOADING: LazyLock<Arc<Value>> =
                    LazyLock::new(|| Arc::new(loading("Загрузка контекста…")));
                Arc::clone(&LOADING)
            }
            Err(error) => {
                let root = Arc::new(row(vec![
                    muted(format!("Не удалось получить контекст: {error}")),
                    button("Повторить", "refresh").with("icon", "refresh-cw"),
                ]));
                let failed = (Arc::clone(&root), Instant::now() + RETRY_DELAY);
                *retry = Some(failed);
                root
            }
        }
    }

    /// Legacy hints without a chart still pick the Core report route.
    fn snapshot(host: &Host, compact: &mut bool) -> Result<(Arc<Value>, view::Report)> {
        if *compact {
            match host.deferred_context_report(true) {
                Ok(snapshot) => {
                    // An older server may have sent a full report already.
                    let report = view::Report::read(&snapshot);
                    if snapshot.get("history").is_some() || report.has_usage() {
                        return Ok((snapshot, report));
                    }
                }
                Err(error) => {
                    // Only an unsupported route falls back. Pending, network
                    // and server failures retain their original meaning.
                    if !error
                        .downcast_ref::<ApiError>()
                        .is_some_and(|error| matches!(error.status, 400 | 404))
                    {
                        return Err(error);
                    }
                }
            }
            // Stay on this route while it is pending. The compact reply may
            // expire in the SDK before a slow full response arrives.
            *compact = false;
        }
        host.deferred_context_report(false).map(|snapshot| {
            let report = view::Report::read(&snapshot);
            (snapshot, report)
        })
    }
}

#[cfg(test)]
thread_local! {
    static KEY_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn key_matches(saved_usage: &str, usage: Option<&Value>) -> bool {
    #[cfg(test)]
    KEY_COMPARISONS.with(|count| count.set(count.get() + 1));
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
    fn first_open_without_server_matches_the_report_and_tracks_equal_total_changes() {
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        let mut extension = Context::default();
        assert!(inline_report(&json!({"used":25,"max":100}), false).is_none());
        for estimated in [false, true] {
            let categories = json!([{"name":"messages","tokens":25}]);
            let hint = json!({"used":25,"max":100,"trigger":80,"breakdown":{"categories":categories,"estimated":estimated}});
            host.state = Some(json!({"context":hint}));
            let mut raw = json!({"max_input_tokens":100,"compaction_trigger_tokens":80,"categories":categories});
            if estimated {
                raw["estimated_input_tokens"] = 25.into()
            } else {
                raw["actual"] = json!({"input_tokens":25})
            };
            let expected = view::root(json!({"latest_usage":raw}), false);
            let first = extension.popup(&host, "left");
            assert_eq!(first.as_ref(), &expected);
            extension.release_popup(&host, "left");
            assert_eq!(extension.popup(&host, "left").as_ref(), &expected);
            extension.release_popup(&host, "left");
        }
    }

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
    fn sibling_popup_renders_do_not_repeat_the_same_hint_comparison() {
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        host.state = Some(json!({"context":{"used":25,"max":100,"extra":"x".repeat(256 * 1024)}}));
        let mut extension = Context::default();
        let ready = Arc::new(json!({"report":25}));
        extension.popup(&host, "left");
        extension.read.as_mut().unwrap().phase = PopupPhase::Ready(Arc::clone(&ready));

        KEY_COMPARISONS.with(|count| count.set(0));
        for _ in 0..128 {
            assert!(Arc::ptr_eq(&extension.popup(&host, "left"), &ready));
            assert!(Arc::ptr_eq(&extension.popup(&host, "right"), &ready));
        }
        let checks = KEY_COMPARISONS.with(std::cell::Cell::get);
        eprintln!("same snapshot, 256 popup renders: {checks} comparisons");
        assert_eq!(checks, 0);
    }

    #[test]
    fn same_epoch_config_state_preserves_missing_vs_null_hint() {
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        let mut extension = Context::default();
        extension.popup(&host, "left");
        assert_eq!(extension.read.as_ref().unwrap().usage, "");

        host.state = Some(json!({}));
        extension.popup(&host, "left");
        assert_eq!(extension.read.as_ref().unwrap().usage, "null");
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
