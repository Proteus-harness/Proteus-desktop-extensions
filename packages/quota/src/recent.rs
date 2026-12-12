//! One successful Codex reading can outlive an SDK session instance.
//! This stays on the extension's protocol thread and never goes to disk.

use std::{cell::RefCell, path::Path, rc::Rc, time::Instant};

use proteus_extension::{Host, Value, ValueExt};

use crate::REFRESH;

#[derive(Default)]
struct Cache {
    generation: u64,
    reading: Option<Reading>,
}

struct Reading {
    origin: String,
    config: Rc<Value>,
    snapshot: Rc<Value>,
    deadline: Instant,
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
        cache.reading = None;
    });
}

pub(super) fn lookup(host: &Host, config: &Value) -> Option<(Rc<Value>, Rc<Value>, Instant)> {
    let server = host.server.as_ref()?;
    CACHE.with_borrow_mut(|cache| {
        let reading = cache.reading.as_ref()?;
        if Instant::now() >= reading.deadline {
            cache.reading = None;
            return None;
        }
        (reading.origin == server.origin && *reading.config == *config).then(|| {
            (
                reading.config.clone(),
                reading.snapshot.clone(),
                reading.deadline,
            )
        })
    })
}

/// Superseded in-flight requests may still complete for their own session,
/// but cannot revive a reading invalidated by refresh or run completion.
pub(super) struct Request {
    generation: u64,
    origin: String,
}

impl Request {
    pub(super) fn start(host: &Host, config: &Value) -> Option<Self> {
        let server = host.server.as_ref()?;
        if !eligible(config) {
            return None;
        }
        invalidate();
        Some(Self {
            generation: CACHE.with_borrow(|cache| cache.generation),
            origin: server.origin.clone(),
        })
    }

    pub(super) fn publish(self, config: &Rc<Value>, snapshot: &Rc<Value>, deadline: Instant) {
        let wall = crate::now();
        let Some(observed) = crate::describe::observed_at(snapshot) else {
            return;
        };
        let age = wall - observed;
        if !(0. ..REFRESH.as_secs_f64()).contains(&age) {
            return;
        }
        let Some(codex) = snapshot
            .list("buckets")
            .iter()
            .find(|b| b.str("id") == "codex")
        else {
            return;
        };
        if !codex
            .list("windows")
            .iter()
            .any(|w| w.f64("used_percent").is_some())
        {
            return;
        }
        let remaining = snapshot
            .list("buckets")
            .iter()
            .flat_map(|b| b.list("windows"))
            .filter_map(|w| w.f64("resets_at"))
            .fold(REFRESH.as_secs_f64() - age, |left, reset| {
                left.min(reset - wall)
            });
        if remaining <= 0. {
            return;
        }
        let deadline = deadline.min(Instant::now() + std::time::Duration::from_secs_f64(remaining));
        CACHE.with_borrow_mut(|cache| {
            if cache.generation == self.generation {
                cache.reading = Some(Reading {
                    origin: self.origin,
                    config: config.clone(),
                    snapshot: snapshot.clone(),
                    deadline,
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::{Server, json};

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
    fn only_the_original_backend_and_full_source_can_reuse_a_reading() {
        let (mut host, config) = source();
        let snapshot = snapshot();
        let original = Instant::now() + std::time::Duration::from_secs(5);
        Request::start(&host, &config)
            .unwrap()
            .publish(&config, &snapshot, original);
        let other_window = (*config).clone();
        let (key, shared, deadline) = lookup(&host, &other_window).unwrap();
        assert!(Rc::ptr_eq(&key, &config));
        assert!(Rc::ptr_eq(&shared, &snapshot));
        assert_eq!(deadline, original, "reuse must not extend the original TTL");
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
        assert!(Request::start(&host, &other).is_none());
        let anonymous = json!({"model":{"name":"demo","provider":"openai_codex"}});
        assert!(Request::start(&host, &anonymous).is_none());
    }

    #[test]
    fn expired_undated_reset_and_superseded_readings_are_never_shared() {
        let (host, config) = source();
        let fresh = snapshot();
        let until = Instant::now() + REFRESH;
        let stale = Request::start(&host, &config).unwrap();
        invalidate();
        stale.publish(&config, &fresh, until);
        assert!(lookup(&host, &config).is_none());
        Request::start(&host, &config)
            .unwrap()
            .publish(&config, &fresh, Instant::now());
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
            Request::start(&host, &config)
                .unwrap()
                .publish(&config, &Rc::new(expired), until);
            assert!(lookup(&host, &config).is_none(), "{key}");
        }
    }
}
