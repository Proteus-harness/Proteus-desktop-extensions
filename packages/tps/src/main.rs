mod sample;

use std::time::{Duration, Instant};

use proteus_extension::ui::{
    Node, badge_preview, metric_badge, note, select_owned, setting_row, stack, text,
};
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, bail, json, run};
use sample::{Model, Sample, decimal};

const POLL: Duration = Duration::from_secs(2);
const CACHED_USAGE_RETRIES: u8 = 8;
const HIDE_BY_DEFAULT: bool = true;
const PRECISION: &str = "precision";
const PRECISIONS: [(&str, &str); 2] = [
    ("whole", "Целое число"),
    ("decimal", "Один знак после запятой"),
];

#[derive(Clone, Copy, Default)]
enum Precision {
    #[default]
    Whole,
    Decimal,
}

impl Precision {
    fn read(host: &Host) -> Self {
        match host.preferences().get(PRECISION).and_then(Value::as_str) {
            Some("decimal") => Self::Decimal,
            _ => Self::Whole,
        }
    }

    fn setting(self) -> Value {
        let (id, label) = match self {
            Self::Whole => PRECISIONS[0],
            Self::Decimal => PRECISIONS[1],
        };
        setting_row(
            "tps-precision",
            "Точность",
            select_owned(
                PRECISION,
                label,
                PRECISIONS.map(|(value, label)| (json!(value), label.into())),
                &json!(id),
                PRECISION,
            ),
        )
    }

    fn rate(self, sample: Option<&Sample>) -> String {
        let number = match sample {
            Some(sample) => match self {
                Self::Whole => match sample.rate() {
                    rate if rate > 0.0 && rate < 0.5 => "<1".into(),
                    rate => format!("{:.0}", rate.round()),
                },
                Self::Decimal => decimal(sample.rate()),
            },
            None => "—".into(),
        };
        format!("{number} TPS")
    }
}

#[derive(Default)]
enum Measurement {
    #[default]
    Loading,
    Loaded(Option<Sample>),
    Unmeasured(&'static str),
    FetchFailed(String),
}

impl Measurement {
    fn display(&self, model_selected: bool) -> (Option<&Sample>, Option<&str>) {
        match self {
            Self::Loading => (None, Some("Загрузка…")),
            Self::Loaded(None) => (
                None,
                Some(if model_selected {
                    "Появится после завершённого запроса выбранной модели."
                } else {
                    "Появится после завершённого запроса."
                }),
            ),
            Self::Loaded(Some(sample)) => (Some(sample), None),
            Self::Unmeasured(message) => (None, Some(message)),
            Self::FetchFailed(message) => (None, Some(message)),
        }
    }
}

#[derive(Default)]
struct Tps {
    session: Option<String>,
    model: Option<Model>,
    measurement: Measurement,
    stale: bool,
    running: bool,
    sampling_visible: bool,
    deadline: Option<Instant>,
    usage_retries: u8,
}

impl Extension for Tps {
    fn poll(&self) -> Option<Duration> {
        if !self.sampling_visible
            || self.session.is_none()
            || (!self.running && self.usage_retries == 0)
        {
            return None;
        }
        Some(self.deadline.map_or(POLL, |deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(50))
        }))
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        if matches!(surface, Surface::Page | Surface::Preview) {
            // A view can change surface without closing. Pause, rather than
            // exhaust, pending cache retries when only static views remain.
            if self.sampling_visible {
                self.sampling_visible = host.has_session_view(|surface, _| {
                    matches!(surface, Surface::Badge | Surface::Popup)
                });
            }
            if host.is_poll_render() {
                return Ok(());
            }
        }
        let precision = Precision::read(host);
        if surface == Surface::Preview {
            let sample = preview();
            let root = badge_preview(
                host,
                badge_face(Some(&sample), precision),
                popup(Some(&sample), None, precision),
            );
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
        if !matches!(surface, Surface::Badge | Surface::Popup) {
            bail!("Unsupported TPS surface");
        }
        let state = host.state.as_ref().unwrap_or(&Value::Null);
        let model = Model::selected(state);
        if self.session != host.session || self.model.as_ref().map(Model::key) != model {
            *self = Self {
                session: host.session.clone(),
                model: model.map(|(provider, name)| Model {
                    provider: provider.to_owned(),
                    name: name.to_owned(),
                }),
                usage_retries: CACHED_USAGE_RETRIES,
                ..Self::default()
            };
        }
        self.sampling_visible = true;
        self.running = !state.at("execution").at("active").is_null()
            || state
                .at("activity")
                .i64("running_runs")
                .is_some_and(|count| count > 0);
        let due = self.deadline.is_none()
            || self.stale
            || (self.running || self.usage_retries > 0)
                && self
                    .deadline
                    .is_none_or(|deadline| Instant::now() >= deadline);
        if due && self.session.is_some() && host.server.is_some() {
            self.stale = false;
            match self.usage(host) {
                Ok(Value::Null) => {
                    self.usage_retries = self.usage_retries.saturating_sub(1);
                    if self.usage_retries == 0 && matches!(self.measurement, Measurement::Loading) {
                        self.measurement = Measurement::Loaded(None);
                    }
                }
                Ok(snapshot) => {
                    self.usage_retries = 0;
                    self.measurement = sample::latest(snapshot, self.model.as_ref())
                        .map_or_else(Measurement::Unmeasured, Measurement::Loaded);
                }
                Err(error) => {
                    self.usage_retries = 0;
                    self.measurement =
                        Measurement::FetchFailed(format!("Не удалось получить скорость: {error}"));
                }
            }
            self.deadline = Some(Instant::now() + POLL);
        }
        let model_selected = self.model.is_some();
        let (sample, status) = if self.session.is_none() {
            (None, Some("Нет активной сессии."))
        } else {
            self.measurement.display(model_selected)
        };
        if surface == Surface::Popup {
            host.show(view, popup(sample, status, precision));
        } else {
            let tooltip = match &self.measurement {
                Measurement::Loaded(Some(_)) => "TPS последнего запроса",
                Measurement::FetchFailed(_) => "Не удалось получить TPS",
                Measurement::Loading if self.session.is_some() => "Загрузка TPS…",
                _ => "Нет данных TPS",
            };
            let hidden = sample.is_none()
                && !matches!(self.measurement, Measurement::FetchFailed(_))
                && metric_badge::hide_when_empty(host, HIDE_BY_DEFAULT);
            host.send_badge(
                view,
                tooltip,
                vec![],
                Some(badge_face(sample, precision)),
                hidden,
            );
        }
        Ok(())
    }

