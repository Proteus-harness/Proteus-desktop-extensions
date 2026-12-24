mod badge;
mod report;
#[path = "../../../support/ordered_visual_choice.rs"]
mod visual_choice;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use proteus_extension::ui::{Node, button, note, row, stack, text};
use proteus_extension::{
    ApiError, Extension, Host, HttpPending, Result, Surface, Value, ValueExt, ViewReaders, exact,
    run,
};

// A deadline is armed only by a changed request signal, never by a successful GET.
const LIVE_INTERVAL: Duration = Duration::from_secs(10);
const RETRIES: [Duration; 2] = [Duration::from_secs(15), Duration::from_secs(60)];
const TITLE: &str = "Объём сессии";

#[derive(Default)]
struct Usage {
    views: ViewReaders,
    origin: Option<String>,
    signals: Signals,
    refresh: Refresh,
    next_live: Option<Instant>,
    route: Route,
    retries: usize,
    revision: Option<String>,
    // Only derived totals survive a read; a cache miss need not erase them.
    totals: Option<report::Totals>,
    totals_epoch: u64,
    popup_publications: HashMap<String, (u64, bool)>,
}

// Desktop publishes context usage with TokenUsageUpdated. The first delta of
// a new request can also advance TTFT samples with the same input token count.
// Neither counter is itself a usage total. Ignore live TPS and config churn.
#[derive(Default, Eq, PartialEq)]
struct Signals {
    input: Option<u64>,
    samples: Option<u64>,
}

