mod performance;
mod sample;
#[path = "../../../support/ordered_visual_choice.rs"]
mod visual_choice;
use performance::Rates;
use visual_choice::Setting;

use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(test)]
use proteus_extension::json;
use proteus_extension::ui::{Node, badge_preview_with, metric_badge, muted, note, stack, text};
use proteus_extension::{
    Extension, Host, Result, Surface, Value, ValueExt, ViewReaders, bail, run,
};
use sample::{Model, Sample, decimal};

const POLL: Duration = Duration::from_secs(2);
const CACHED_USAGE_RETRIES: u8 = 8;
const HIDE_BY_DEFAULT: bool = true;
const PRECISION: Setting<Precision> = Setting {
    key: "precision",
    row: "tps-precision",
    title: "Точность",
    choices: &[
        ("whole", "Целое число", Precision::Whole),
        ("decimal", "Один знак после запятой", Precision::Decimal),
    ],
};

#[derive(Clone, Copy, Default)]
enum Precision {
    #[default]
    Whole,
    Decimal,
}

impl Precision {
    fn rate(self, sample: Option<&Sample>, live: Option<f64>) -> String {
        match live {
            Some(rate) => self.speed("≈", Some(rate)),
            None => self.speed("", sample.map(Sample::rate)),
        }
    }

    fn speed(self, prefix: &str, rate: Option<f64>) -> String {
        let number = match rate {
            Some(rate) => match self {
                Self::Whole => match rate {
                    rate if rate > 0.0 && rate < 0.5 => "<1".into(),
                    rate => format!("{:.0}", rate.round()),
                },
                Self::Decimal => decimal(rate),
            },
            None => "—".into(),
        };
        format!("{prefix}{number} TPS")
    }
}

enum Measurement {
    Loading,
    Loaded(Option<Sample>),
    Unmeasured(&'static str),
    FetchFailed(String),
}

// A readable sample or the reason no sample can be shown, never both.
type Reading<'a> = std::result::Result<&'a Sample, &'a str>;

impl Measurement {
    fn reading(&self, model_selected: bool) -> Reading<'_> {
        match self {
            Self::Loading => Err("Загрузка…"),
            Self::Loaded(None) if model_selected => {
                Err("Появится после завершённого запроса выбранной модели.")
            }
            Self::Loaded(None) => Err("Появится после завершённого запроса."),
            Self::Loaded(Some(sample)) => Ok(sample),
            Self::Unmeasured(message) => Err(message),
            Self::FetchFailed(message) => Err(message),
        }
    }
}

// A new sample request has its full retry budget. After a read, its
// remaining budget belongs to that specific deadline, even while paused.
#[derive(Clone, Copy)]
enum Refresh {
    Requested,
    Waiting { until: Instant, retries: u8 },
}

impl Refresh {
    fn retries(self) -> u8 {
        match self {
            Self::Requested => CACHED_USAGE_RETRIES,
            Self::Waiting { retries, .. } => retries,
        }
    }

    // A temporarily unavailable backend is not a terminal empty measurement.
    // Spend the same small idle budget as an empty cache; active runs already
    // poll, and client refusals never start a new retry.
    fn failure_retries(self, running: bool, status: Option<u16>) -> u8 {
        if !running && matches!(status, Some(500 | 502 | 503 | 504)) {
            self.retries().saturating_sub(1)
        } else {
            0
        }
    }

    fn until_due(self, running: bool) -> Option<Duration> {
        match self {
            Self::Requested => Some(Duration::ZERO),
            Self::Waiting { until, retries } if running || retries > 0 => {
                Some(until.saturating_duration_since(Instant::now()))
            }
            Self::Waiting { .. } => None,
        }
    }

    fn poll_delay(self, running: bool) -> Option<Duration> {
        if matches!(self, Self::Requested) {
            return Some(POLL);
        }
        self.until_due(running)
            .map(|delay| delay.max(Duration::from_millis(50)))
    }
}

#[derive(Default)]
enum Average {
    #[default]
    Requested,
    RetryAt(Instant),
    Retrying,
    Complete(Option<f64>),
}

