mod sample;

use std::time::{Duration, Instant};

use proteus_extension::ui::{
    Node, badge_preview, button, kv, metric_badge, note, row, stack, text,
};
use proteus_extension::{Extension, Host, Result, Surface, Value, ValueExt, bail, json, run};
use sample::{EXPLANATION, Model, Sample, decimal};

const POLL: Duration = Duration::from_secs(2);
const CACHED_USAGE_RETRIES: u8 = 8;
const HIDE_BY_DEFAULT: bool = true;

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
    deadline: Option<Instant>,
    usage_retries: u8,
}

impl Extension for Tps {
    fn poll(&self) -> Option<Duration> {
        if self.session.is_none() || (!self.running && self.usage_retries == 0) {
            return None;
        }
        Some(self.deadline.map_or(POLL, |deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(50))
        }))
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        if surface == Surface::Preview {
            let sample = preview();
            let root = badge_preview(host, badge_face(Some(&sample)), popup(Some(&sample), None));
            host.show(view, root);
            return Ok(());
        }
        if surface == Surface::Page {
            host.show(view, metric_badge::page(host, HIDE_BY_DEFAULT, false));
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
            host.show(view, popup(sample, status));
        } else {
            let lines = badge_lines(sample, status, model_selected);
            let hidden = sample.is_none()
                && !matches!(self.measurement, Measurement::FetchFailed(_))
                && metric_badge::hide_when_empty(host, HIDE_BY_DEFAULT);
            host.send_badge(
                view,
                "Средний TPS модели",
                lines,
                Some(badge_face(sample)),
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
            return metric_badge::action(host, action, value, HIDE_BY_DEFAULT, false);
        }
        if action == "refresh" {
            self.stale = true;
            self.usage_retries = CACHED_USAGE_RETRIES;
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

fn badge_lines(sample: Option<&Sample>, status: Option<&str>, model_selected: bool) -> Vec<String> {
    match sample {
        Some(sample) => vec![
            if model_selected {
                "Последний завершённый запрос выбранной модели."
            } else {
                "Последний завершённый запрос без фильтра по модели."
            }
            .into(),
            sample.model.label(),
            format!(
                "{} выходных токенов за {} с",
                sample.output,
                decimal(sample.elapsed_ms as f64 / 1000.)
            ),
            EXPLANATION.into(),
        ],
        None => vec![status.unwrap_or_default().into()],
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn a_completed_request_without_a_selection_is_not_labelled_selected() {
        let sample = sample::latest(
            json!({"requests":[{
                "origin":"direct", "status":"completed",
                "started_at_ms":1000, "finished_at_ms":3000,
                "model":{"provider":"fixture","model":"earlier"},
                "usage":{"output_tokens":40}
            }]}),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(sample.rate(), 20.);
        let unfiltered = badge_lines(Some(&sample), None, false);
        assert_eq!(
            unfiltered[0],
            "Последний завершённый запрос без фильтра по модели."
        );
        assert_eq!(unfiltered[1], "fixture/earlier");
        assert_eq!(unfiltered[2], "40 выходных токенов за 2,0 с");
        assert_eq!(
            badge_lines(Some(&sample), None, true)[0],
            "Последний завершённый запрос выбранной модели.",
        );
    }

    #[test]
    fn empty_unfiltered_popup_does_not_promise_a_selected_model() {
        let empty = Measurement::Loaded(None);
        let (sample, status) = empty.display(false);
        let root = popup(sample, status);
        assert_eq!(
            root["children"][1]["text"],
            "Появится после завершённого запроса."
        );
        let (sample, status) = empty.display(true);
        assert_eq!(
            popup(sample, status)["children"][1]["text"],
            "Появится после завершённого запроса выбранной модели.",
        );
        assert_eq!(Measurement::Loading.display(false).1, Some("Загрузка…"));
    }
}

fn badge_face(sample: Option<&Sample>) -> Value {
    let text = sample.map_or_else(
        || "— TPS".into(),
        |sample| format!("{} TPS", decimal(sample.rate())),
    );
    json!({"type":"text", "text":text, "tone":"muted"})
}

fn popup(sample: Option<&Sample>, status: Option<&str>) -> Value {
    let mut children = vec![row(vec![
        text("Скорость модели").with("size", "large"),
        button("Обновить", "refresh").with("icon", "refresh-cw"),
    ])];
    if let Some(sample) = sample {
        children.push(text(format!("{} TPS", decimal(sample.rate()))).with("size", "large"));
        children.push(kv(vec![
            ("Модель", sample.model.label()),
            ("Выходные токены", sample.output.to_string()),
            (
                "Время запроса",
                format!("{} с", decimal(sample.elapsed_ms as f64 / 1000.)),
            ),
        ]));
    } else if let Some(status) = status {
        children.push(note(status));
    }
    children.push(note(EXPLANATION));
    stack(children).with("gap", "medium")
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
            let root = popup(Some(&sample), None);
            assert_eq!(root["children"][2]["rows"][0], json!(["Модель", expected]));
            assert_eq!(
                root["children"][1]["text"],
                badge_face(Some(&sample))["text"]
            );
        }
    }
}
