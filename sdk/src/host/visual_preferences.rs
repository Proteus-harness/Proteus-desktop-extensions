//! Presentation writes are correlated to a native-window context and revision,
//! never to the session shared by sibling windows.

use std::collections::VecDeque;

use super::*;
use crate::Map;
use crate::preferences::{Preferences, check_bytes, pending_entry_bytes};

const FEATURE: &str = "preferences.visual.v1";
const MAX_PENDING: usize = 32;

#[derive(Default)]
pub(super) struct VisualState {
    initialized: bool,
    revision: u64,
    preferences: Preferences,
    // Between host messages the front has been sent at this revision; later writes wait.
    pending: VecDeque<Write>,
    error: Option<String>,
}

struct Write {
    id: String,
    view: String,
    key: String,
    value: Option<Value>,
    encoded_bytes: usize,
    sender_closed: bool,
}

impl Host {
    pub fn preferences(&self) -> &Preferences {
        self.current_context
            .as_ref()
            .and_then(|id| self.contexts.get(id))
            .map_or(&self.empty_preferences, |scope| &scope.visual.preferences)
    }

    pub fn visual_preferences_error(&self) -> Option<&str> {
        self.current_context
            .as_ref()
            .and_then(|id| self.contexts.get(id))
            .and_then(|scope| scope.visual.error.as_deref())
    }

