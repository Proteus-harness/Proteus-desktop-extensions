mod describe;
mod fetch;
mod recent;
mod view;

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use describe::{BadgeSummary, describe, remaining_number};
use proteus_extension::ui::{
    Node as _, badge_preview_with, checkbox, metric_badge, setting_reset, setting_row, stack,
};
use proteus_extension::{
    Extension, Host, Result, Surface, Value, ValueExt, ViewReaders, bail, json, run,
};

const REFRESH: Duration = Duration::from_secs(60);
const HIDE_BY_DEFAULT: bool = false;
const HIDE_ZERO_CREDITS: &str = "hide_zero_credits";
const RESET_ZERO_CREDITS: &str = "reset_hide_zero_credits";
const PREVIEW_TIME: f64 = 1803978000.;

#[derive(Default)]
struct Quota {
    // Only badges and popups can publish a completed quota request.
    live_views: ViewReaders,
    popup_views: ViewReaders,
    popup_clock: Option<Instant>,
    clock_only_poll: Cell<bool>,
    // The SDK owns the session. An active session can have a null model.
    active_config: Option<Rc<Value>>,
    response: Option<std::result::Result<Rc<Value>, String>>,
    expiry: Option<Expiry>,
    stale: bool,
    request: Option<Refresh>,
    expedite_next_poll: Cell<bool>,
}

