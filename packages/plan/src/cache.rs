//! Session-local popup roots and one authoritative compact lookup.
//! No custom polling, raw tool retention, transcript copy, or history traversal.

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::sync::{Arc, Weak};

use proteus_extension::{ApiError, Host, HttpPending, Result, Value, ValueExt, ViewReaders};

use crate::model::{Snapshot, accepted_plan_update, args_key};

pub(super) const NOT_READY: &str = "История чата ещё не готова. Повторите запрос.";
type Lookup<'a> = std::result::Result<Option<&'a mut CachedPlan>, &'a str>;

// The SDK already selects the owning Plan instance by session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    // The compact projection can leave an active object with no retained
    // fields. Entering or leaving that state still invalidates a saved read.
    execution
        .is_some_and(|execution| !execution.at("active").is_null())
        .hash(&mut fingerprint);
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
    // A pending read already owns its input key, but not a published result.
    outcome: Option<std::result::Result<Option<CachedPlan>, Cow<'static, str>>>,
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
    views: ViewReaders,
    attempt: Option<Attempt>,
    manual_retry: bool,
}

impl Cache {
    pub fn release(&mut self, host: &Host, view: &str) {
        if self.views.release(view) {
            if self
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.outcome.is_none())
            {
                host.invalidate_http_reads();
            }
            self.clear();
        }
    }

    pub fn clear(&mut self) {
        self.attempt = None;
        self.manual_retry = false;
    }

    /// A delayed second click must not discard a plan the first retry recovered.
    pub fn retry(&mut self) {
        if self
            .attempt
            .take_if(|attempt| matches!(attempt.outcome, Some(Err(_))))
            .is_some()
        {
            self.manual_retry = true;
        }
    }

    pub(super) fn is_manual_retry(&self) -> bool {
        self.manual_retry
    }

    /// Only visible whole-session surfaces keep the shared attempt resident.
    pub(super) fn read_mounted(&mut self, host: &Host, view: &str) -> Option<Lookup<'_>> {
        self.views.acquire(host, view);
        let event_epoch = host.session_event_epoch();
        // Plan never mutates Host state/entries. The SDK advances the epoch
        // before every input that can change this projection. Context switches
        // for the same session only remount its existing state.
        let same_event = self.attempt.as_ref().filter(|attempt| {
            attempt.event_epoch == event_epoch
                && attempt.key.snapshot_epoch == host.mounted_snapshot_epoch()
        });
        if same_event.is_some_and(|attempt| attempt.outcome.is_some()) {
            return Some(self.cached_result());
        }
        let input = same_event.map_or_else(
            || input_key(host, self.attempt.as_ref()),
            |attempt| (attempt.key, attempt.entries_epoch),
        );
        let response = if self.reusable(&input.0, event_epoch) {
            None
        } else {
            let same_pending = self
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.key == input.0 && attempt.outcome.is_none());
            if !same_pending {
                // This package has just this read in the session. A changed
                // input or retry must not adopt a previous in-flight reply.
                host.invalidate_http_reads();
            }
            self.attempt = Some(Attempt {
                key: input.0,
                entries_epoch: input.1,
                event_epoch,
                outcome: None,
            });
            let response = host.deferred_take_latest_tool_state("update_plan");
            if response
                .as_ref()
                .is_err_and(|error| error.is::<HttpPending>())
            {
                return None;
            }
            if response.is_err() {
                // Failed reads remain cached by the SDK; the retry button
                // must make a fresh request, not replay a cached error.
                host.invalidate_http_reads();
            }
            Some(response)
        };
        Some(self.lookup(input, event_epoch, || response.expect("new Plan read")))
    }

    fn reusable(&self, key: &Key, event_epoch: u64) -> bool {
        self.attempt.as_ref().is_some_and(|attempt| {
            &attempt.key == key
                && attempt
                    .outcome
                    .as_ref()
                    .is_some_and(|outcome| outcome.is_ok() || attempt.event_epoch == event_epoch)
        })
    }

    fn lookup(
        &mut self,
        (key, entries_epoch): (Key, u64),
        event_epoch: u64,
        load: impl FnOnce() -> Result<Option<Value>>,
    ) -> Lookup<'_> {
        if !self.reusable(&key, event_epoch) {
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
                outcome: Some(outcome),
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
            .expect("lookup stored an outcome")
            .as_mut()
            .map(Option::as_mut)
            .map_err(|message| -> &str { message })
    }
}

impl CachedPlan {
    pub(super) fn summary(&self) -> String {
        self.snapshot.summary()
    }

    pub(super) fn popup_root(&mut self) -> Arc<Value> {
        self.popup
            .root((), || crate::presentation::details(&self.snapshot.steps))
    }
}

#[cfg(test)]
mod tests;