    /// Queue a package-local presentation edit. Acceptance is asynchronous;
    /// the owning window returns the authoritative values and revision.
    pub fn set_visual_preference(&mut self, key: &str, value: Option<Value>) -> Result {
        if !self.has_feature(FEATURE) {
            bail!("The client does not support {FEATURE}");
        }
        if key.is_empty() || key.len() > 256 || key.chars().any(char::is_control) {
            bail!("invalid visual preference key");
        }
        let context = self
            .current_context
            .clone()
            .ok_or_else(|| anyhow!("visual preferences require a live context"))?;
        let view = self
            .current_view()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("visual preferences require an addressed view"))?;
        if self.routes.get(view.as_str()).map(|route| &route.context) != Some(&context) {
            bail!("visual preference view no longer belongs to this context");
        }
        // Every queued tuple is already measured. Account for the enclosing
        // brackets and one separator per preceding tuple before encoding the new one.
        let (count, occupied) = self
            .contexts
            .values()
            .flat_map(|scope| &scope.visual.pending)
            .fold((0, 2), |(count, occupied), write| {
                (count + 1, occupied + write.encoded_bytes + 1)
            });
        if count >= MAX_PENDING {
            bail!("too many pending visual preference writes");
        }
        let encoded_bytes = pending_entry_bytes(occupied, key, value.as_ref())?;
        let state = &mut self
            .contexts
            .get_mut(&context)
            .ok_or_else(|| anyhow!("visual context is closed"))?
            .visual;
        if !state.initialized {
            bail!("window visual preferences are not ready");
        }
        let mut desired = Projection::new(&state.preferences);
        for pending in &state.pending {
            desired.apply(&pending.key, pending.value.as_ref());
        }
        desired.apply(key, value.as_ref());
        check_bytes(&desired)?;
        drop(desired);
        self.counter += 1;
        let id = format!("visual-{}", self.counter);
        // The queue owns the edit. Dispatch borrows the front entry only.
        let first = state.pending.is_empty();
        state.pending.push_back(Write {
            id,
            view,
            key: key.into(),
            value,
            encoded_bytes,
            sender_closed: false,
        });
        state.error = None;
        if let Some(Callback::Action { visual_write, .. }) = &mut self.callback {
            *visual_write = true;
        }
        if first {
            self.send_next_visual(&context);
        }
        Ok(())
    }

    pub(super) fn update_visual_context(&mut self, message: &mut Value) -> Result<bool> {
        if !self.has_feature(FEATURE) {
            if let Some(scope) = self.contexts.get_mut(message.str("context")) {
                scope.visual = VisualState::default();
            }
            return Ok(false);
        }
        let mut visual = message
            .get_mut("window_visual")
            .map(Value::take)
            .ok_or_else(|| anyhow!("context.window_visual is required for {FEATURE}"))?;
        let revision = visual
            .get("revision")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("window_visual.revision is required"))?;
        let values = take_values(&mut visual, "preferences")?;
        let preferences = Preferences::from_values(values)?;
        let state = &mut self
            .contexts
            .get_mut(message.str("context"))
            .ok_or_else(|| anyhow!("visual context is closed"))?
            .visual;
        if state.initialized && revision < state.revision {
            return Ok(false);
        }
        if state.initialized && revision == state.revision {
            if preferences != state.preferences {
                bail!("visual preference values changed without a revision");
            }
            return Ok(false);
        }
        *state = VisualState {
            initialized: true,
            revision,
            preferences,
            ..VisualState::default()
        };
        Ok(true)
    }

    pub(super) fn visual_preferences_result(
        &mut self,
        extension: &mut dyn Extension,
        mut message: Value,
    ) -> Result {
        let context = take_text(&mut message, "context").unwrap_or_default();
        let id = message.str("id");
        let Some(scope) = self.contexts.get_mut(context.as_str()) else {
            return Ok(());
        };
        let state = &mut scope.visual;
        let Some(sent) = state.pending.front() else {
            return Ok(());
        };
        if sent.id != id {
            return Ok(());
        }
        let Some(revision) = message.get("revision").and_then(Value::as_u64) else {
            bail!("visual result revision is required");
        };
        if revision < state.revision {
            return Ok(());
        }
        let values = take_values(&mut message, "values")?;
        let preferences = Preferences::from_values(values)?;
        state.preferences = preferences;
        state.revision = revision;
        let sender_closed = sent.sender_closed;
        state.pending.pop_front();
        // The authoritative values are still needed if the sender moved or
        // closed. Its error, however, must not discard sibling edits.
        state.error = if sender_closed {
            None
        } else {
            take_text(&mut message, "error")
        };
        drop(message);
        if state.error.is_some() {
            state.pending.clear();
        }
        self.send_next_visual(&context);
        self.render_visual_context(extension, &context, None);
        Ok(())
    }

    fn send_next_visual(&mut self, context: &str) {
        let Some(scope) = self.contexts.get_mut(context) else {
            return;
        };
        let state = &mut scope.visual;
        while state.pending.front().is_some_and(|write| {
            self.routes
                .get(write.view.as_str())
                .map(|r| r.context.as_ref())
                != Some(context)
        }) {
            state.pending.pop_front();
        }
        let state = &self.contexts[context].visual;
        let Some(write) = state.pending.front() else {
            return;
        };
        #[derive(Serialize)]
        #[serde(tag = "type", rename = "set_visual_preferences")]
        struct Message<'a> {
            context: &'a str,
            view: &'a str,
            id: &'a str,
            expected_revision: u64,
            values: Projection<'a>,
        }
        let mut values = Projection::new(&state.preferences);
        values.apply(&write.key, write.value.as_ref());
        let message = Message {
            context,
            view: &write.view,
            id: &write.id,
            expected_revision: state.revision,
            values,
        };
        self.send_ref(&message);
    }

    pub(super) fn forget_visual_view(&mut self, context: &str, view: &str) {
        if let Some(scope) = self.contexts.get_mut(context) {
            let state = &mut scope.visual;
            let mut front = true;
            state.pending.retain_mut(|write| {
                let sent = std::mem::take(&mut front);
                if write.view != view {
                    return true;
                }
                // Only the front was sent. Even if its view is gone,
                // the Desktop can already have committed this revision.
                if sent {
                    write.sender_closed = true;
                }
                sent
            });
        }
    }

    pub(super) fn render_visual_context(
        &mut self,
        extension: &mut dyn Extension,
        context: &str,
        first: Option<&str>,
    ) {
        self.render_matching_views(extension, first, |_, route| {
            route.context.as_ref() == context
        });
    }
}

// Admission and dispatch need a JSON object, not another owned copy of
// every nested preference. At most MAX_PENDING edits apply to this list.
struct Projection<'a>(Vec<(&'a str, &'a Value)>);

impl<'a> Projection<'a> {
    fn new(preferences: &'a Preferences) -> Self {
        let values = preferences.values();
        let mut rows = Vec::with_capacity(values.len() + 1);
        rows.extend(values.iter().map(|(k, v)| (k.as_str(), v)));
        Self(rows)
    }

    fn apply(&mut self, key: &'a str, value: Option<&'a Value>) {
        let index = self.0.iter().position(|(name, _)| *name == key);
        match (index, value) {
            (Some(i), Some(v)) => self.0[i].1 = v,
            (None, Some(v)) => self.0.push((key, v)),
            (Some(i), None) => {
                // Match serde_json::Map::remove with preserve_order enabled.
                self.0.swap_remove(i);
            }
            (None, None) => {}
        }
    }
}

impl Serialize for Projection<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().copied())
    }
}

fn take_values(message: &mut Value, field: &str) -> Result<Map<String, Value>> {
    match message.get_mut(field).map(Value::take) {
        Some(Value::Object(values)) => Ok(values),
        _ => bail!("visual preference {field} object is required"),
    }
}

#[cfg(test)]
mod tests;
