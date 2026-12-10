mod badge;
mod report;

use std::{
    collections::HashSet,
    sync::{Arc, Weak},
    time::Duration,
};

use proteus_extension::ui::{Node, metric, muted, note, row, stack};
use proteus_extension::{
    Analytics, Extension, Host, Result, Surface, Value, ValueExt, exact, json, run,
};

const POLL: Duration = Duration::from_secs(5);
const TITLE: &str = "Объём сессии";
const SESSION_SCOPE: &str = "Только эта сессия, без дочерних.";
const CACHED_USAGE: &[(&str, &str)] = &[("source", "cache")];

struct Usage {
    analytics: Analytics,
    views: HashSet<String>,
    summary: SummaryCache,
}

impl Default for Usage {
    fn default() -> Self {
        Self {
            analytics: Analytics::new(Some(POLL)),
            views: HashSet::new(),
            summary: SummaryCache::default(),
        }
    }
}

impl Extension for Usage {
    fn poll(&self) -> Option<Duration> {
        Some(POLL)
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        match surface {
            Surface::Badge => {
                let mode = badge::Mode::read(host);
                let snapshot = if mode == badge::Mode::Title {
                    if self.views.contains(view) {
                        self.closed(host, view);
                    }
                    None
                } else {
                    self.views.insert(view.to_owned());
                    if host.session.as_deref().is_none_or(str::is_empty) {
                        None
                    } else {
                        self.analytics
                            .fetch_shared(host, "/usage", CACHED_USAGE, true)
                            .ok()
                    }
                };
                let totals = snapshot
                    .as_ref()
                    .and_then(|snapshot| self.summary.read(snapshot));
                host.badge(
                    view,
                    TITLE,
                    vec![SESSION_SCOPE.into()],
                    Some(mode.face(totals)),
                );
            }
            Surface::Preview => host.show(
                view,
                stack(summary(&preview_snapshot())).with("gap", "small"),
            ),
            Surface::Popup | Surface::Page => {
                self.views.insert(view.to_owned());
                let popup = surface == Surface::Popup;
                let mut body = vec![];
                if !popup {
                    body.push(self.analytics.session_picker(host)?);
                }
                let session = if popup {
                    host.session.clone()
                } else {
                    self.analytics.selected_session(host)
                };
                if session.as_deref().is_none_or(str::is_empty) {
                    body.push(muted("Нет выбранной сессии."));
                } else {
                    let query = if popup { CACHED_USAGE } else { &[] };
                    let totals = match self.analytics.fetch_shared(host, "/usage", query, popup) {
                        Ok(snapshot) => self.summary.read(&snapshot),
                        Err(_) if popup => None,
                        Err(error) => return Err(error),
                    };
                    body.extend(render_summary(totals));
                }
                if popup && host.has_feature(badge::PREFERENCES) {
                    body.push(badge::Mode::read(host).select());
                }
                host.show(view, stack(body).with("gap", "small"));
            }
            _ => {}
        }
        Ok(())
    }

    fn action(&mut self, host: &mut Host, _: &str, action: &str, value: &Value) -> Result {
        if action == badge::DISPLAY {
            return badge::Mode::save(host, value);
        }
        self.analytics.action(action, value);
        Ok(())
    }

    fn event(&mut self, _: &mut Host, event: &str) {
        if event == "run_settled" {
            self.analytics.forget("/usage");
        }
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.views.remove(view);
        if self.views.is_empty() {
            self.analytics.clear();
            self.summary = SummaryCache::default();
        }
    }
}

#[derive(Default)]
struct SummaryCache {
    // Analytics alone owns the full reply and its freshness. A weak pointer
    // safely identifies its immutable snapshot without keeping the data alive.
    snapshot: Weak<Value>,
    totals: Option<report::Totals>,
}

impl SummaryCache {
    fn read(&mut self, snapshot: &Arc<Value>) -> Option<&report::Totals> {
        if self.snapshot.as_ptr() != Arc::as_ptr(snapshot) {
            self.snapshot = Arc::downgrade(snapshot);
            self.totals = summarize_snapshot(snapshot);
        }
        self.totals.as_ref()
    }
}

fn summarize_snapshot(snapshot: &Value) -> Option<report::Totals> {
    (!snapshot.is_null()).then(|| report::summarize(snapshot.list("requests")))
}

fn summary(snapshot: &Value) -> Vec<Value> {
    render_summary(summarize_snapshot(snapshot).as_ref())
}