impl Average {
    fn value(&self) -> Option<f64> {
        match self {
            Self::Complete(value) => *value,
            _ => None,
        }
    }
}

// The SDK already keeps one instance per addressed session.
struct Tps {
    model: Option<Model>,
    measurement: Measurement,
    average: Average,
    running: bool,
    readers: ViewReaders,
    popups: ViewReaders,
    refresh: Refresh,
}

impl Default for Tps {
    fn default() -> Self {
        Self {
            model: None,
            measurement: Measurement::Loading,
            average: Average::Requested,
            running: false,
            readers: ViewReaders::default(),
            popups: ViewReaders::default(),
            refresh: Refresh::Requested,
        }
    }
}

// Only these live surfaces admit a sample read and keep its polling alive.
fn reads_samples(surface: Surface) -> bool {
    matches!(surface, Surface::Badge | Surface::Popup)
}

fn has_running_work(activity: &Value) -> bool {
    activity.i64("running_runs").is_some_and(|count| count > 0)
}

impl Extension for Tps {
    fn session_state_render_key() -> Option<fn(&Value) -> &Value> {
        // The SDK compares this private projection after discarding unrelated
        // chat state. An unchanged sample need not redraw all mounted views.
        Some(|state| state)
    }

    fn session_state_render_compare() -> Option<fn(&Value, &Value) -> bool> {
        Some(performance::same_visible_rates)
    }

    fn poll_during_input() -> bool {
        // Suppressed redraws are not a timer: a stream of unrelated state
        // changes must not delay the next scheduled usage read.
        true
    }

