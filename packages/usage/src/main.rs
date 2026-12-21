mod badge;
mod report;
#[path = "../../../support/ordered_visual_choice.rs"]
mod visual_choice;

use std::time::{Duration, Instant};

use proteus_extension::ui::{Node, note, row, stack, text};
use proteus_extension::{
    ApiError, Extension, Host, HttpPending, Result, Surface, Value, ValueExt, ViewReaders, exact,
    run,
};

const POLL: Duration = Duration::from_secs(5);
const TITLE: &str = "Объём сессии";

#[derive(Default)]
struct Usage {
    views: ViewReaders,
    origin: Option<String>,
    wake: Option<Wake>,
    revision: Option<String>,
    legacy: bool,
    // Only derived totals survive a read; a cache miss need not erase them.
    totals: Option<report::Totals>,
}

// Only a failed read must wait even if another run settles. No wake is
// scheduled while the SDK owns a pending request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Wake {
    Fresh(Instant),
    Retry(Instant),
}

impl Usage {
    fn reset(&mut self, host: &Host, origin: Option<&String>) {
        host.invalidate_http_reads();
        self.origin = origin.cloned();
        self.wake = None;
        self.totals = None;
        self.revision = None;
        self.legacy = false;
    }

    fn release_view(&mut self, host: &Host, view: &str) {
        if self.views.release(view) {
            self.reset(host, None);
        }
    }

    fn read_totals(&mut self, host: &Host, view: &str) -> Option<&report::Totals> {
        if host.session.as_deref().is_none_or(str::is_empty) {
            self.release_view(host, view);
            return None;
        }
        self.views.acquire(host, view);
        let origin = host.server.as_ref().map(|server| &server.origin);
        if self.origin.as_ref() != origin {
            self.reset(host, origin);
        }
        if self.poll().is_none_or(|remaining| remaining.is_zero()) {
            match self.refresh(host) {
                Ok(()) => host.invalidate_http_reads(),
                Err(error) if error.is::<HttpPending>() => self.wake = None,
                Err(_) => {
                    host.invalidate_http_reads();
                    self.wake = Some(Wake::Retry(Instant::now() + POLL));
                }
            }
        }
        self.totals.as_ref()
    }

    fn refresh(&mut self, host: &Host) -> Result {
        if !self.legacy {
            let window = report::WINDOW.to_string();
            let split = report::SPLIT.to_string();
            let models = report::model_filter();
            let mut query = vec![
                ("window", window.as_str()),
                ("split", split.as_str()),
                ("models", models.as_str()),
            ];
            if let Some(revision) = self.revision.as_deref() {
                query.push(("if_current", revision));
            }
            match host.deferred_shared_api("/usage/summary", &query) {
                Ok(snapshot) => return self.update_summary(&snapshot),
                // Only an older server lacks this route. Never turn a lost
                // session or transient failure into a second, unbounded read.
                Err(error)
                    if error.downcast_ref::<ApiError>().is_some_and(|e| {
                        e.status == 404 && e.message == "unknown app-server HTTP endpoint"
                    }) =>
                {
                    self.legacy = true
                }
                Err(error) => return Err(error),
            }
        }
        self.update(host.deferred_shared_api("/usage", &[])?.as_ref());
        Ok(())
    }

    fn update_summary(&mut self, snapshot: &Value) -> Result {
        if snapshot["unchanged"] == true {
            if self.revision.is_none() || self.totals.is_none() {
                proteus_extension::bail!("unchanged usage without a prior summary");
            }
        } else if !snapshot.is_null() {
            let totals = report::summary(snapshot)?;
            self.revision = snapshot
                .opt_str("revision")
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .map(str::to_owned);
            self.totals = Some(totals);
        }
        self.wake = Some(Wake::Fresh(Instant::now() + POLL));
        Ok(())
    }

    fn update(&mut self, snapshot: &Value) {
        if !snapshot.is_null() {
            self.totals = Some(report::summarize(snapshot.list("requests")));
        }
        self.wake = Some(Wake::Fresh(Instant::now() + POLL));
    }
}

impl Extension for Usage {
    fn poll_during_input() -> bool {
        true
    }

