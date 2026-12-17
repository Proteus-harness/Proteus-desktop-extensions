mod performance;
mod sample;
use performance::Rates;

use std::time::{Duration, Instant};

use proteus_extension::ui::{
    Node, badge_preview_with, metric_badge, muted, note, select_owned, setting_row, stack, text,
};
use proteus_extension::{
    Extension, Host, Result, Surface, Value, ValueExt, ViewReaders, bail, json, run,
};
use sample::{Model, Sample, decimal};

const POLL: Duration = Duration::from_secs(2);
const CACHED_USAGE_RETRIES: u8 = 8;
const HIDE_BY_DEFAULT: bool = true;
const PRECISION: &str = "precision";
#[derive(Clone, Copy, Default)]
enum Precision {
    #[default]
    Whole,
    Decimal,
}

impl Precision {
    const ALL: [Self; 2] = [Self::Whole, Self::Decimal];

    fn choice(self) -> (&'static str, &'static str) {
        match self {
            Self::Whole => ("whole", "Целое число"),
            Self::Decimal => ("decimal", "Один знак после запятой"),
        }
    }

    fn parse(value: &Value) -> Option<Self> {
        let id = value.as_str()?;
        Self::ALL.into_iter().find(|mode| mode.choice().0 == id)
    }

    fn read(host: &Host) -> Self {
        host.preferences()
            .get(PRECISION)
            .and_then(Self::parse)
            .unwrap_or_default()
    }

    fn setting(self) -> Value {
        let (id, label) = self.choice();
        setting_row(
            "tps-precision",
            "Точность",
            select_owned(
                PRECISION,
                label,
                Self::ALL.map(|mode| {
                    let (id, label) = mode.choice();
                    (json!(id), label.into())
                }),
                &json!(id),
                PRECISION,
            ),
        )
    }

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

// The SDK already keeps one instance per addressed session.
struct Tps {
    model: Option<Model>,
    measurement: Measurement,
    average: Option<Option<f64>>,
    running: bool,
    readers: ViewReaders,
    refresh: Refresh,
}

impl Default for Tps {
    fn default() -> Self {
        Self {
            model: None,
            measurement: Measurement::Loading,
            average: None,
            running: false,
            readers: ViewReaders::default(),
            refresh: Refresh::Requested,
        }
    }
}

// Only these live surfaces admit a sample read and keep its polling alive.
fn reads_samples(surface: Surface) -> bool {
    matches!(surface, Surface::Badge | Surface::Popup)
}

impl Extension for Tps {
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
                // Polling depends on active work, not the previous run's error
                // or the individual IDs contributing to the activity count.
                for (name, field) in [
                    ("config", "model"),
                    ("execution", "active"),
                    ("activity", "running_runs"),
                ] {
                    if let Some(fields) = state.get_mut(name).and_then(Value::as_object_mut) {
                        fields.retain(|key, _| key == field);
                    }
                }
            }
        })
    }

    fn poll(&self) -> Option<Duration> {
        if self.readers.is_empty() {
            return None;
        }
        self.refresh.poll_delay(self.running)
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        // Settings and previews can replace a sampling view without closing it.
        if !reads_samples(surface) {
            self.readers.release(view);
            if host.is_poll_render() && matches!(surface, Surface::Page | Surface::Preview) {
                return Ok(());
            }
        }
        let precision = Precision::read(host);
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
                    precision.setting(),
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
        } else {
            self.readers.release(view);
        }
        self.running = !state.at("execution").at("active").is_null()
            || state
                .at("activity")
                .i64("running_runs")
                .is_some_and(|count| count > 0);
        let mut rates = Rates::read(state, self.model.as_ref(), self.running && addressed);
        let due = self
            .refresh
            .until_due(self.running)
            .is_some_and(|delay| delay.is_zero());
        if due && can_read {
            let retries = match self.usage(host) {
                Ok(Value::Null) => {
                    let retries = self.refresh.retries().saturating_sub(1);
                    if retries == 0 && matches!(self.measurement, Measurement::Loading) {
                        self.measurement = Measurement::Loaded(None);
                    }
                    retries
                }
                Ok(snapshot) => {
                    self.measurement = sample::latest(snapshot, self.model.as_ref())
                        .map_or_else(Measurement::Unmeasured, Measurement::Loaded);
                    0
                }
                Err(error) => {
                    self.measurement =
                        Measurement::FetchFailed(format!("Не удалось получить скорость: {error}"));
                    0
                }
            };
            self.refresh = Refresh::Waiting {
                until: Instant::now() + POLL,
                retries,
            };
        }
        // SDK coalesces and bounds the background read and wakes only its
        // attached popup views. Draw live and latest rates while it runs.
        if surface == Surface::Popup
            && self.average.is_none()
            && can_read
            && matches!(self.measurement, Measurement::Loaded(_))
            && self.refresh.retries() == 0
        {
            self.average = host
                .deferred_shared_api("/usage", &[("source", "cache")])
                .ok()
                .and_then(|snapshot| sample::mean(&snapshot, self.model.as_ref()));
            if self.average.is_some() {
                // All views of this session share the scalar. Release the
                // SDK's copy of the ledger as soon as the fold completes.
                host.invalidate_http_reads();
            }
        }
        if surface == Surface::Popup {
            let reading = if addressed {
                self.measurement.reading(self.model.is_some())
            } else {
                Err("Нет активной сессии.")
            };
            rates.average = self.average.flatten();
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
    }

    fn event(&mut self, host: &mut Host, event: &str) {
        if matches!(event, "session_opened" | "run_settled") {
            // Discard the old freshness deadline: live surfaces sample immediately,
            // while settings and previews do not trigger a read.
            self.refresh = Refresh::Requested;
            self.average = None;
            host.invalidate_http_reads();
        }
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Page) {
            if action == PRECISION {
                if let Some(mode) = Precision::parse(value) {
                    let saved = (!matches!(mode, Precision::Whole)).then(|| json!(mode.choice().0));
                    host.set_visual_preference(PRECISION, saved)?;
                }
                return Ok(());
            }
            return metric_badge::action(host, action, value, HIDE_BY_DEFAULT, false);
        }
        Ok(())
    }
}

