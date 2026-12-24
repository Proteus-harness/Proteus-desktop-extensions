//! A small set of successful Codex readings can outlive an SDK session.
//! This stays on the extension's protocol thread and never goes to disk.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::Path,
    rc::{Rc, Weak},
    time::Instant,
};

use proteus_extension::{Host, Value, ValueExt};

#[path = "../../../support/encoded_byte_budget.rs"]
mod encoded_byte_budget;

use crate::REFRESH;
use encoded_byte_budget::EncodedByteBudget;

const MAX_READINGS: usize = 2;
// More than the transport's four active workers, since an unmounted view
// can still own a completed response waiting to be observed.
const MAX_PUBLISHERS: usize = 16;
const MAX_READING_WIRE_BYTES: usize = 32 * 1024;

#[cfg(test)]
thread_local! {
    static RESET_WINDOWS_INSPECTED: Cell<usize> = const { Cell::new(0) };
}

#[derive(Default)]
struct Cache {
    generation: u64,
    // A weak entry exists only while that source has a live publisher.
    // Completed readings are still retained only in the bounded LRU below.
    publishers: VecDeque<Weak<Publisher>>,
    readings: VecDeque<Reading>,
}

#[derive(Clone)]
pub(super) struct Reading {
    pub(super) config: Rc<Value>,
    pub(super) snapshot: Rc<Value>,
    pub(super) freshness: Freshness,
}

impl Reading {
    fn matches(&self, origin: &str, config: &Value) -> bool {
        self.freshness.origin.as_ref() == origin && self.config.as_ref() == config
    }
}

/// A live session can reuse its own reading after the shared entry is evicted.
/// Explicit invalidation revokes that permission.
#[derive(Clone)]
pub(super) struct Freshness {
    origin: Rc<str>,
    generation: u64,
    pub deadline: Instant,
}

impl Freshness {
    pub fn is_current(&self, host: &Host) -> bool {
        Instant::now() < self.deadline
            && host
                .server
                .as_ref()
                .is_some_and(|server| server.origin.as_str() == self.origin.as_ref())
            && CACHE.with_borrow(|cache| cache.generation == self.generation)
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
}

// Names alone cannot distinguish two profiles or connections. Require an
// identified file-backed profile and the exact provider/model projection.
fn eligible(config: &Value) -> bool {
    let model = config.at("model");
    let absolute = |path: &str| Path::new(path).is_absolute();
    model.str("provider") == "openai_codex"
        && !model.str("name").trim().is_empty()
        && !config.str("profile").trim().is_empty()
        && config.at("module_epoch").as_u64().is_some()
        && (absolute(config.str("config_path"))
            || config
                .list("config_files")
                .iter()
                .any(|path| path.as_str().is_some_and(absolute)))
}

pub(super) fn invalidate() {
    CACHE.with_borrow_mut(|cache| {
        cache.generation = cache.generation.wrapping_add(1);
        cache.readings.clear();
        cache.publishers.clear();
    });
}

pub(super) fn lookup(host: &Host, config: &Value) -> Option<Reading> {
    let server = host.server.as_ref()?;
    CACHE.with_borrow_mut(|cache| {
        let now = Instant::now();
        cache
            .readings
            .retain(|reading| now < reading.freshness.deadline);
        let index = cache
            .readings
            .iter()
            .position(|reading| reading.matches(&server.origin, config))?;
        let reading = cache.readings.remove(index)?;
        cache.readings.push_front(reading.clone());
        Some(reading)
    })
}

/// Superseded in-flight requests may still complete for their own session,
/// but cannot revive a reading invalidated by refresh or run completion.
pub(super) struct Request {
    generation: u64,
    publisher: Rc<Publisher>,
}

struct Publisher {
    origin: Rc<str>,
    config: Rc<Value>,
    superseded: Cell<bool>,
}

impl Request {
    pub(super) fn start(host: &Host, config: &Rc<Value>) -> Option<Self> {
        let server = host.server.as_ref()?;
        if !eligible(config) {
            return None;
        }
        let publisher = Rc::new(Publisher {
            origin: Rc::from(server.origin.as_str()),
            config: Rc::clone(config),
            superseded: Cell::new(false),
        });
        let generation = CACHE.with_borrow_mut(|cache| {
            // A failed refresh cannot revive an older answer for its source.
            cache
                .readings
                .retain(|reading| !reading.matches(&server.origin, config));
            cache.publishers.retain(|claim| {
                let Some(claim) = claim.upgrade() else {
                    return false;
                };
                if claim.origin == publisher.origin && claim.config == publisher.config {
                    claim.superseded.set(true);
                    false
                } else {
                    true
                }
            });
            if cache.publishers.len() == MAX_PUBLISHERS
                && let Some(evicted) = cache.publishers.pop_front().and_then(|item| item.upgrade())
            {
                // Still safe to display in its old chat, but no longer
                // eligible to overwrite a later reusable reading.
                evicted.superseded.set(true);
            }
            cache.publishers.push_back(Rc::downgrade(&publisher));
            cache.generation
        });
        Some(Self {
            generation,
            publisher,
        })
    }