impl Signals {
    fn read(state: &Value) -> Self {
        Self {
            input: state["context"]["used"].as_u64(),
            samples: state["generation_metrics"]["ttft_samples"].as_u64(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Route {
    #[default]
    Probe,
    Summary,
    CacheOnce,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Trigger {
    Live,
    Immediate,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Refresh {
    #[default]
    Requested,
    Pending,
    Superseded(Trigger),
    Live(Instant),
    Retry(Instant),
    Idle,
    Failed,
}

impl Usage {
    fn set_totals(&mut self, totals: report::Totals) {
        if self.totals.as_ref() != Some(&totals) {
            self.totals = Some(totals);
            self.totals_epoch = self.totals_epoch.wrapping_add(1);
        }
    }

    fn release_view(&mut self, host: &Host, view: &str) {
        self.popup_publications.remove(view);
        if self.views.release(view) {
            host.invalidate_http_reads();
            // Reopening a popup must not replenish the one-shot cache probe.
            *self = Self {
                origin: self.origin.take(),
                route: if self.route == Route::CacheOnce {
                    Route::Summary
                } else {
                    self.route
                },
                ..Self::default()
            };
        }
    }

    fn changed(&mut self, trigger: Trigger) {
        match self.refresh {
            Refresh::Idle | Refresh::Failed | Refresh::Live(_) => {
                self.retries = 0;
                self.refresh = match trigger {
                    Trigger::Immediate => Refresh::Requested,
                    Trigger::Live => Refresh::Live(self.next_live.unwrap_or_else(Instant::now)),
                };
            }
            // Dropping an SDK waiter doesn't stop a replay on the server.
            // Drain one obsolete read, then fetch once for all newer signals.
            Refresh::Pending | Refresh::Superseded(Trigger::Live) => {
                self.refresh = Refresh::Superseded(trigger);
            }
            Refresh::Requested | Refresh::Superseded(Trigger::Immediate) | Refresh::Retry(_) => {}
        }
    }

    fn failed(&mut self, now: Instant, status: Option<u16>) {
        let permanent = status
            .is_some_and(|code| (400..500).contains(&code) && !matches!(code, 408 | 409 | 429));
        self.refresh = match RETRIES.get(self.retries) {
            Some(delay) if !permanent => {
                self.retries += 1;
                Refresh::Retry(now + *delay)
            }
            _ => Refresh::Failed,
        };
    }

    fn read_totals(&mut self, host: &Host, view: &str) {
        let origin = host.server.as_ref().map(|server| &server.origin);
        if self.origin.as_ref() != origin {
            host.invalidate_http_reads();
            *self = Self {
                views: std::mem::take(&mut self.views),
                origin: origin.cloned(),
                ..Self::default()
            };
        }
        self.views.acquire(host, view);
        let signals = Signals::read(host.state.as_ref().unwrap_or(&Value::Null));
        if self.signals != signals {
            self.signals = signals;
            self.changed(Trigger::Live);
        }
        match self.refresh {
            Refresh::Idle | Refresh::Failed => return,
            // The session-wide tick subscribes every reader. An explicit
            // render of one reader must not consume the others' deadline.
            Refresh::Retry(_) | Refresh::Live(_) if !host.is_poll_render() => return,
            Refresh::Live(_) => self.next_live = Some(Instant::now() + LIVE_INTERVAL),
            _ => {}
        }
        // Each rendering reader must join the deferred GET so the SDK wakes
        // both popup and badge, including after an unrelated explicit render.
        let reply = self.fetch(host);
        if reply.as_ref().is_err_and(|e| e.is::<HttpPending>()) {
            if !matches!(self.refresh, Refresh::Superseded(_)) {
                self.refresh = Refresh::Pending;
            }
            return;
        }
        host.invalidate_http_reads();
        let cache = self.route == Route::CacheOnce;
        self.route = Route::Summary;
        if let Refresh::Superseded(trigger) = self.refresh
            && reply.is_ok()
        {
            // Do not install even a valid revision from the obsolete read.
            let now = Instant::now();
            self.refresh = Refresh::Live(match trigger {
                Trigger::Immediate => now,
                Trigger::Live => self.next_live.unwrap_or(now),
            });
            return;
        }
        if cache {
            // No retries or unqualified /usage after a cache miss or error.
            self.refresh = match reply.as_deref().ok().and_then(|v| v["requests"].as_array()) {
                Some(rows) => {
                    self.set_totals(report::summarize(rows));
                    Refresh::Idle
                }
                None => Refresh::Failed,
            };
        } else if let Err(error) = reply.and_then(|snapshot| self.update_summary(&snapshot)) {
            self.failed(
                Instant::now(),
                error.downcast_ref::<ApiError>().map(|e| e.status),
            );
        } else {
            self.refresh = Refresh::Idle;
        }
    }

    fn fetch(&mut self, host: &Host) -> Result<Arc<Value>> {
        if self.route != Route::CacheOnce {
            let result = self.summary(host);
            // A 404 can also mean session loss. Only the initial probe may use
            // compatibility mode, never a conditional read or a failed retry.
            let unsupported = result.as_ref().is_err_and(|error| {
                error
                    .downcast_ref::<ApiError>()
                    .is_some_and(|e| matches!(e.status, 404 | 405))
            });
            if self.route != Route::Probe || !unsupported {
                return result;
            }
            host.invalidate_http_reads();
            self.route = Route::CacheOnce;
            self.refresh = Refresh::Requested;
        }
        host.deferred_cached_usage()
    }

    fn summary(&self, host: &Host) -> Result<Arc<Value>> {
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
        // Even a missing route is not permission to load the entire ledger.
        host.deferred_usage_summary(&query)
    }

    fn update_summary(&mut self, snapshot: &Value) -> Result {
        if snapshot["unchanged"] == true {
            if self.revision.is_none() || self.totals.is_none() {
                proteus_extension::bail!("unchanged usage without a prior summary");
            }
        } else {
            let totals = report::summary(snapshot)?;
            self.revision = snapshot
                .opt_str("revision")
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .map(str::to_owned);
            self.set_totals(totals);
        }
        Ok(())
    }
}

impl Extension for Usage {
    fn project_session_state() -> Option<fn(&mut Value)> {
        Some(|state| {
            if let Some(state) = state.as_object_mut() {
                state.retain(|key, _| matches!(key.as_str(), "context" | "generation_metrics"));
                for (key, field) in [("context", "used"), ("generation_metrics", "ttft_samples")] {
                    if let Some(fields) = state.get_mut(key).and_then(Value::as_object_mut) {
                        fields.retain(|key, _| key == field);
                    }
                }
            }
        })
    }

    fn session_state_render_key() -> Option<fn(&Value) -> &Value> {
        Some(|state| state)
    }

    fn poll_during_input() -> bool {
        true
    }

    fn poll(&self) -> Option<Duration> {
        if self.views.is_empty() {
            return None;
        }
        let (Refresh::Retry(at) | Refresh::Live(at)) = self.refresh else {
            return None;
        };
        Some(at.saturating_duration_since(Instant::now()))
    }

    fn poll_ready(&self) -> bool {
        self.poll() == Some(Duration::ZERO)
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        // A view ID can be rebound without closing. Only popup and metric
        // badges read usage; settings, demos and title/icon badges do not.
        let badge = (surface == Surface::Badge).then(|| badge::Mode::read(host.preferences()));
        // A missing snapshot and an empty ledger look alike, but the cache
        // still distinguishes them: only the latter replaces confirmed data.
        let empty = report::Totals::default();
        let reader = surface == Surface::Popup || badge.is_some_and(badge::Mode::needs_usage);
        if surface != Surface::Popup {
            self.popup_publications.remove(view);
        }
        let totals = if reader
            && host.session.as_deref().is_some_and(|s| !s.is_empty())
            && host.server.is_some()
        {
            self.read_totals(host, view);
            self.totals.as_ref().unwrap_or(&empty)
        } else {
            self.release_view(host, view);
            // A session-wide tick has no new inputs for this view.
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
            Surface::Popup => {
                // An unchanged total may still need to show or clear Retry.
                let stamp = (self.totals_epoch, self.refresh == Refresh::Failed);
                if host.is_background_render()
                    && host.is_shown(view)
                    && self.popup_publications.get(view) == Some(&stamp)
                {
                    return Ok(());
                }
                let mut body = popup(totals);
                if self.refresh == Refresh::Failed {
                    body = stack(vec![
                        body,
                        row(vec![
                            note("Не удалось обновить данные."),
                            button("Повторить", "refresh").with("icon", "refresh-cw"),
                        ]),
                    ]);
                }
                host.show(view, body);
                if let Some(previous) = self.popup_publications.get_mut(view) {
                    *previous = stamp;
                } else {
                    self.popup_publications.insert(view.to_owned(), stamp);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Page) {
            badge::save(host, action, value)?;
        } else if host.surface(view) == Some(Surface::Popup)
            && action == "refresh"
            && self.refresh == Refresh::Failed
        {
            self.changed(Trigger::Immediate);
        }
        Ok(())
    }

    fn event(&mut self, _: &mut Host, event: &str) {
        // SDK instances and reader lifetime handle chat changes. Desktop
        // can re-announce the same snapshot and session_opened on a rehost.
        if event == "run_settled" {
            self.changed(Trigger::Immediate);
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
        let snapshot: Value = text.parse()?;
        Ok((!snapshot.is_null()).then(|| report::summarize(snapshot.list("requests"))))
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
    fn rebinding_to_settings_releases_only_that_usage_reader() {
        let mut host = Host::default();
        let mut usage = Usage::default();
        for view in ["a", "b"] {
            usage.views.acquire(&host, view);
        }
        usage.totals = Some(report::Totals::example());
        usage.failed(Instant::now(), None);
        usage.render(&mut host, "a", Surface::Page, None).unwrap();
        assert!(
            usage
                .poll()
                .is_some_and(|remaining| remaining <= RETRIES[0])
        );
        assert!(usage.totals.is_some());
        usage.closed(&mut host, "b");
        assert_eq!(usage.poll(), None);
        assert!(usage.totals.is_none());
    }

    #[test]
    fn live_changes_keep_one_deadline_and_settlement_flushes_it() {
        let mut host = Host::default();
        let next = Instant::now() + LIVE_INTERVAL;
        let mut usage = Usage {
            refresh: Refresh::Idle,
            next_live: Some(next),
            ..Usage::default()
        };
        usage.views.acquire(&host, "metric");
        assert_eq!(usage.poll(), None);
        for _ in 0..50 {
            usage.changed(Trigger::Live);
            assert_eq!(usage.refresh, Refresh::Live(next));
        }
        usage.event(&mut host, "run_settled");
        assert_eq!(usage.refresh, Refresh::Requested);
        assert_eq!(usage.poll(), None);
    }

    #[test]
    fn retry_budget_survives_redraws_and_stops_until_new_activity() {
        let mut host = Host::default();
        let mut usage = Usage::default();
        usage.views.acquire(&host, "metric");
        let now = Instant::now();
        for (error, delay) in [(None, 15), (Some(503), 60)] {
            usage.failed(now, error);
            let retry = Refresh::Retry(now + Duration::from_secs(delay));
            for event in ["navigation_changed", "session_opened", "run_settled"] {
                usage.event(&mut host, event);
                assert_eq!(usage.refresh, retry);
                assert!(usage.poll().is_some());
            }
        }
        usage.failed(now, None);
        assert_eq!(usage.refresh, Refresh::Failed);
        usage.event(&mut host, "navigation_changed");
        assert_eq!(usage.poll(), None);
        assert_eq!(usage.refresh, Refresh::Failed);
        usage.event(&mut host, "run_settled");
        assert_eq!(usage.refresh, Refresh::Requested);
        usage.failed(now, Some(429));
        assert_eq!(usage.refresh, Refresh::Retry(now + RETRIES[0]));
        usage.failed(now, Some(404));
        assert_eq!(usage.refresh, Refresh::Failed);
        assert_eq!(usage.poll(), None);
    }

    #[test]
    fn projection_keeps_request_signals_but_not_streaming_rates_or_config() {
        let project = Usage::project_session_state().unwrap();
        let mut state = json!({"config":{"large":true}, "context":{"used":41,"max":80},
            "generation_metrics":{"ttft_samples":12, "live_tps":50.8}, "pending":{}});
        let expected = json!({"context":{"used":41}, "generation_metrics":{"ttft_samples":12}});
        project(&mut state);
        assert_eq!(state, expected);
        state["config"] = json!({"another":true});
        project(&mut state);
        assert_eq!(state, expected);
    }

    #[test]
    fn a_cache_miss_or_bad_summary_keeps_the_last_confirmed_totals_and_revision() {
        let mut cache = Usage::default();
        let unchanged = json!({"unchanged":true});
        assert!(cache.update_summary(&unchanged).is_err());
        cache
            .update_summary(&json!({"revision":"current", "input":7, "output":270,
            "requests":1, "cache_input":0,"cache_hits":0,"cache_unmeasured":1,
            "mean":{"n":0,"sum":0},"recent":{"n":0,"sum":0},"groups":[]}))
            .unwrap();
        assert!(cache.update_summary(&Value::Null).is_err());
        assert!(cache.update_summary(&json!({"revision":"bad"})).is_err());
        cache.update_summary(&unchanged).unwrap();
        assert_eq!(cache.totals.as_ref().unwrap().output, Some(270));
        assert_eq!(cache.revision.as_deref(), Some("current"));
        cache
            .update_summary(&json!({"requests":0, "cache_input":0,"cache_hits":0,
            "cache_unmeasured":0,"mean":{"n":0,"sum":0},"recent":{"n":0,"sum":0},"groups":[]}))
            .unwrap();
        assert_eq!(cache.totals.as_ref().unwrap().output, None);
        assert_eq!(cache.revision, None);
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