impl Tps {
    fn usage(&self, host: &Host) -> Result<Value> {
        let cached = ("source", "cache");
        if let Some(model) = &self.model {
            host.api(
                "/usage/latest",
                &[
                    cached,
                    ("provider", &model.provider),
                    ("model", &model.name),
                ],
            )
        } else {
            host.api("/usage/latest", &[cached])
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
            "execution":{"active":false, "last":{"status":"error","error":"diagnostic"}},
            "activity":{"running_runs":1, "running_run_ids":["other"], "pending_approvals":2},
            "pending":{"queued_user_messages":[{"text":"draft"}]},
            "connected":true, "context":{"used":5}
        });
        project(&mut state);
        let expected = json!({
            "config":{"model":{"provider":"p","name":"m","custom":42}},
            "generation_metrics":{"model":{"provider":"p","model":"m"},"live_tps":12.5},
            "execution":{"active":false}, "activity":{"running_runs":1}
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
                assert_eq!(host.state.as_ref().unwrap()["execution"], execution);
                assert_eq!(host.state.as_ref().unwrap()["activity"], activity);
            }
        }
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
    let title = if rates.live.is_some() {
        "Сейчас"
    } else {
        "Последний ·"
    };
    let label = format!("{title} {}", precision.rate(reading.ok(), rates.live));
    let mut children = vec![text(label).with("size", "small")];
    if let Ok(sample) = reading {
        children.push(note(sample.model.label()).with("single_line", true));
        children.push(note(format!(
            "{} токенов · {}",
            sample.output,
            performance::duration(sample.elapsed_ms as f64)
        )));
    } else if let Err(reason) = reading
        && rates.live.is_none()
    {
        children.push(note(reason));
    }
    if let Some(avg) = rates.average {
        children.push(text(precision.speed("В среднем · ", Some(avg))).with("size", "small"));
    }
    if let Some(ttft) = rates.ttft {
        children.push(note(format!(
            "До первого токена · {}",
            performance::duration(ttft)
        )));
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
    fn popup_does_not_display_a_separator_for_missing_model_metadata() {
        for (provider, name, expected) in [
            ("fixture", "test-model", "fixture/test-model"),
            ("openai_codex", "gpt-6.2-sol", "openai_codex/gpt-6.2-sol"),
            ("", "test-model", "test-model"),
            ("fixture", "", "fixture · модель не указана"),
            (" \t", "", "—"),
        ] {
            let sample = Sample {
                model: Model {
                    provider: provider.into(),
                    name: name.into(),
                },
                output: 24,
                elapsed_ms: 1000,
            };
            let root = popup(Ok(&sample), Precision::Whole);
            assert_eq!(root["children"][1]["text"], expected);
            assert_eq!(root["children"][1]["single_line"], true);
            assert_eq!(
                root["children"][0]["text"],
                format!("Последний · {}", Precision::Whole.rate(Some(&sample), None))
            );
        }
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