    fn project_session_state() -> Option<fn(&mut Value)> {
        // Snapshots and config replacements can arrive before the first
        // render. Keep the selected model, not the tools and settings catalog.
        Some(|state| {
            if let Some(state) = state.as_object_mut() {
                state.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "config" | "execution" | "activity" | "generation_metrics"
                    )
                });
                // Keep the existing predicates, not the active run's options,
                // diagnostics or exact number of concurrent runs. Projecting
                // again after a config replacement leaves the signals intact.
                for (name, field) in [
                    ("config", "model"),
                    ("execution", "active"),
                    ("activity", "running_runs"),
                ] {
                    let Some(value) = state.get_mut(name) else {
                        continue;
                    };
                    let normalized = match name {
                        "execution" if !value.at(field).is_null() => Some(Value::Bool(true)),
                        "activity" => Some(u8::from(has_running_work(value)).into()),
                        _ => None,
                    };
                    if let Some(fields) = value.as_object_mut() {
                        fields.retain(|key, _| key == field);
                        if let Some(value) = normalized
                            && let Some(current) = fields.get_mut(field)
                        {
                            *current = value;
                        }
                    }
                }
            }
        })
    }

    fn poll(&self) -> Option<Duration> {
        if self.readers.is_empty() {
            return None;
        }
        let latest = self.refresh.poll_delay(self.running);
        let average = match self.average {
            Average::RetryAt(at) if !self.popups.is_empty() && self.can_read_average() => {
                Some(at.saturating_duration_since(Instant::now()).max(Duration::from_millis(50)))
            }
            _ => None,
        };
        latest.into_iter().chain(average).min()
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        // Settings and previews can replace a sampling view without closing it.
        if surface != Surface::Popup {
            self.popups.release(view);
        }
        if !reads_samples(surface) {
            self.readers.release(view);
            if host.is_poll_render() && matches!(surface, Surface::Page | Surface::Preview) {
                return Ok(());
            }
        }
        let selected_precision = PRECISION.selected(host.preferences());
        let precision = selected_precision.2;
        if surface == Surface::Preview {
            let sample = preview();
            let body = metrics_popup(
                Ok(&sample),
                precision,
                Rates {
                    live: Some(55.),
                    average: Some(43.),
                    ttft: Some(640.),
                },
            );
            let root =
                badge_preview_with(host, body, || muted(precision.rate(Some(&sample), None)));
            host.show(view, root);
            return Ok(());
        }
        if surface == Surface::Page {
            host.show(
                view,
                stack(vec![
                    metric_badge::page(host, HIDE_BY_DEFAULT, false),
                    PRECISION.row(selected_precision),
                ]),
            );
            return Ok(());
        }
        if !reads_samples(surface) {
            bail!("Unsupported TPS surface");
        }
        let state = host.state.as_ref().unwrap_or(&Value::Null);
        let model = Model::selected(state);
        if self.model.as_ref().map(Model::key) != model {
            host.invalidate_http_reads();
            *self = Self {
                readers: std::mem::take(&mut self.readers),
                popups: std::mem::take(&mut self.popups),
                model: model.map(|(provider, name)| Model {
                    provider: provider.to_owned(),
                    name: name.to_owned(),
                }),
                ..Self::default()
            };
        }
        let addressed = host.session.is_some();
        let can_read = addressed && host.server.is_some();
        if addressed {
            self.readers.acquire(host, view);
            if surface == Surface::Popup {
                self.popups.acquire(host, view);
            }
        } else {
            self.readers.release(view);
            self.popups.release(view);
        }
        self.running =
            !state.at("execution").at("active").is_null() || has_running_work(state.at("activity"));
        let mut rates = Rates::read(state, self.model.as_ref(), self.running && addressed);
        let due = self
            .refresh
            .until_due(self.running)
            .is_some_and(|delay| delay.is_zero());
        let latest_pending = if due && can_read {
            let retries = match self.usage(host) {
                Ok(snapshot) if snapshot.is_null() => {
                    let retries = self.refresh.retries().saturating_sub(1);
                    if retries == 0 && matches!(self.measurement, Measurement::Loading) {
                        self.measurement = Measurement::Loaded(None);
                    }
                    Some(retries)
                }
                Ok(snapshot) => {
                    self.measurement = sample::latest(&snapshot, self.model.as_ref())
                        .map_or_else(Measurement::Unmeasured, Measurement::Loaded);
                    Some(0)
                }
                Err(error) if error.is::<proteus_extension::HttpPending>() => None,
                Err(error) => {
                    let status = error
                        .downcast_ref::<proteus_extension::ApiError>()
                        .map(|error| error.status);
                    self.measurement =
                        Measurement::FetchFailed(format!("Не удалось получить скорость: {error}"));
                    Some(self.refresh.failure_retries(self.running, status))
                }
            };
            if let Some(retries) = retries {
                self.refresh = Refresh::Waiting {
                    until: Instant::now() + POLL,
                    retries,
                };
            }
            retries.is_none()
        } else {
            false
        };
        // SDK coalesces and bounds the background read and wakes only its
        // attached popup views. Draw live and latest rates while it runs.
        // Finishing an average releases the SDK's ledger, so don't race it
        // against an in-flight latest sample.
        if surface == Surface::Popup && can_read && !latest_pending && self.can_read_average() {
            self.read_average(host);
        }
        if surface == Surface::Popup {
            let reading = if addressed {
                self.measurement.reading(self.model.is_some())
            } else {
                Err("Нет активной сессии.")
            };
            rates.average = self.average.value();
            host.show(view, metrics_popup(reading, precision, rates));
        } else {
            let (sample, tooltip, failed) = match &self.measurement {
                Measurement::Loaded(Some(sample)) => {
                    (addressed.then_some(sample), "TPS последнего запроса", false)
                }
                Measurement::FetchFailed(_) => (None, "Не удалось получить TPS", true),
                Measurement::Loading if addressed => (None, "Загрузка TPS…", false),
                _ => (None, "Нет данных TPS", false),
            };
            let (tooltip, hidden) = if rates.live.is_some() {
                ("Текущая скорость, оценка", false)
            } else {
                (
                    tooltip,
                    sample.is_none()
                        && !failed
                        && metric_badge::hide_when_empty(host, HIDE_BY_DEFAULT),
                )
            };
            host.send_badge(
                view,
                tooltip,
                vec![],
                Some(muted(precision.rate(sample, rates.live))),
                hidden,
            );
        }
        Ok(())
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.readers.release(view);
        self.popups.release(view);
    }

    fn event(&mut self, host: &mut Host, event: &str) {
        if matches!(event, "session_opened" | "run_settled") {
            // Discard the old freshness deadline: live surfaces sample immediately,
            // while settings and previews do not trigger a read.
            self.refresh = Refresh::Requested;
            self.average = Average::Requested;
            host.invalidate_http_reads();
        }
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Page) {
            if action == PRECISION.key {
                if let Some(saved) = PRECISION.edit(action, value) {
                    host.set_visual_preference(PRECISION.key, saved)?;
                }
                return Ok(());
            }
            return metric_badge::action(host, action, value, HIDE_BY_DEFAULT, false);
        }
        Ok(())
    }
}