fn render_summary(totals: Option<&report::Totals>) -> Vec<Value> {
    let Some(totals) = totals else {
        return vec![muted("Журнал расхода недоступен для этой сессии.")];
    };
    if totals.requests == 0 {
        return vec![muted("В этой сессии ещё нет запросов к модели.")];
    }
    let mut metrics = vec![
        metric("Вход", exact(totals.input)),
        metric("Выход", exact(totals.output)),
        metric("Запросы", totals.requests).with("detail", SESSION_SCOPE),
    ];
    if let Some(rate) = totals.cache_hit_rate() {
        let tokens = exact(Some(totals.cache_hit_tokens()));
        let detail = if totals.cache_reported < totals.requests {
            format!(
                "{tokens} токенов · {} из {} запросов",
                totals.cache_reported, totals.requests
            )
        } else {
            format!("{tokens} токенов")
        };
        metrics.push(metric("Из кэша", rate).with("detail", detail));
    } else if let Some(cached) = totals.cached {
        metrics.push(metric("Из кэша", exact(Some(cached))).with("detail", "доля неизвестна"));
    }
    let mut body = vec![row(metrics).with("gap", "medium")];
    if totals.priced > 0 {
        body.push(note(format!(
            "≈ {} · оценка по тарифам API на {} ({} из {} запросов)",
            report::money(totals.cost),
            report::PRICE_DATE,
            totals.priced,
            totals.requests
        )));
    }
    if totals.fully_reported < totals.requests {
        body.push(note(format!(
            "Полные данные о токенах есть для {} из {} запросов.",
            totals.fully_reported, totals.requests
        )));
    }
    body
}

fn preview_snapshot() -> Value {
    json!({"requests":[
        {"model":{"model":"gpt-6-astra"},"usage":{"input_tokens":2400,"output_tokens":180,"cached_input_tokens":1200}},
        {"model":{"model":"gpt-6-astra"},"usage":{"input_tokens":3100,"output_tokens":90,"cached_input_tokens":2400}}
    ]})
}

fn main() {
    run(Usage::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_metric_names_one_session_and_does_not_roll_up_children() {
        let parent = json!({"requests":[
            {"usage":{"input_tokens":20,"output_tokens":2}},
            {"usage":{"input_tokens":12,"output_tokens":1}},
        ]});
        let child = json!({"requests":[{"usage":{"input_tokens":91,"output_tokens":7}}]});
        for (snapshot, expected) in [(parent, ["32", "3", "2"]), (child, ["91", "7", "1"])] {
            let body = summary(&snapshot);
            let metrics = body[0].list("children");
            for (metric, value) in metrics.iter().zip(expected) {
                assert_eq!(metric["value"], value);
            }
            assert_eq!(metrics[2]["detail"], "Только эта сессия, без дочерних.");
        }
    }

    #[test]
    fn preview_shows_only_chat_totals_with_cache_and_estimated_cost() {
        let body = summary(&preview_snapshot());
        assert_eq!(body.len(), 2);
        let metrics = body[0].list("children");
        assert_eq!(
            metrics
                .iter()
                .map(|item| item.str("label"))
                .collect::<Vec<_>>(),
            ["Вход", "Выход", "Запросы", "Из кэша"]
        );
        assert_eq!(
            metrics
                .iter()
                .map(|item| item.str("value"))
                .collect::<Vec<_>>(),
            ["5\u{202f}500", "270", "2", "65,5 %"]
        );
        assert_eq!(metrics[3].str("detail"), "3\u{202f}600 токенов");
        assert!(body[1].str("text").contains("≈ $0.0361"));
    }

    #[test]
    fn input_only_report_has_neither_an_output_count_nor_a_price() {
        let body = summary(&json!({"requests":[
            {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":2400}}
        ]}));
        let metrics = body[0].list("children");
        assert_eq!(metrics[0]["value"], "2\u{202f}400");
        assert_eq!(metrics[1]["value"], "—");
        assert_eq!(body.len(), 2);
        assert!(body[1].str("text").contains("0 из 1"));
    }

    #[test]
    fn an_explicit_zero_counts_as_reported_and_can_be_priced() {
        let body = summary(&json!({"requests":[
            {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":2400,"output_tokens":0}}
        ]}));
        let metrics = body[0].list("children");
        assert_eq!(metrics[1]["value"], "0");
        assert!(body[1].str("text").contains("≈ $0.024"));
    }

    #[test]
    fn cache_count_requires_consistency_only_when_input_is_known() {
        let model = json!({"model":"gpt-6-astra"});
        let invalid = summary(&json!({"requests":[{
            "model": model,
            "usage":{"input_tokens":3,"output_tokens":0,"cached_input_tokens":5}
        }]}));
        assert_eq!(invalid[0].list("children").len(), 3);
        assert_eq!(invalid.len(), 1, "invalid raw cache must not become priced");

        let unknown_input = summary(&json!({"requests":[{
            "model": model, "usage":{"output_tokens":1,"cached_input_tokens":4}
        }]}));
        let cache = &unknown_input[0]["children"][3];
        assert_eq!(cache["value"], "4");
        assert_eq!(cache["detail"], "доля неизвестна");
    }

    #[test]
    fn missing_telemetry_is_not_shown_as_zero_or_a_price() {
        let body = summary(&json!({"requests":[{"usage":null}]}));
        let metrics = body[0].list("children");
        assert_eq!(metrics.len(), 3);
        assert_eq!(metrics[0]["value"], "—");
        assert_eq!(metrics[1]["value"], "—");
        assert!(body[1].str("text").contains("0 из 1"));
        assert_ne!(summary(&Value::Null), summary(&json!({"requests":[]})));
    }
}