    fn poll(&self) -> Option<Duration> {
        if self.views.is_empty() {
            return None;
        }
        let (Wake::Fresh(at) | Wake::Retry(at)) = self.wake?;
        Some(at.saturating_duration_since(Instant::now()))
    }

    fn poll_ready(&self) -> bool {
        self.poll() == Some(Duration::ZERO)
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        // A view ID can be rebound without closing. Only popup and metric
        // badges own a usage poll; settings, demos and title/icon badges do not.
        let badge = (surface == Surface::Badge).then(|| badge::Mode::read(host.preferences()));
        // A missing snapshot and an empty ledger look alike, but the cache
        // still distinguishes them: only the latter replaces confirmed data.
        let empty = report::Totals::default();
        let totals = if surface == Surface::Popup || badge.is_some_and(badge::Mode::needs_usage) {
            self.read_totals(host, view).unwrap_or(&empty)
        } else {
            self.release_view(host, view);
            // A session-wide ledger timer has no new inputs for this view.
            // Explicit renders and preference changes still publish normally.
            if host.is_poll_render() {
                return Ok(());
            }
            &empty
        };
        if let Some(mode) = badge {
            let face = mode.face(host.preferences(), totals);
            let lines = mode.cache_notice(totals).into_iter().collect();
            host.badge(view, TITLE, lines, Some(face));
            return Ok(());
        }
        match surface {
            Surface::Preview => host.show(view, popup(&report::Totals::example())),
            Surface::Page => host.show(view, badge::settings(host.preferences())),
            Surface::Popup => host.show(view, popup(totals)),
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

    fn event(&mut self, host: &mut Host, event: &str) {
        if matches!(event, "session_opened" | "run_settled") {
            host.invalidate_http_reads();
            if matches!(self.wake, Some(Wake::Fresh(_))) {
                self.wake = None;
            }
        }
    }

    fn closed(&mut self, host: &mut Host, view: &str) {
        self.release_view(host, view);
    }
}

fn popup(totals: &report::Totals) -> Value {
    let summary = render_summary(totals);
    let cost_coverage = totals
        .cost
        .filter(|cost| cost.requests < totals.requests)
        .map(|cost| {
            note(format!(
                "Стоимость оценена для {} из {} запросов.",
                cost.requests, totals.requests
            ))
        });
    if totals.requests < 2 || totals.mean.n == 0 {
        return match cost_coverage {
            Some(coverage) => stack(vec![summary, coverage]).with("gap", "small"),
            None => summary,
        };
    }
    let mut rows = vec![summary];
    rows.extend(cost_coverage);
    let line = |name: &str, value: String| row(vec![note(name), text(value).with("size", "small")]);
    let n = totals.mean.n;
    let coverage = if n == totals.requests {
        n.to_string()
    } else {
        format!("{n} из {}", totals.requests)
    };
    rows.push(line(
        &format!("Среднее по запросам · {coverage}"),
        totals.mean.percent(),
    ));
    if totals.requests > report::WINDOW {
        let title = if totals.recent.n == report::WINDOW {
            format!("За последние {}", report::WINDOW)
        } else {
            format!(
                "За последние {} · с данными {}",
                report::WINDOW,
                totals.recent.n
            )
        };
        rows.push(line(&title, totals.recent.percent()));
    }
    rows.push(line(
        "Последний запрос",
        totals.last.map(report::rate).unwrap_or_else(|| "—".into()),
    ));
    stack(rows).with("gap", "small")
}

fn render_summary(totals: &report::Totals) -> Value {
    let metric =
        |label: &str, value: String| text(format!("{label} {value}")).with("size", "small");
    let mut metrics = vec![
        metric("Вход", exact(totals.input)),
        metric("Выход", exact(totals.output)),
        metric(
            "Cache hit",
            totals
                .cache_hit_percent()
                .map(|n| format!("{n} %"))
                .unwrap_or_else(|| "—".into()),
        ),
    ];
    if let Some(cost) = totals.cost {
        metrics.push(metric("Стоимость", format!("≈ {}", cost.display())));
    }
    row(metrics).with("gap", "medium")
}

fn main() {
    run(Usage::default());
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    fn telemetry_fixture() -> Value {
        json!({"requests":[
            {"model":{"model":"gpt-6-astra"},"usage":{"input_tokens":2400,"output_tokens":180,"cached_input_tokens":1200}},
            {"model":{"model":"gpt-6-astra"},"usage":{"input_tokens":3100,"output_tokens":90,"cached_input_tokens":2400}}
        ]})
    }

    fn cached_totals(text: &str) -> Result<Option<report::Totals>> {
        let mut cache = Usage::default();
        cache.update(&text.parse()?);
        Ok(cache.totals)
    }

    #[test]
    fn cached_totals_accept_legacy_shapes_and_reject_incomplete_history() {
        assert!(cached_totals("null").unwrap().is_none());
        let empty = render_summary(&report::Totals::default());
        for text in [
            "[]",
            r#"[[{"usage":{"input_tokens":4}}]]"#,
            "true",
            "{}",
            r#"{"requests": "old"}"#,
            r#"{"requests":null}"#,
            r#"{"requests":[null,false,{},{"usage":null}]}"#,
            r#"{"requests":[{"usage":{"input_tokens":6}}],"requests":[]}"#,
        ] {
            let totals = cached_totals(text).unwrap().unwrap();
            assert_eq!(render_summary(&totals), empty, "{text}");
        }
        let partial = cached_totals(
            r#"{"requests":[{"usage":{"output_tokens":12}},{"usage":{"input_tokens":-1}}],"extra":true}"#,
        ).unwrap().unwrap();
        assert_eq!((partial.input, partial.output), (None, Some(12)));
        assert!(partial.cost.is_none() && partial.cache_hit_percent().is_none());
        let fixture = cached_totals(&telemetry_fixture().to_string()).unwrap();
        assert_eq!(
            render_summary(&fixture.unwrap()),
            render_summary(&report::Totals::example())
        );
        for invalid in [
            "{",
            r#"{"requests":[{}, "#,
            r#"{"requests":[]} false"#,
            r#"{"other":1e999}"#,
            r#"{"other":"\!","requests":[]}"#,
        ] {
            assert!(cached_totals(invalid).is_err());
        }
    }

    #[test]
    fn usage_rows_validate_extra_fields_and_use_last_matching_key() {
        let text = r#"{"requests":[null,42,-5,0.1,false,"old",[],
            [{"usage":{"input_tokens":99}}],
            {"usage":{"input_tokens":10},"model":null,"extra":{"usage":{}},
             "us\u0061ge":{"input_tokens":5,"output_tokens":0},
             "model":{"model":"gpt-6-astra"},
             "metadata":{"usage":{"input_tokens":99},"x":[{"model":null}]}}]}"#;
        let totals = cached_totals(text).unwrap().unwrap();
        assert_eq!((totals.input, totals.output), (Some(5), Some(0)));
        assert_eq!(
            totals.cost.map(report::EstimatedCost::display).as_deref(),
            Some("$0.00005")
        );
        for invalid in [
            r#"{"requests":[{"other":1e999}]}"#,
            r#"{"requests":[{"other":"\ud800"}]}"#,
            r#"{"requests":[[{"other":1e999}]]}"#,
            r#"{"requests":[{"extra":[{"usage":[{"ignored":1e999}]}]}]}"#,
            r#"{"requests":[{"extra":{"model":{"\ud800":true}}}]}"#,
        ] {
            assert!(cached_totals(invalid).is_err());
        }
    }