impl Tps {
    fn can_read_average(&self) -> bool {
        matches!(self.measurement, Measurement::Loaded(_) | Measurement::Unmeasured(_))
            && self.refresh.retries() == 0
    }

    fn read_average(&mut self, host: &Host) {
        let retry = match self.average {
            Average::Requested => false,
            Average::RetryAt(at) if Instant::now() >= at => true,
            Average::Retrying => true,
            Average::RetryAt(_) | Average::Complete(_) => return,
        };
        match host.deferred_shared_api("/usage", &[("source", "cache")]) {
            Ok(snapshot) => {
                if let Some(rate) = sample::mean(&snapshot, self.model.as_ref()) {
                    self.average = Average::Complete(rate);
                    host.invalidate_http_reads();
                } else {
                    // HTTP null means Core's cache is not ready, not an empty
                    // ledger. An idle popup has no latest-sample timer left.
                    self.average = if retry {
                        Average::Complete(None)
                    } else {
                        Average::RetryAt(Instant::now() + POLL)
                    };
                }
            }
            Err(error) if error.is::<proteus_extension::HttpPending>() => {
                if retry {
                    self.average = Average::Retrying;
                }
            }
            Err(error)
                if !retry && error.downcast_ref::<proteus_extension::ApiError>()
                    .is_some_and(|error| matches!(error.status, 500 | 502 | 503 | 504)) =>
            {
                self.average = Average::RetryAt(Instant::now() + POLL);
            }
            Err(_) => self.average = Average::Complete(None),
        }
    }

