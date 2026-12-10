//! One authoritative compact lookup, owned only by the current session.
//! No polling, raw tool retention, transcript copy, or history traversal.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::sync::{Arc, Weak};

use proteus_extension::{ApiError, Host, Result, Value, ValueExt};

use crate::model::{Snapshot, accepted_plan_update, args_key};

pub(super) const NOT_READY: &str = "История чата ещё не готова. Повторите запрос.";
type Lookup<'a> = std::result::Result<Option<&'a Snapshot<'static>>, &'a str>;

#[derive(Debug, PartialEq, Eq)]
struct Key {
    session: Option<String>,
    snapshot_epoch: u64,
    fingerprint: u64,
}

struct HashWriter<'a>(&'a mut DefaultHasher);

impl Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.write(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn key(host: &Host) -> Key {
    let mut fingerprint = DefaultHasher::new();
    let mut latest = None;
    // Visit the resident entries once. Once the newest accepted plan is known, older
    // entries can affect this key only through their user-turn boundaries.
    for (index, entry) in host.entries.iter().enumerate().rev() {
        if entry.str("role") == "user" {
            index.hash(&mut fingerprint);
        }
        if latest.is_none() {
            let tool = entry.at("tool");
            if accepted_plan_update(tool) {
                latest = Some(tool);
            }
        }
    }
    latest.is_some().hash(&mut fingerprint);
    if let Some(tool) = latest {
        // An explicit effective argument replaces the original in both readers.
        // Keep the source transition observable, not changes to shadowed data.
        let args = args_key(tool);
        args.hash(&mut fingerprint);
        for field in ["call_id", "status", args] {
            // Hash encoded bytes without allocating a second JSON string or
            // retaining arguments; values are already SDK-owned immutable input.
            serde_json::to_writer(HashWriter(&mut fingerprint), tool.at(field))
                .expect("writing JSON to a hasher cannot fail");
        }
    }
    let execution = host.state.as_ref().map(|state| state.at("execution"));
    for run in ["active", "last"] {
        for field in ["run_id", "status"] {
            let value = execution
                .map(|execution| execution.at(run).at(field))
                .unwrap_or(&Value::Null);
            serde_json::to_writer(HashWriter(&mut fingerprint), value)
                .expect("writing JSON to a hasher cannot fail");
        }
    }
    Key {
        session: host.session.clone(),
        snapshot_epoch: host.session_snapshot_epoch(),
        fingerprint: fingerprint.finish(),
    }
}

enum Outcome {
    Ready(Option<Snapshot<'static>>),
    NotReady,
    Failed(String),
}

struct Attempt {
    key: Key,
    event_epoch: u64,
    outcome: Outcome,
    // Mounted popup views own this attempt's root; a badge alone does not.
    popup_root: Weak<Value>,
}

#[derive(Default)]
pub struct Cache {
    attempt: Option<Attempt>,
}

impl Cache {
    pub fn clear(&mut self) {
        self.attempt = None;
    }

    /// Explicit user retry permits one new compact read even on an idle chat.
    pub fn retry(&mut self) {
        self.clear();
    }

    pub fn always(&mut self, host: &Host) -> Lookup<'_> {
        let event_epoch = host.session_event_epoch();
        // Plan never mutates Host state/entries. The SDK advances the epoch
        // before every input that can change this projection. Context switches
        // for the same session only remount its existing state.
        if self.attempt.as_ref().is_some_and(|attempt| {
            attempt.event_epoch == event_epoch
                && attempt.key.snapshot_epoch == host.session_snapshot_epoch()
                && attempt.key.session.as_deref() == host.session.as_deref()
        }) {
            return self.cached_result();
        }
        self.lookup(key(host), event_epoch, || {
            host.latest_tool_state("update_plan")
        })
    }

    fn lookup(
        &mut self,
        key: Key,
        event_epoch: u64,
        load: impl FnOnce() -> Result<Option<Value>>,
    ) -> Lookup<'_> {
        let reuse = self.attempt.as_ref().is_some_and(|attempt| {
            attempt.key == key
                && (matches!(attempt.outcome, Outcome::Ready(_))
                    || attempt.event_epoch == event_epoch)
        });
        if !reuse {
            // Discard the previous session/projection before making a new read.
            self.clear();
            let outcome = match load() {
                Ok(Some(tool)) if !accepted_plan_update(&tool) => {
                    // An older server may have indexed an unfinished update.
                    // Its reply cannot supply the previous successful plan.
                    Outcome::Failed("Сохранённое обновление плана не подтверждено.".into())
                }
                Ok(tool) => Outcome::Ready(tool.and_then(|tool| {
                    let plan = Snapshot::from_tool_owned(tool);
                    (!plan.steps.is_empty()).then_some(plan)
                })),
                Err(error)
                    if error
                        .downcast_ref::<ApiError>()
                        .is_some_and(|error| error.status == 409) =>
                {
                    Outcome::NotReady
                }
                Err(error) => {
                    Outcome::Failed(format!("Не удалось прочитать последний план: {error:#}"))
                }
            };
            self.attempt = Some(Attempt {
                key,
                event_epoch,
                outcome,
                popup_root: Weak::new(),
            });
        } else if let Some(attempt) = self.attempt.as_mut() {
            // For Ready, reuse may cross an irrelevant input. Mark the
            // projection checked for the other views of this event.
            attempt.event_epoch = event_epoch;
        }
        self.cached_result()
    }

    pub fn popup_root(
        &mut self,
        render: impl FnOnce(&Snapshot<'static>) -> Value,
    ) -> Option<Arc<Value>> {
        let attempt = self.attempt.as_mut()?;
        let Outcome::Ready(Some(plan)) = &attempt.outcome else {
            return None;
        };
        if let Some(root) = attempt.popup_root.upgrade() {
            return Some(root);
        }
        let root = Arc::new(render(plan));
        attempt.popup_root = Arc::downgrade(&root);
        Some(root)
    }

    fn cached_result(&self) -> Lookup<'_> {
        match &self
            .attempt
            .as_ref()
            .expect("lookup stored an attempt")
            .outcome
        {
            Outcome::Ready(plan) => Ok(plan.as_ref()),
            Outcome::NotReady => Err(NOT_READY),
            Outcome::Failed(message) => Err(message),
        }
    }
}

#[cfg(test)]
mod tests;
