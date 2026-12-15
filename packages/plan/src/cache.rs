//! Session-local popup roots and one authoritative compact lookup.
//! No polling, raw tool retention, transcript copy, or history traversal.

use std::borrow::Cow;
use std::collections::{HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::sync::{Arc, Weak};

use proteus_extension::{ApiError, Host, Result, Value, ValueExt};

use crate::model::{Snapshot, accepted_plan_update, args_key};

pub(super) const NOT_READY: &str = "История чата ещё не готова. Повторите запрос.";
type Lookup<'a> = std::result::Result<Option<&'a mut CachedPlan>, &'a str>;

// The SDK already selects the owning Plan instance by session.
#[derive(Debug, PartialEq, Eq)]
struct Key {
    snapshot_epoch: u64,
    entries: u64,
    execution: u64,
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

fn entries_fingerprint(host: &Host) -> u64 {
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
    fingerprint.finish()
}

const RUNS: [&str; 2] = ["active", "last"];
const RUN_FIELDS: [&str; 2] = ["run_id", "status"];

// Keep only the inputs of the Always key, even before the first render.
// Current also distinguishes an empty active object from a null one.
pub(super) fn project_session_state(state: &mut Value) {
    let Value::Object(state) = state else { return };
    state.retain(|key, _| key == "execution");
    let Some(Value::Object(execution)) = state.get_mut("execution") else {
        return;
    };
    execution.retain(|key, _| RUNS.contains(&key.as_str()));
    for fields in execution.values_mut().filter_map(Value::as_object_mut) {
        fields.retain(|key, _| RUN_FIELDS.contains(&key.as_str()));
    }
}

fn input_key(host: &Host, previous: Option<&Attempt>) -> (Key, u64) {
    let entries_epoch = host.mounted_entries_epoch();
    // A state-only event can change execution, but not the accepted plan arguments
    // or user-turn boundaries in the mounted entries.
    let entries = previous
        .filter(|attempt| attempt.entries_epoch == entries_epoch)
        .map_or_else(|| entries_fingerprint(host), |attempt| attempt.key.entries);
    let mut fingerprint = DefaultHasher::new();
    let execution = host.state.as_ref().map(|state| state.at("execution"));
    for run in RUNS {
        for field in RUN_FIELDS {
            let value = execution
                .map(|execution| execution.at(run).at(field))
                .unwrap_or(&Value::Null);
            serde_json::to_writer(HashWriter(&mut fingerprint), value)
                .expect("writing JSON to a hasher cannot fail");
        }
    }
    let key = Key {
        snapshot_epoch: host.mounted_snapshot_epoch(),
        entries,
        execution: fingerprint.finish(),
    };
    (key, entries_epoch)
}

struct Attempt {
    key: Key,
    entries_epoch: u64,
    event_epoch: u64,
    outcome: std::result::Result<Option<CachedPlan>, Cow<'static, str>>,
}

/// Only mounted views keep the tree alive. Within a revision the current turn
/// distinguishes running from settled; a saved plan belongs to one attempt.
#[derive(Debug, Default)]
pub(super) struct MountedPopup<K> {
    key: K,
    root: Weak<Value>,
}

impl<K: PartialEq> MountedPopup<K> {
    pub(super) fn root(&mut self, key: K, build: impl FnOnce() -> Value) -> Arc<Value> {
        if self.key == key
            && let Some(root) = self.root.upgrade()
        {
            return root;
        }
        let root = Arc::new(build());
        self.key = key;
        self.root = Arc::downgrade(&root);
        root
    }
}

#[derive(Debug)]
pub(super) struct CachedPlan {
    snapshot: Snapshot<'static>,
    popup: MountedPopup<()>,
}

#[derive(Default)]
pub struct Cache {
    views: HashSet<String>,
    attempt: Option<Attempt>,
}

impl Cache {
    /// Only visible whole-session surfaces keep the shared attempt resident.
    pub fn for_view(&mut self, view: &str, needs_cache: bool) -> Option<&mut Self> {
        if !needs_cache {
            self.release(view);
            return None;
        }
        if !self.views.contains(view) {
            self.views.insert(view.to_owned());
        }
        Some(self)
    }

    pub fn release(&mut self, view: &str) {
        if self.views.remove(view) && self.views.is_empty() {
            self.clear();
        }
    }

    pub fn clear(&mut self) {
        self.attempt = None;
    }

    /// A delayed second click must not discard a plan the first retry recovered.
    pub fn retry(&mut self) {
        self.attempt.take_if(|attempt| attempt.outcome.is_err());
    }

    pub fn always(&mut self, host: &Host) -> Lookup<'_> {
        let event_epoch = host.session_event_epoch();
        // Plan never mutates Host state/entries. The SDK advances the epoch
        // before every input that can change this projection. Context switches
        // for the same session only remount its existing state.
        if self.attempt.as_ref().is_some_and(|attempt| {
            attempt.event_epoch == event_epoch
                && attempt.key.snapshot_epoch == host.mounted_snapshot_epoch()
        }) {
            return self.cached_result();
        }
        self.lookup(input_key(host, self.attempt.as_ref()), event_epoch, || {
            host.latest_tool_state("update_plan")
        })
    }

    fn lookup(
        &mut self,
        (key, entries_epoch): (Key, u64),
        event_epoch: u64,
        load: impl FnOnce() -> Result<Option<Value>>,
    ) -> Lookup<'_> {
        let reuse = self.attempt.as_ref().is_some_and(|attempt| {
            attempt.key == key && (attempt.outcome.is_ok() || attempt.event_epoch == event_epoch)
        });
        if !reuse {
            // Discard the previous projection before making a new read.
            self.clear();
            let outcome = match load() {
                Ok(Some(tool)) if !accepted_plan_update(&tool) => {
                    // An older server may have indexed an unfinished update.
                    // Its reply cannot supply the previous successful plan.
                    Err("Сохранённое обновление плана не подтверждено.".into())
                }
                Ok(tool) => Ok(tool.and_then(|tool| {
                    let plan = Snapshot::from_tool(Cow::Owned(tool));
                    (!plan.steps.is_empty()).then(|| CachedPlan {
                        snapshot: plan,
                        popup: MountedPopup::default(),
                    })
                })),
                Err(error)
                    if error
                        .downcast_ref::<ApiError>()
                        .is_some_and(|error| error.status == 409) =>
                {
                    Err(Cow::Borrowed(NOT_READY))
                }
                Err(error) => Err(Cow::Owned(format!(
                    "Не удалось прочитать последний план: {error:#}"
                ))),
            };
            self.attempt = Some(Attempt {
                key,
                entries_epoch,
                event_epoch,
                outcome,
            });
        } else if let Some(attempt) = self.attempt.as_mut() {
            // A successful lookup may cross an irrelevant input. Mark the
            // projection checked for the other views of this event.
            attempt.event_epoch = event_epoch;
            attempt.entries_epoch = entries_epoch;
        }
        self.cached_result()
    }

    fn cached_result(&mut self) -> Lookup<'_> {
        self.attempt
            .as_mut()
            .expect("lookup stored an attempt")
            .outcome
            .as_mut()
            .map(Option::as_mut)
            .map_err(|message| -> &str { message })
    }
}

impl CachedPlan {
    pub(super) fn summary(&self) -> String {
        self.snapshot.summary()
    }

    pub(super) fn popup_root(
        &mut self,
        render: impl FnOnce(&Snapshot<'static>) -> Value,
    ) -> Arc<Value> {
        self.popup.root((), || render(&self.snapshot))
    }
}

#[cfg(test)]
mod tests;