    fn usage(&self, host: &Host) -> Result<Arc<Value>> {
        let cached = ("source", "cache");
        if let Some(model) = &self.model {
            host.deferred_shared_api(
                "/usage/latest",
                &[
                    cached,
                    ("provider", &model.provider),
                    ("model", &model.name),
                ],
            )
        } else {
            host.deferred_shared_api("/usage/latest", &[cached])
        }
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn unmounted_tps_keeps_sampling_inputs_without_parking_the_catalog_or_drafts() {
        let project = Tps::project_session_state().unwrap();
        let mut state = json!({
            "config":{"model":{"provider":"p","name":"m","custom":42},
                "model_options":[1,2],"registered_tools":[3],"session_settings":[4]},
            "generation_metrics":{"model":{"provider":"p","model":"m"},"live_tps":12.5},
            "execution":{"active":{"run_id":"one","options":{"unused":"text"}}},
            "activity":{"running_runs":3, "running_run_ids":["other"], "pending_approvals":2},
            "pending":{"queued_user_messages":[{"text":"draft"}]},
            "connected":true, "context":{"used":5}
        });
        project(&mut state);
        let expected = json!({
            "config":{"model":{"provider":"p","name":"m","custom":42}},
            "generation_metrics":{"model":{"provider":"p","model":"m"},"live_tps":12.5},
            "execution":{"active":true}, "activity":{"running_runs":1}
        });
        assert_eq!(state, expected);
        project(&mut state);
        assert_eq!(state, expected);
    }

    #[test]
    fn static_rebind_keeps_precise_model_and_run_inputs_without_parking_the_catalog() {
        let mut tps = Tps::default();
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        for (model, is_selected) in [
            (json!({"provider":"p","name":"m","custom":42}), true),
            (json!({"provider":"p"}), false),
            (Value::Null, false),
        ] {
            for (execution, activity, expected_running) in [
                (json!({"active":false}), json!({}), true),
                (json!({"active":null}), json!({"running_runs":1}), true),
                (json!({}), json!({"running_runs":-1}), false),
            ] {
                host.state = Some(json!({"config":{"model":model,"other":["unused"]},
                    "execution":execution,"activity":activity}));
                Tps::project_session_state().unwrap()(host.state.as_mut().unwrap());
                tps.render(&mut host, "slot", Surface::Preview, None)
                    .unwrap();
                assert_eq!(
                    host.state.as_ref().unwrap()["config"],
                    json!({"model":model})
                );
                tps.render(&mut host, "slot", Surface::Badge, None).unwrap();
                assert_eq!(tps.model.is_some(), is_selected);
                assert_eq!(tps.running, expected_running);
            }
        }
    }

    #[test]
    fn transient_failures_spend_the_existing_idle_budget_without_renewing_it() {
        let now = Instant::now();
        let mut refresh = Refresh::Requested;
        for remaining in (0..CACHED_USAGE_RETRIES).rev() {
            let retries = refresh.failure_retries(false, Some(503));
            assert_eq!(retries, remaining);
            refresh = Refresh::Waiting {
                until: now,
                retries,
            };
            assert_eq!(refresh.until_due(false).is_some(), remaining > 0);
        }
        assert_eq!(refresh.failure_retries(false, Some(503)), 0);
        for status in [None, Some(401), Some(403), Some(404), Some(429), Some(501)] {
            assert_eq!(Refresh::Requested.failure_retries(false, status), 0);
        }
        assert_eq!(Refresh::Requested.failure_retries(true, Some(503)), 0);
    }

    #[test]
    fn one_refresh_clock_keeps_the_retry_and_live_admission_independent() {
        let request = Refresh::Requested;
        assert_eq!(request.until_due(false), Some(Duration::ZERO));
        assert_eq!(request.poll_delay(false), Some(POLL));
        assert_eq!(request.retries(), CACHED_USAGE_RETRIES);

        let now = Instant::now();
        for retries in [0, 1, 7] {
            for (until, expired) in [(now - POLL, true), (now + 10 * POLL, false)] {
                let refresh = Refresh::Waiting { until, retries };
                assert_eq!(refresh.until_due(false).is_some(), retries > 0);
                assert_eq!(refresh.retries(), retries);
                assert_eq!(refresh.until_due(true).unwrap().is_zero(), expired);
                let delay = refresh.poll_delay(true).unwrap();
                if expired {
                    assert_eq!(delay, Duration::from_millis(50));
                } else {
                    assert!(delay > POLL);
                }
            }
        }
    }

    #[test]
    fn an_average_retry_remains_parked_without_a_live_popup() {
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        let at = Instant::now() + POLL;
        let mut tps = Tps {
            measurement: Measurement::Loaded(None),
            average: Average::RetryAt(at),
            refresh: Refresh::Waiting { until: at, retries: 0 },
            ..Tps::default()
        };
        tps.render(&mut host, "badge", Surface::Badge, None).unwrap();
        assert_eq!(tps.poll(), None);
        for view in ["popup", "sibling"] {
            tps.render(&mut host, view, Surface::Popup, None).unwrap();
        }
        assert!(tps.poll().is_some());
        tps.closed(&mut host, "popup");
        assert!(tps.poll().is_some());
        tps.render(&mut host, "sibling", Surface::Page, None).unwrap();
        assert_eq!(tps.poll(), None);
        tps.render(&mut host, "sibling", Surface::Popup, None).unwrap();
        assert!(tps.poll().is_some());
        assert!(matches!(tps.average, Average::RetryAt(original) if original == at));
    }

    #[test]
    fn a_static_view_pauses_the_remaining_idle_cache_retries() {
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        let mut tps = Tps {
            refresh: Refresh::Waiting {
                until: Instant::now() + POLL,
                retries: 3,
            },
            ..Tps::default()
        };

        tps.render(&mut host, "slot", Surface::Badge, None).unwrap();
        assert!(tps.poll().is_some());
        tps.render(&mut host, "slot", Surface::Page, None).unwrap();
        assert_eq!(tps.poll(), None);
        tps.render(&mut host, "slot", Surface::Popup, None).unwrap();
        assert!(tps.poll().is_some());
        assert_eq!(tps.refresh.retries(), 3);
    }

    #[test]
    fn closing_the_last_live_view_pauses_polling_without_consuming_retries() {
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        let mut tps = Tps {
            refresh: Refresh::Waiting {
                until: Instant::now() + POLL,
                retries: 3,
            },
            ..Tps::default()
        };
        tps.render(&mut host, "settings", Surface::Page, None)
            .unwrap();
        tps.render(&mut host, "one", Surface::Badge, None).unwrap();
        tps.render(&mut host, "two", Surface::Popup, None).unwrap();
        tps.closed(&mut host, "one");
        assert!(tps.poll().is_some());
        tps.closed(&mut host, "two");
        assert_eq!(tps.poll(), None);
        tps.render(&mut host, "one", Surface::Badge, None).unwrap();
        assert!(tps.poll().is_some());
        assert_eq!(tps.refresh.retries(), 3);
    }

    #[test]
    fn empty_unfiltered_popup_does_not_promise_a_selected_model() {
        let empty = Measurement::Loaded(None);
        let root = popup(empty.reading(false), Precision::Whole);
        assert_eq!(
            root["children"][1]["text"],
            "Появится после завершённого запроса."
        );
        assert_eq!(
            popup(empty.reading(true), Precision::Whole)["children"][1]["text"],
            "Появится после завершённого запроса выбранной модели.",
        );
        assert_eq!(Measurement::Loading.reading(false).err(), Some("Загрузка…"));
    }
}

#[cfg(test)]
fn popup(reading: Reading<'_>, precision: Precision) -> Value {
    metrics_popup(reading, precision, Rates::default())
}

fn metrics_popup(reading: Reading<'_>, precision: Precision, rates: Rates) -> Value {
    let label = precision.rate(reading.ok(), rates.live);
    let mut children = vec![text(label).with("size", "small")];
    if let Err(reason) = reading
        && rates.live.is_none()
    {
        children.push(note(reason));
    }
    if let Some(avg) = rates.average {
        children.push(text(precision.speed("AVG · ", Some(avg))).with("size", "small"));
    }
    if let Some(ttft) = rates.ttft {
        children.push(note(format!("TTFT · {}", performance::duration(ttft))));
    }
    stack(children).with("gap", "small")
}

fn preview() -> Sample {
    Sample {
        model: Model {
            provider: "Пример".into(),
            name: "Модель".into(),
        },
        output: 240,
        elapsed_ms: 5000,
    }
}

fn main() {
    run(Tps::default());
}

#[cfg(test)]
mod presentation_tests {
    use super::*;

