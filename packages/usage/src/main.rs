mod badge;
mod report;

use std::{
    collections::HashSet,
    sync::{Arc, Weak},
    time::Duration,
};

use proteus_extension::ui::{Node, row, text};
use proteus_extension::{
    Analytics, Extension, Host, Result, Surface, Value, ValueExt, exact, json, run,
};

const POLL: Duration = Duration::from_secs(5);
const TITLE: &str = "Объём сессии";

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

impl Usage {
    fn release_view(&mut self, view: &str) {
        if self.views.remove(view) && self.views.is_empty() {
            self.analytics.clear();
            self.summary = SummaryCache::default();
        }
    }

    fn totals(&mut self, host: &Host, view: &str) -> Option<&report::Totals> {
        if host.session.as_deref().is_none_or(str::is_empty) {
            self.release_view(view);
            return None;
        }
        self.views.insert(view.to_owned());
        if let Ok(snapshot) =
            self.analytics
                .fetch_shared(host, "/usage", &[("source", "cache")], true)
        {
            self.summary.update(&snapshot);
        }
        self.summary.totals.as_ref()
    }
}

impl Extension for Usage {
    fn poll_during_input() -> bool {
        true
    }

    fn poll(&self) -> Option<Duration> {
        (!self.views.is_empty()).then_some(POLL)
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        // A view ID can be rebound without closing. Only popup and metric
        // badges own a usage poll; settings, demos and title/icon badges do not.
        let totals =
            if surface == Surface::Popup || surface == Surface::Badge && badge::needs_usage(host) {
                self.totals(host, view)
            } else {
                self.release_view(view);
                None
            };
        match surface {
            Surface::Badge => {
                host.badge(view, TITLE, vec![], Some(badge::face(host, totals)));
            }
            Surface::Preview => host.show(
                view,
                render_summary(summarize_snapshot(&preview_snapshot()).as_ref()),
            ),
            Surface::Page => host.show(view, badge::settings(host)),
            Surface::Popup => {
                host.show(view, render_summary(totals));
            }
            _ => {}
        }
        Ok(())
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Page) {
            badge::save(host, action, value)?;
        }
        Ok(())
    }

    fn event(&mut self, _: &mut Host, event: &str) {
        if event == "run_settled" {
            self.analytics.forget("/usage");
        }
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.release_view(view);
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
    fn update(&mut self, snapshot: &Arc<Value>) {
        if !snapshot.is_null() && self.snapshot.as_ptr() != Arc::as_ptr(snapshot) {
            self.snapshot = Arc::downgrade(snapshot);
            self.totals = summarize_snapshot(snapshot);
        }
    }
}

fn summarize_snapshot(snapshot: &Value) -> Option<report::Totals> {
    (!snapshot.is_null()).then(|| report::summarize(snapshot.list("requests")))
}