// A retry still owns the failed badge, but not its old retry action.
enum Reading<'a> {
    Ready(&'a Value),
    Empty(&'static str),
    Retrying,
    Failed(&'a str),
}

// A reusable reading owns its deadline even when it was too large to share.
enum Expiry {
    Local(Instant),
    Reusable(recent::Freshness),
}

// A cache publication belongs to an admitted fetch, never to a retry
// waiting for a free slot.
struct Refresh {
    pending: fetch::Pending,
    share: Option<recent::Request>,
}

fn quota_config(state: &Value) -> &Value {
    let config = state.at("config");
    if config.at("model").is_null() {
        &Value::Null
    } else {
        config
    }
}

fn live_surface(surface: Surface) -> bool {
    matches!(surface, Surface::Badge | Surface::Popup)
}

impl Extension for Quota {
    fn project_session_state() -> Option<fn(&mut Value)> {
        Some(|state| {
            // Retain the complete model (including provider-specific fields) for
            // invalidation, not the unrelated tools and execution of parked chats.
            if let Some(fields) = state.as_object_mut() {
                fields.retain(|key, _| key == "config");
                if let Some(config) = fields.get_mut("config").and_then(Value::as_object_mut) {
                    config.retain(|key, _| {
                        matches!(
                            key.as_str(),
                            "model" | "profile" | "config_path" | "config_files" | "module_epoch"
                        )
                    });
                }
            }
        })
    }

    fn session_state_render_key() -> Option<fn(&Value) -> &Value> {
        Some(quota_config)
    }

    fn poll_during_input() -> bool {
        true
    }

    fn poll(&self) -> Option<Duration> {
        self.active_config.as_ref()?;
        if self.live_views.is_empty() {
            return None;
        }
        if self.expedite_next_poll.take() {
            return Some(Duration::ZERO);
        }
        let now = Instant::now();
        let network = if self.request.is_some() {
            fetch::POLL
        } else {
            self.deadline()
                .map_or(Duration::ZERO, |at| at.saturating_duration_since(now))
                .max(fetch::POLL)
        };
        Some(
            self.popup_clock
                .map_or(network, |at| network.min(at.saturating_duration_since(now))),
        )
    }

    fn poll_ready(&self) -> bool {
        let network = self
            .request
            .as_ref()
            .map_or_else(|| self.due(), |request| request.pending.begin_poll());
        let clock = self.popup_clock.is_some_and(|at| Instant::now() >= at);
        self.clock_only_poll.set(clock && !network);
        clock || network
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        let clock_only = host.is_poll_render() && self.clock_only_poll.get();
        if clock_only && surface != Surface::Popup {
            return Ok(());
        }
        // A view ID can change surface without a close callback.
        if surface != Surface::Popup {
            self.release_popup(view);
        }
        if !live_surface(surface) {
            self.live_views.release(view);
        }
        let hide_zero = hide_zero_credits(host);
        if surface == Surface::Preview {
            let sample = preview();
            let (children, left) = view::render(&sample, PREVIEW_TIME, hide_zero);
            let body = stack(children).with("gap", "medium");
            let root = match left {
                Some(left) => badge_preview_with(host, body, || badge_face(host, left)),
                None => body,
            };
            host.show(view, root);
            return Ok(());
        }
        if surface == Surface::Page {
            let credits = setting_row(
                "zero-credits",
                "Скрывать нулевой баланс кредитов",
                checkbox("", hide_zero, HIDE_ZERO_CREDITS),
            )
            .maybe(
                "reset",
                (!hide_zero).then(|| setting_reset(RESET_ZERO_CREDITS)),
            );
            host.show(
                view,
                stack(vec![
                    metric_badge::page(host, HIDE_BY_DEFAULT, true),
                    credits,
                ]),
            );
            return Ok(());
        }
        if !live_surface(surface) {
            bail!("Unsupported quota surface");
        }
        let config = quota_config(host.state.as_ref().unwrap_or(&Value::Null));
        let active_config = host.session.as_ref().map(|_| config);
        if self.active_config.as_deref() != active_config {
            let opening = self.active_config.as_deref().is_none_or(Value::is_null);
            *self = Quota {
                live_views: std::mem::take(&mut self.live_views),
                popup_views: std::mem::take(&mut self.popup_views),
                ..Quota::default()
            };
            if let Some(config) = active_config
                && (!opening || !self.restore(host, config))
            {
                self.active_config = Some(Rc::new(config.clone()));
            }
        }
        self.live_views.acquire(host, view);
        if surface == Surface::Popup {
            self.popup_views.acquire(host, view);
            self.popup_clock = None;
        }
        if !clock_only {
            self.refresh(host);
        }
        let reading = self.reading();
        let popup = |children| stack(children).with("gap", "small");
        let message = match reading {
            Reading::Ready(snapshot) => {
                if surface == Surface::Popup {
                    let instant = Instant::now();
                    let wall = now();
                    let next = view::next_reset_redraw(snapshot, wall);
                    host.show(view, popup(view::render(snapshot, wall, hide_zero).0));
                    self.popup_clock = next.map(|wait| instant + wait);
                } else {
                    Self::present(host, view, snapshot, hide_zero);
                }
                return Ok(());
            }
            Reading::Empty(message) => message.into(),
            Reading::Retrying => "Загрузка…".into(),
            Reading::Failed(error) => format!("Не удалось получить: {error}"),
        };
        if surface == Surface::Popup {
            let retry = matches!(reading, Reading::Failed(_));
            host.show(view, popup(view::status(message, retry)));
        } else {
            let hide = matches!(reading, Reading::Empty(_))
                && metric_badge::hide_when_empty(host, HIDE_BY_DEFAULT);
            host.send_badge(view, "Лимиты модели", vec![message], None, hide);
        }
        Ok(())
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.live_views.release(view);
        self.release_popup(view);
    }

    fn event(&mut self, host: &mut Host, event: &str) {
        if event == "run_settled" {
            recent::invalidate();
            self.stale = true;
        } else if event == "session_opened" && self.request.is_none() && !self.stale {
            // Desktop announces the snapshot before its open event.
            let current = quota_config(host.state.as_ref().unwrap_or(&Value::Null));
            if self.active_config.as_deref() == Some(current)
                && let Some(Expiry::Reusable(freshness)) = &self.expiry
                && freshness.is_current(host)
            {
                return;
            }
            self.stale = !self.restore(host, current);
        }
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        if host.surface(view) == Some(Surface::Page) {
            return match action {
                HIDE_ZERO_CREDITS => {
                    if let Some(hide) = value.at("checked").as_bool() {
                        host.set_visual_preference(
                            HIDE_ZERO_CREDITS,
                            (!hide).then(|| json!(false)),
                        )?;
                    }
                    Ok(())
                }
                RESET_ZERO_CREDITS => host.set_visual_preference(HIDE_ZERO_CREDITS, None),
                _ => metric_badge::action(host, action, value, HIDE_BY_DEFAULT, true),
            };
        }
        // A delayed retry from a previous popup must not invalidate a newer
        // successful reading, or enqueue another request during the retry.
        if action == "refresh"
            && host.surface(view) == Some(Surface::Popup)
            && matches!(self.reading(), Reading::Failed(_))
        {
            recent::invalidate();
            self.stale = true;
        }
        Ok(())
    }
}

impl Quota {
    fn release_popup(&mut self, view: &str) {
        if self.popup_views.release(view) {
            self.popup_clock = None;
        }
    }

    fn restore(&mut self, host: &Host, config: &Value) -> bool {
        let Some(reading) = recent::lookup(host, config) else {
            return false;
        };
        // A fresh reading already owns the full source key. Other windows
        // can share it without cloning the model and the config file list.
        self.active_config = Some(reading.config);
        self.response = Some(Ok(reading.snapshot));
        self.expiry = Some(Expiry::Reusable(reading.freshness));
        true
    }

    fn deadline(&self) -> Option<Instant> {
        Some(match self.expiry.as_ref()? {
            Expiry::Local(at) => *at,
            Expiry::Reusable(reading) => reading.deadline,
        })
    }

    fn due(&self) -> bool {
        self.stale || self.deadline().is_none_or(|at| Instant::now() >= at)
    }

    fn refresh(&mut self, host: &Host) {
        if let Some(request) = &mut self.request {
            if !host.is_poll_render() {
                // An individual callback can request a session-wide redraw
                // without applying the result to just one of the views.
                if request.pending.is_ready() {
                    self.expedite_next_poll.set(true);
                }
                return;
            }
            let Some(result) = request.pending.take_for_poll() else {
                return;
            };
            self.finish(result);
        }
        if self.due() && host.session.is_some() && host.server.is_some() {
            // Preserve the local deadline but revoke reuse, even if this attempt must wait.
            self.expiry = self.deadline().map(Expiry::Local);
            let share = self
                .active_config
                .as_ref()
                .and_then(|config| recent::Request::start(host, config));
            let started = fetch::start(host);
            self.stale = false;
            match started {
                Ok(Some(pending)) => self.request = Some(Refresh { pending, share }),
                Ok(None) => {
                    // Request slots are shared by all live views in the process.
                    // Recheck the current model when a bounded slot opens.
                    self.expiry = Some(Expiry::Local(Instant::now() + fetch::POLL));
                }
                Err(error) => self.finish(fetch::Reply::new(Err(error))),
            }
        }
    }

    fn finish(&mut self, reply: fetch::Reply) {
        let share = self.request.take().and_then(|request| request.share);
        let fetch::Reply { received, result } = reply;
        let until = received + REFRESH;
        let result = result.map(Rc::new).map_err(|error| error.to_string());
        let freshness = share.and_then(|request| request.publish(result.as_ref().ok()?, until));
        self.expiry = Some(freshness.map_or(Expiry::Local(until), Expiry::Reusable));
        self.response = Some(result);
    }

    fn reading(&self) -> Reading<'_> {
        match &self.response {
            Some(Err(_)) if self.request.is_some() => Reading::Retrying,
            Some(Err(error)) => Reading::Failed(error),
            _ if self.active_config.is_none() => Reading::Empty("Нет активной сессии."),
            None => Reading::Empty("Загрузка…"),
            Some(Ok(snapshot)) if snapshot.is_null() => {
                Reading::Empty("Провайдер не сообщает лимиты.")
            }
            Some(Ok(snapshot)) => Reading::Ready(snapshot),
        }
    }

    fn present(host: &Host, view: &str, snapshot: &Value, hide_zero: bool) {
        let BadgeSummary {
            remaining,
            status,
            has_visible_quota,
            lines,
        } = describe(snapshot, now(), hide_zero);
        if let Some(notice) = status.notice() {
            host.badge(
                view,
                notice.detail,
                lines,
                Some(json!({"type":"icon", "tone":notice.tone})),
            );
            return;
        }
        let (title, face) = match remaining {
            Some(left) => (
                format!("Лимиты: осталось {}%", remaining_number(left)),
                Some(badge_face(host, left)),
            ),
            None => ("Лимиты модели".to_owned(), None),
        };
        host.send_badge(
            view,
            &title,
            lines,
            face,
            !has_visible_quota && metric_badge::hide_when_empty(host, HIDE_BY_DEFAULT),
        );
    }
}

fn hide_zero_credits(host: &Host) -> bool {
    host.preferences()
        .get(HIDE_ZERO_CREDITS)
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

fn badge_face(host: &Host, left: f64) -> Value {
    let tone = if left <= 10. {
        "danger"
    } else if left <= 25. {
        "warning"
    } else {
        "muted"
    };
    metric_badge::ring(host, left, tone)
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0., |since| since.as_secs_f64())
}

fn preview() -> Value {
    json!({"observed_at": PREVIEW_TIME, "plan": "Pro",
        "credits": {"available": false, "unlimited": false, "balance": "0"}, "buckets": [
        {"id": "shared", "name": "Общий лимит", "windows": [
            {"id": "rolling", "duration_seconds": 18000, "used_percent": 58, "resets_at": 1803981600},
            {"id": "weekly", "duration_seconds": 604800, "used_percent": 32, "resets_at": 1804582800},
            {"id": "monthly", "used_percent": 18, "resets_at": 1806570000}]},
        {"id": "budget", "name": "Бюджет", "windows": [{"id":"monthly", "used_percent":24,
            "amount":{"used":12,"limit":50,"unit":"USD"}, "resets_at":1806570000}]}]})
}

fn main() {
    run(Quota::default());
}

#[cfg(test)]
#[test]
fn showing_an_old_reply_does_not_restart_its_freshness_window() {
    let received = Instant::now() - REFRESH;
    let mut quota = Quota::default();
    for result in [Ok(Value::Null), Err(proteus_extension::anyhow!("fixture"))] {
        quota.finish(fetch::Reply { received, result });
        assert_eq!(quota.deadline(), Some(received + REFRESH));
        assert!(quota.poll_ready());
    }
}

#[cfg(test)]
#[test]
fn narrowing_preserves_the_exact_model_key_even_with_unknown_fields() {
    let project = Quota::project_session_state().unwrap();
    for mut state in [
        Value::Null,
        json!("legacy"),
        json!({}),
        json!({"config":null}),
        json!({"config":{"model":null}, "execution":{"active":true}}),
        json!({"tools":[1,2,3], "config":{"session_settings":[1],
              "model":{"provider":"a","name":"b","revision":{"opaque":[1,2]}}}}),
    ] {
        let key = state.at("config").at("model").clone();
        project(&mut state);
        project(&mut state);
        assert_eq!(state.at("config").at("model"), &key);
        assert!(state.get("tools").is_none());
        assert!(state.get("execution").is_none());
        assert!(state.at("config").get("session_settings").is_none());
    }
}