    pub(super) fn publish(self, snapshot: &Rc<Value>, deadline: Instant) -> Option<Freshness> {
        // Invalidation already forbids reuse. The caller still owns the
        // response for local display, without walking its quota windows.
        if CACHE.with_borrow(|cache| cache.generation != self.generation) {
            return None;
        }
        let wall = crate::now();
        let observed = crate::describe::observed_at(snapshot)?;
        let age = wall - observed;
        if !(0. ..REFRESH.as_secs_f64()).contains(&age) {
            return None;
        }
        let codex = snapshot
            .list("buckets")
            .iter()
            .find(|b| b.str("id") == "codex")?;
        if !codex
            .list("windows")
            .iter()
            .any(|window| crate::describe::measured_percent(window).is_some())
        {
            return None;
        }
        let remaining = snapshot
            .list("buckets")
            .iter()
            .flat_map(|b| b.list("windows"))
            .filter_map(|w| {
                #[cfg(test)]
                RESET_WINDOWS_INSPECTED.set(RESET_WINDOWS_INSPECTED.get() + 1);
                w.f64("resets_at")
            })
            .try_fold(REFRESH.as_secs_f64() - age, |left, reset| {
                // Later reset times cannot make an expired reading current.
                let remaining = left.min(reset - wall);
                (remaining > 0.).then_some(remaining)
            })?;
        let now = Instant::now();
        let deadline = deadline.min(now + std::time::Duration::from_secs_f64(remaining));
        CACHE.with_borrow_mut(|cache| {
            let freshness = Freshness {
                origin: Rc::clone(&self.publisher.origin),
                generation: self.generation,
                deadline,
            };
            if deadline > now
                && !self.publisher.superseded.get()
                && within_budget(&freshness.origin, &self.publisher.config, snapshot)
            {
                // A recent quota observation can expire before an older
                // observation of a different profile (different reset times).
                cache.readings.retain(|reading| reading.freshness.deadline > now);
                if cache.readings.len() == MAX_READINGS {
                    cache.readings.pop_back();
                }
                cache.readings.push_front(Reading {
                    config: Rc::clone(&self.publisher.config),
                    snapshot: snapshot.clone(),
                    freshness: freshness.clone(),
                });
            }
            Some(freshness)
        })
    }
}

// Count the serialized key and response without constructing another copy.
// A session can still display a larger response using its existing owner.
fn within_budget(origin: &str, config: &Value, snapshot: &Value) -> bool {
    let mut budget = EncodedByteBudget::new(
        origin.len(),
        MAX_READING_WIRE_BYTES,
        "quota reading exceeds the shared cache budget",
    );
    budget.bytes() <= MAX_READING_WIRE_BYTES
        && serde_json::to_writer(&mut budget, config).is_ok()
        && serde_json::to_writer(&mut budget, snapshot).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::{Server, json};

    #[test]
    fn cache_budget_counts_encoded_json_and_raw_origin_at_the_exact_edge() {
        let config = json!({"profile": "тест", "model": {"name": "a\nb"}});
        let snapshot = json!({"value": [null, false, -42, 0.125, "🙂\t\u{001f}"]});
        let size = config.to_string().len() + snapshot.to_string().len();
        let exact = MAX_READING_WIRE_BYTES - size;
        for (len, fits) in [(exact - 1, true), (exact, true), (exact + 1, false)] {
            let mut origin = "я".repeat(len / 2);
            if len % 2 != 0 {
                origin.push('x');
            }
            assert_eq!(origin.len(), len);
            assert_eq!(within_budget(&origin, &config, &snapshot), fits);
        }
        assert!(!within_budget(
            &"x".repeat(MAX_READING_WIRE_BYTES + 1),
            &Value::Null,
            &Value::Null,
        ));
    }

    fn source() -> (Host, Rc<Value>) {
        invalidate();
        let mut host = Host::default();
        host.server = Some(Server {
            origin: "http://fixture".into(),
            token: String::new(),
        });
        let config = json!({"profile":"work", "module_epoch":1,
            "config_path":"/work/config.toml", "config_files":["/work/common.toml"],
            "model":{"name":"demo", "provider":"openai_codex", "extra":{"account":"a"}}});
        (host, Rc::new(config))
    }

    fn snapshot() -> Rc<Value> {
        Rc::new(json!({"observed_at":crate::now() - 1., "buckets":[
            {"id":"codex","windows":[{"used_percent":11}]}]}))
    }

    #[test]
    fn unusable_readings_stop_the_reset_scan() {
        let (host, config) = source();
        let mut report = (*snapshot()).clone();
        let windows = report["buckets"][0]["windows"].as_array_mut().unwrap();
        windows[0]["resets_at"] = json!(crate::now() - 10.);
        windows.extend((0..4096).map(|_| json!({"resets_at":crate::now() + 10.})));
        let report = Rc::new(report);
        let deadline = Instant::now() + REFRESH;

        let stale = Request::start(&host, &config).unwrap();
        invalidate();
        RESET_WINDOWS_INSPECTED.set(0);
        assert!(stale.publish(&report, deadline).is_none());
        let stale_visits = RESET_WINDOWS_INSPECTED.get();

        let current = Request::start(&host, &config).unwrap();
        RESET_WINDOWS_INSPECTED.set(0);
        assert!(current.publish(&report, deadline).is_none());
        let expired_visits = RESET_WINDOWS_INSPECTED.get();

        eprintln!("unusable quota response visits: stale={stale_visits}, expired={expired_visits}");
        assert_eq!((stale_visits, expired_visits), (0, 1));
        assert!(lookup(&host, &config).is_none());
    }

    #[test]
    fn reusable_quota_requires_a_real_measurement_not_a_negative_placeholder() {
        let (host, config) = source();
        let until = Instant::now() + REFRESH;
        let mut report = (*snapshot()).clone();
        report["buckets"][0]["windows"][0]["used_percent"] = json!(-1);
        let invalid = Rc::new(report.clone());
        assert!(
            Request::start(&host, &config).unwrap().publish(&invalid, until).is_none()
        );
        assert!(lookup(&host, &config).is_none());

        report["buckets"][0]["windows"][0]["used_percent"] = json!(0);
        let measured_zero = Rc::new(report);
        assert!(
            Request::start(&host, &config).unwrap().publish(&measured_zero, until).is_some()
        );
        assert!(Rc::ptr_eq(&lookup(&host, &config).unwrap().snapshot, &measured_zero));
    }

    #[test]
    fn only_the_original_backend_and_full_source_can_reuse_a_reading() {
        let (mut host, config) = source();
        let snapshot = snapshot();
        let original = Instant::now() + std::time::Duration::from_secs(5);
        Request::start(&host, &config)
            .unwrap()
            .publish(&snapshot, original)
            .unwrap();
        let other_window = (*config).clone();
        let reading = lookup(&host, &other_window).unwrap();
        assert!(Rc::ptr_eq(&reading.config, &config));
        assert!(Rc::ptr_eq(&reading.snapshot, &snapshot));
        assert_eq!(
            reading.freshness.deadline, original,
            "reuse must not extend the original TTL"
        );
        for (key, value) in [
            ("profile", json!("personal")),
            ("module_epoch", json!(2)),
            ("config_path", json!("/other/config.toml")),
            ("config_files", json!(["/other/common.toml"])),
            (
                "model",
                json!({"name":"demo", "provider":"openai_codex","extra":{"account":"b"}}),
            ),
        ] {
            let mut other = (*config).clone();
            other[key] = value;
            assert!(lookup(&host, &other).is_none(), "{key}");
        }
        host.server.as_mut().unwrap().origin = "http://different".into();
        assert!(lookup(&host, &config).is_none());
        let mut other = (*config).clone();
        other["model"]["provider"] = json!("other");
        assert!(Request::start(&host, &Rc::new(other)).is_none());
        let anonymous = json!({"model":{"name":"demo","provider":"openai_codex"}});
        assert!(Request::start(&host, &Rc::new(anonymous)).is_none());
    }

    #[test]
    fn live_reading_keeps_its_own_reset_deadline_and_obeys_invalidation() {
        let (mut host, work) = source();
        let mut personal = (*work).clone();
        personal["profile"] = json!("personal");
        let personal = Rc::new(personal);
        let old_request = Request::start(&host, &work).unwrap();
        let until = Instant::now() + REFRESH;
        Request::start(&host, &personal)
            .unwrap()
            .publish(&snapshot(), until)
            .unwrap();
        let mut near_reset = (*snapshot()).clone();
        near_reset["buckets"][0]["windows"][0]["resets_at"] = json!(crate::now() + 10.);
        let mut freshness = old_request.publish(&Rc::new(near_reset), until).unwrap();
        let reused = lookup(&host, &work).unwrap();
        assert_eq!(reused.freshness.deadline, freshness.deadline);
        assert!(lookup(&host, &personal).is_some());
        assert!(freshness.is_current(&host));
        assert!(freshness.deadline < Instant::now() + std::time::Duration::from_secs(11));

        let origin = std::mem::replace(
            &mut host.server.as_mut().unwrap().origin,
            "http://other".into(),
        );
        assert!(!freshness.is_current(&host));
        host.server.as_mut().unwrap().origin = origin;
        let captured = freshness.deadline;
        freshness.deadline = Instant::now();
        assert!(!freshness.is_current(&host));
        freshness.deadline = captured;
        assert!(freshness.is_current(&host));
        invalidate();
        assert!(!freshness.is_current(&host));
    }

    #[test]
    fn two_shared_readings_evict_by_access_and_larger_responses_stay_local() {
        let (host, work) = source();
        let other_profile = |name: &str| {
            let mut config = (*work).clone();
            config["profile"] = json!(name);
            Rc::new(config)
        };
        let personal = other_profile("personal");
        let third = other_profile("third");
        let large = other_profile("large");
        let until = Instant::now() + REFRESH;
        let fresh = snapshot();
        let publish = |config: &Rc<Value>, snapshot: &Rc<Value>| {
            Request::start(&host, config)
                .unwrap()
                .publish(snapshot, until)
                .unwrap()
        };
        publish(&work, &fresh);
        publish(&personal, &fresh);
        assert!(lookup(&host, &work).is_some());
        publish(&third, &fresh);
        assert!(lookup(&host, &personal).is_none());

        let mut oversize = (*fresh).clone();
        oversize["notice"] = json!("x".repeat(MAX_READING_WIRE_BYTES));
        assert!(publish(&large, &Rc::new(oversize)).is_current(&host));
        assert!(lookup(&host, &large).is_none());
        assert!(lookup(&host, &work).is_some());
        assert!(lookup(&host, &third).is_some());
    }

    #[test]
    fn shared_admission_reclaims_expired_slots_before_evicting_another_profile() {
        let (host, work) = source();
        let profile = |name: &str| {
            let mut config = (*work).clone();
            config["profile"] = json!(name);
            Rc::new(config)
        };
        let personal = profile("personal");
        let new = profile("new");
        let expired_reply = profile("expired-reply");
        let deadline = Instant::now() + REFRESH;
        let publish = |config: &Rc<Value>, value: &Rc<Value>, until| {
            Request::start(&host, config).unwrap().publish(value, until).unwrap()
        };
        let still_valid = snapshot();
        publish(&work, &still_valid, deadline);
        let personal_reply = snapshot();
        let retired = Rc::downgrade(&personal_reply);
        publish(&personal, &personal_reply, deadline);
        drop(personal_reply);
        // Expiry is independent of LRU order. The most recent slot can
        // expire first when it was published just before a quota reset.
        CACHE.with_borrow_mut(|cache| {
            assert_eq!(cache.readings[0].config.as_ref(), personal.as_ref());
            cache.readings[0].freshness.deadline = Instant::now();
        });

        let fresh = snapshot();
        publish(&new, &fresh, deadline);
        assert!(retired.upgrade().is_none(), "expired recent slot was retained");
        let work_reading = lookup(&host, &work).expect("evicted a still-fresh quota profile");
        assert!(Rc::ptr_eq(&work_reading.snapshot, &still_valid));

        let own = publish(&expired_reply, &snapshot(), Instant::now());
        assert!(!own.is_current(&host), "expired answer must still settle locally");
        let new_reading = lookup(&host, &new).expect("expired admission evicted a fresh answer");
        assert!(Rc::ptr_eq(&new_reading.snapshot, &fresh));
        assert!(lookup(&host, &expired_reply).is_none());
        assert!(lookup(&host, &work).is_some());
    }

    #[test]
    fn expired_undated_reset_and_superseded_readings_are_never_shared() {
        let (host, config) = source();
        let fresh = snapshot();
        let until = Instant::now() + REFRESH;
        let stale = Request::start(&host, &config).unwrap();
        invalidate();
        assert!(stale.publish(&fresh, until).is_none());
        assert!(lookup(&host, &config).is_none());
        Request::start(&host, &config)
            .unwrap()
            .publish(&fresh, Instant::now())
            .unwrap();
        assert!(lookup(&host, &config).is_none());
        for (key, value) in [
            ("/observed_at", Value::Null),
            ("/observed_at", json!(crate::now() - 61.)),
            ("/buckets/0/id", json!("other")),
            (
                "/buckets/0/windows/0",
                json!({"used_percent":11,"resets_at":crate::now() - 1.}),
            ),
        ] {
            let mut expired = (*fresh).clone();
            *expired.pointer_mut(key).unwrap() = value;
            assert!(
                Request::start(&host, &config)
                    .unwrap()
                    .publish(&Rc::new(expired), until)
                    .is_none()
            );
            assert!(lookup(&host, &config).is_none(), "{key}");
        }
    }

    #[test]
    fn same_source_fences_and_the_hard_publisher_budget_do_not_revive_old_readings() {
        let (host, work) = source();
        let fresh = snapshot();
        let until = Instant::now() + REFRESH;
        let old = Request::start(&host, &work).unwrap();
        // A later same-source request can fail or be abandoned before publishing.
        drop(Request::start(&host, &work).unwrap());
        assert!(old.publish(&fresh, until).is_some());
        assert!(lookup(&host, &work).is_none());

        let evicted = Request::start(&host, &work).unwrap();
        let held: Vec<_> = (0..MAX_PUBLISHERS)
            .map(|index| {
                let mut other = (*work).clone();
                other["profile"] = json!(format!("independent-{index}"));
                Request::start(&host, &Rc::new(other)).unwrap()
            })
            .collect();
        CACHE.with_borrow(|cache| assert_eq!(cache.publishers.len(), MAX_PUBLISHERS));
        assert!(evicted.publish(&fresh, until).is_some());
        assert!(lookup(&host, &work).is_none());
        drop(held);
        let current = Request::start(&host, &work).unwrap();
        CACHE.with_borrow(|cache| assert_eq!(cache.publishers.len(), 1));
        assert!(current.publish(&fresh, until).is_some());
        assert!(lookup(&host, &work).is_some());
    }
}