fn render_summary(totals: Option<&report::Totals>) -> Value {
    let metric =
        |label: &str, value: String| text(format!("{label} {value}")).with("size", "small");
    let mut metrics = vec![
        metric("Вход", exact(totals.and_then(|totals| totals.input))),
        metric("Выход", exact(totals.and_then(|totals| totals.output))),
        metric(
            "Cache hit",
            totals
                .and_then(report::Totals::cache_hit_rate)
                .unwrap_or_else(|| "—".into()),
        ),
    ];
    if let Some(totals) = totals.filter(|totals| totals.priced > 0) {
        metrics.push(metric(
            "Стоимость",
            format!("≈ {}", report::money(totals.cost)),
        ));
    }
    row(metrics).with("gap", "medium")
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

    fn summary(snapshot: &Value) -> Value {
        render_summary(summarize_snapshot(snapshot).as_ref())
    }

    #[test]
    fn totals_are_for_one_session() {
        let parent = json!({"requests":[
            {"usage":{"input_tokens":20,"output_tokens":2}},
            {"usage":{"input_tokens":12,"output_tokens":1}},
        ]});
        let child = json!({"requests":[{"usage":{"input_tokens":91,"output_tokens":7}}]});
        for (snapshot, expected) in [
            (parent, ["Вход 32", "Выход 3", "Cache hit —"]),
            (child, ["Вход 91", "Выход 7", "Cache hit —"]),
        ] {
            let body = summary(&snapshot);
            let metrics = body.list("children");
            assert_eq!(metrics.len(), expected.len());
            for (metric, value) in metrics.iter().zip(expected) {
                assert_eq!(metric["text"], value);
            }
        }
    }

    #[test]
    fn preview_shows_only_chat_totals_with_cache_and_estimated_cost() {
        let body = summary(&preview_snapshot());
        let metrics = body.list("children");
        assert_eq!(
            metrics
                .iter()
                .map(|item| item.str("text"))
                .collect::<Vec<_>>(),
            [
                "Вход 5\u{202f}500",
                "Выход 270",
                "Cache hit 65,5 %",
                "Стоимость ≈ $0.0361"
            ]
        );
        assert!(metrics.iter().all(|metric| metric["size"] == "small"));
    }

    #[test]
    fn input_only_report_has_neither_an_output_count_nor_a_price() {
        let body = summary(&json!({"requests":[
            {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":2400}}
        ]}));
        let metrics = body.list("children");
        assert_eq!(metrics[0]["text"], "Вход 2\u{202f}400");
        assert_eq!(metrics[1]["text"], "Выход —");
        assert_eq!(metrics.len(), 3);
    }

    #[test]
    fn an_explicit_zero_counts_as_reported_and_can_be_priced() {
        let body = summary(&json!({"requests":[
            {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":2400,"output_tokens":0}}
        ]}));
        let metrics = body.list("children");
        assert_eq!(metrics[1]["text"], "Выход 0");
        assert_eq!(metrics[3]["text"], "Стоимость ≈ $0.024");
    }

    #[test]
    fn cache_hit_is_unknown_without_a_valid_input_pair() {
        let model = json!({"model":"gpt-6-astra"});
        let invalid = summary(&json!({"requests":[{
            "model": model,
            "usage":{"input_tokens":3,"output_tokens":0,"cached_input_tokens":5}
        }]}));
        assert_eq!(invalid["children"][2]["text"], "Cache hit —");
        assert_eq!(
            invalid.list("children").len(),
            3,
            "invalid raw cache must not become priced"
        );

        let unknown_input = summary(&json!({"requests":[{
            "model": model, "usage":{"output_tokens":1,"cached_input_tokens":4}
        }]}));
        assert_eq!(unknown_input["children"][2]["text"], "Cache hit —");
    }

    #[test]
    fn missing_telemetry_is_not_shown_as_zero_or_a_price() {
        let body = summary(&json!({"requests":[{"usage":null}]}));
        let metrics = body.list("children");
        assert_eq!(metrics.len(), 3);
        assert_eq!(metrics[0]["text"], "Вход —");
        assert_eq!(metrics[1]["text"], "Выход —");
    }

    #[test]
    fn rebinding_to_settings_releases_only_that_usage_poll() {
        let mut host = Host::default();
        host.session = Some("/fixture".into());
        let mut usage = Usage::default();
        for view in ["a", "b"] {
            usage.render(&mut host, view, Surface::Popup, None).unwrap();
        }
        usage.summary.update(&Arc::new(preview_snapshot()));
        usage.render(&mut host, "a", Surface::Page, None).unwrap();
        assert_eq!(usage.poll(), Some(POLL));
        assert!(usage.summary.totals.is_some());
        usage.closed(&mut host, "b");
        assert_eq!(usage.poll(), None);
        assert!(usage.summary.totals.is_none());
    }

    #[test]
    fn a_cache_miss_keeps_the_last_confirmed_totals() {
        let mut cache = SummaryCache::default();
        cache.update(&Arc::new(preview_snapshot()));
        cache.update(&Arc::new(Value::Null));
        assert_eq!(cache.totals.as_ref().unwrap().output, Some(270));
        cache.update(&Arc::new(
            json!({"requests":[{"usage":{"output_tokens":280}}]}),
        ));
        assert_eq!(cache.totals.as_ref().unwrap().output, Some(280));
    }
}