    fn summary(snapshot: &Value) -> Value {
        render_summary(&report::summarize(snapshot.list("requests")))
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
    fn partial_zero_estimate_has_coverage_without_cache_measurements() {
        let rows = [
            json!({"model":{"model":"gpt-6-astra"},"usage":{"input_tokens":0,"output_tokens":0}}),
            json!({"model":{"model":"unpriced-fixture"},"usage":{"input_tokens":7,"output_tokens":1}}),
        ];
        let totals = report::summarize(&rows);
        assert_eq!(totals.mean.n, 0);
        let popup = popup(&totals);
        assert_eq!(
            popup["children"][0]["children"][3]["text"],
            "Стоимость ≈ $0.00"
        );
        assert_eq!(
            popup["children"][1]["text"],
            "Стоимость оценена для 1 из 2 запросов."
        );
    }

    #[test]
    fn preview_shows_only_chat_totals_with_cache_and_estimated_cost() {
        let body = render_summary(&report::Totals::example());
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

        let free = summary(&json!({"requests":[
            {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":0,"output_tokens":0}}
        ]}));
        assert_eq!(free["children"][3]["text"], "Стоимость ≈ $0.00");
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
        usage.update(&telemetry_fixture());
        usage.render(&mut host, "a", Surface::Page, None).unwrap();
        assert!(usage.poll().is_some_and(|remaining| remaining <= POLL));
        assert!(usage.totals.is_some());
        usage.closed(&mut host, "b");
        assert_eq!(usage.poll(), None);
        assert!(usage.totals.is_none());
    }

    #[test]
    fn a_settled_run_invalidates_freshness_without_forgetting_the_display() {
        let mut usage = Usage::default();
        let mut host = Host::default();
        usage.update(&telemetry_fixture());
        let fetched = usage.wake;
        assert!(fetched.is_some());
        usage.event(&mut host, "navigation_changed");
        assert_eq!(usage.wake, fetched);
        usage.event(&mut host, "run_settled");
        assert!(usage.wake.is_none());
        assert_eq!(usage.totals.as_ref().unwrap().output, Some(270));
        let retry = Some(Wake::Retry(Instant::now() + POLL));
        usage.wake = retry;
        for event in ["session_opened", "run_settled"] {
            usage.event(&mut host, event);
            assert_eq!(usage.wake, retry);
        }
        usage.update(&Value::Null);
        assert!(usage.wake.is_some());
        usage.event(&mut host, "session_opened");
        assert!(usage.wake.is_none());
        assert_eq!(usage.totals.as_ref().unwrap().output, Some(270));
    }

    #[test]
    fn a_cache_miss_keeps_the_last_confirmed_totals() {
        let mut cache = Usage::default();
        cache.update(&Value::Null);
        assert!(cache.totals.is_none());
        cache.update(&telemetry_fixture());
        cache.update(&Value::Null);
        assert_eq!(cache.totals.as_ref().unwrap().output, Some(270));
        cache.update(&json!({"requests":[{"usage":{"output_tokens":280}}]}));
        assert_eq!(cache.totals.as_ref().unwrap().output, Some(280));
        cache.update(&json!({"requests":[]}));
        assert_eq!(cache.totals.as_ref().unwrap().output, None);
    }
}

#[cfg(test)]
#[test]
fn cache_widget_separates_token_weighting_from_request_averages() {
    use proteus_extension::json;
    let mut rows = vec![json!({"usage":{"input_tokens":100,"cached_input_tokens":100}})];
    rows.extend((0..19).map(|_| json!({"usage":{"input_tokens":10,"cached_input_tokens":0}})));
    rows.push(json!({"usage":{"input_tokens":10,"cached_input_tokens":5}}));
    let totals = report::summarize(&rows);
    assert_eq!(totals.cache_hit_percent().unwrap().to_string(), "35");
    assert_eq!(totals.mean.percent(), "7,1 %");
    assert_eq!(totals.recent.percent(), "2,5 %");
    assert_eq!(totals.last, Some(0.5));
    let frame = popup(&totals);
    assert_eq!(frame["children"][2]["children"][1]["text"], "2,5 %");
    assert_eq!(frame["children"][3]["children"][1]["text"], "50 %");
    rows.extend([
        json!({"usage":{"input_tokens":0,"cached_input_tokens":0}}),
        json!({"usage":{"input_tokens":10,"cached_input_tokens":12}}),
        json!({"usage":{"input_tokens":10}}),
    ]);
    let totals = report::summarize(&rows);
    assert_eq!(totals.mean.n, 21);
    assert_eq!(totals.recent.n, 17);
    assert_eq!(totals.last, None);
    assert_eq!(popup(&totals)["children"][3]["children"][1]["text"], "—");
}