    fn event(&mut self, _: &mut Host, event: &str) {
        if matches!(event, "session_opened" | "run_settled") {
            self.stale = true;
            self.usage_retries = CACHED_USAGE_RETRIES;
        }
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Page) {
            if action == PRECISION {
                return match value.as_str() {
                    Some("whole") => host.set_visual_preference(PRECISION, None),
                    Some("decimal") => {
                        host.set_visual_preference(PRECISION, Some(json!("decimal")))
                    }
                    _ => Ok(()),
                };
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
    fn a_static_view_pauses_the_remaining_idle_cache_retries() {
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        let mut tps = Tps {
            session: host.session.clone(),
            usage_retries: 3,
            ..Tps::default()
        };

        tps.render(&mut host, "slot", Surface::Badge, None).unwrap();
        assert!(tps.poll().is_some());
        tps.render(&mut host, "slot", Surface::Page, None).unwrap();
        assert_eq!(tps.poll(), None);
        tps.render(&mut host, "slot", Surface::Popup, None).unwrap();
        assert!(tps.poll().is_some());
        assert_eq!(tps.usage_retries, 3);
    }

    #[test]
    fn empty_unfiltered_popup_does_not_promise_a_selected_model() {
        let empty = Measurement::Loaded(None);
        let (sample, status) = empty.display(false);
        let root = popup(sample, status, Precision::Whole);
        assert_eq!(
            root["children"][1]["text"],
            "Появится после завершённого запроса."
        );
        let (sample, status) = empty.display(true);
        assert_eq!(
            popup(sample, status, Precision::Whole)["children"][1]["text"],
            "Появится после завершённого запроса выбранной модели.",
        );
        assert_eq!(Measurement::Loading.display(false).1, Some("Загрузка…"));
    }
}

fn badge_face(sample: Option<&Sample>, precision: Precision) -> Value {
    json!({"type":"text", "text":precision.rate(sample), "tone":"muted"})
}

fn popup(sample: Option<&Sample>, status: Option<&str>, precision: Precision) -> Value {
    let mut children = vec![text(precision.rate(sample)).with("size", "small")];
    if let Some(sample) = sample {
        children.push(note(sample.model.label()));
        children.push(note(format!(
            "{} выходных токенов · {} с",
            sample.output,
            decimal(sample.elapsed_ms as f64 / 1000.)
        )));
    } else if let Some(status) = status {
        children.push(note(status));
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
            let root = popup(Some(&sample), None, Precision::Whole);
            assert_eq!(root["children"][1]["text"], expected);
            assert_eq!(
                root["children"][0]["text"],
                badge_face(Some(&sample), Precision::Whole)["text"]
            );
        }
    }

    #[test]
    fn rate_defaults_to_a_rounded_integer_but_can_show_one_decimal() {
        let mut sample = preview();
        sample.output = 243;
        assert_eq!(Precision::default().rate(Some(&sample)), "49 TPS");
        assert_eq!(Precision::Decimal.rate(Some(&sample)), "48,6 TPS");
        sample.output = 1;
        assert_eq!(Precision::Whole.rate(Some(&sample)), "<1 TPS");
        sample.output = 0;
        assert_eq!(Precision::Whole.rate(Some(&sample)), "0 TPS");
        assert_eq!(Precision::Whole.rate(None), "— TPS");
    }
}