    #[test]
    fn popup_uses_only_rates_and_latency_when_measured() {
        let sample = preview();
        let root = metrics_popup(
            Ok(&sample),
            Precision::Whole,
            Rates {
                live: None,
                average: Some(42.),
                ttft: Some(350.),
            },
        );
        let fields = root["children"].as_array().unwrap();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0]["text"], "48 TPS");
        assert_eq!(fields[1]["text"], "AVG · 42 TPS");
        assert_eq!(fields[2]["text"], "TTFT · 350\u{a0}мс");
    }

    #[test]
    fn rate_defaults_to_a_rounded_integer_but_can_show_one_decimal() {
        let mut sample = preview();
        sample.output = 243;
        assert_eq!(Precision::default().rate(Some(&sample), None), "49 TPS");
        assert_eq!(Precision::Decimal.rate(Some(&sample), None), "48,6 TPS");
        sample.output = 1;
        assert_eq!(Precision::Whole.rate(Some(&sample), None), "<1 TPS");
        sample.output = 0;
        assert_eq!(Precision::Whole.rate(Some(&sample), None), "0 TPS");
        assert_eq!(Precision::Whole.rate(None, None), "— TPS");
        assert_eq!(Precision::Whole.rate(Some(&sample), Some(0.25)), "≈<1 TPS");
    }
}
