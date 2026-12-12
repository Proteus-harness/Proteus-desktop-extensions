//! Admission for outgoing session-setting requests.

use std::io;

use anyhow::bail;
use serde::Serialize;
use serde_json::Value;

use super::{Host, scopes::SessionContext};
use crate::{Result, value::EncodedByteBudget};

type Request = (String, String, Value);

struct PendingRequest {
    request: Request,
    bytes: usize,
}

/// Values are immutable after admission. Keep their encoded sizes with their
/// owner so parking, acknowledgement and pruning cannot leave stale accounting.
#[derive(Default)]
pub(super) struct PendingSettings {
    requests: Vec<PendingRequest>,
    request_bytes: usize,
}

impl PendingSettings {
    pub(super) fn len(&self) -> usize {
        self.requests.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.requests.is_empty()
    }

    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = &Request> {
        self.requests.iter().map(|pending| &pending.request)
    }

    fn encoded_bytes(&self) -> usize {
        // Exactly the previous serialization of a slice: brackets, request
        // tuples and the commas between them, including [] for an empty owner.
        2 + self.request_bytes + self.len().saturating_sub(1)
    }

    fn push(&mut self, request: Request, pair_bytes: usize) {
        // Generated setting-N ids contain no escaped bytes. A triple adds the
        // quoted id and a comma to the already counted [kind, value] pair.
        let bytes = pair_bytes + request.0.len() + 3;
        self.request_bytes += bytes;
        self.requests.push(PendingRequest { request, bytes });
    }

    pub(super) fn acknowledge(&mut self, id: &str) -> bool {
        let before = self.len();
        self.requests.retain(|pending| {
            if pending.request.0 == id {
                self.request_bytes -= pending.bytes;
                false
            } else {
                true
            }
        });
        self.len() != before
    }
}

// The admission budget counts encoded bytes, not spare capacity. Move
// strings and array elements but don't park arbitrary caller reservations.
// Rebuild object tables in iteration order, including compacting their keys.
fn compact(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(text.into_boxed_str().into_string()),
        Value::Array(mut items) => {
            for item in &mut items {
                *item = compact(item.take());
            }
            Value::Array(items.into_boxed_slice().into_vec())
        }
        Value::Object(fields) => {
            let mut out = serde_json::Map::with_capacity(fields.len());
            for (key, value) in fields {
                out.insert(key.into_boxed_str().into_string(), compact(value));
            }
            Value::Object(out)
        }
        scalar => scalar,
    }
}

#[derive(Serialize)]
struct Message<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    context: Option<&'a str>,
    view: Option<&'a str>,
    id: &'a str,
    session_dir: &'a str,
    setting: Setting<'a>,
}

#[derive(Serialize)]
struct Setting<'a> {
    id: &'a str,
    value: &'a Value,
}

impl Host {
    /// Меняет настройку сессии (`session.settings.v1`); ответ придёт как `command_result`.
    pub fn set_session(&mut self, kind: &str, value: Value) -> Result {
        if !self.has_feature("session.settings.v1") {
            bail!("The client does not support session.settings.v1");
        }
        let Some(session) = self.session.as_deref() else {
            return Ok(());
        };
        let pair_bytes = settings_budget(
            std::iter::once(&self.pending)
                .chain(self.sessions.values().map(SessionContext::pending)),
            kind,
            &value,
        )?;
        self.counter += 1;
        let id = format!("setting-{}", self.counter);
        self.pending
            .push((id, kind.to_owned(), compact(value)), pair_bytes);
        self.command_error = None;
        // The same admitted value drives both the optimistic UI and the wire.
        let (id, kind, value) = self.pending.iter().next_back().expect("just queued");
        self.send_ref(&Message {
            kind: "set_session",
            context: self.current_context.as_deref(),
            view: self.current_view.as_deref(),
            id,
            session_dir: session,
            setting: Setting { id: kind, value },
        });
        Ok(())
    }
}

/// Outstanding requests remain ordered until command_result. Reject new work
/// at admission instead of retaining arbitrary values while the backend stalls.
fn settings_budget<'a>(
    pending: impl IntoIterator<Item = &'a PendingSettings>,
    kind: &str,
    value: &Value,
) -> io::Result<usize> {
    // Reserve the next generated id and tuple punctuation as well as values.
    const LIMIT: usize = 1024 * 1024;
    const MESSAGE: &str = "pending session settings exceed 1 MiB";
    let mut bytes = 64usize;
    let mut count = 0usize;
    for session in pending {
        count = count.saturating_add(session.len());
        if count >= 128 {
            return Err(io::Error::other("too many pending session settings"));
        }
        bytes = bytes
            .checked_add(session.encoded_bytes())
            .filter(|bytes| *bytes <= LIMIT)
            .ok_or_else(|| io::Error::other(MESSAGE))?;
    }
    let mut counter = EncodedByteBudget::new(bytes, LIMIT, MESSAGE);
    serde_json::to_writer(&mut counter, &(kind, value))?;
    Ok(counter.bytes() - bytes)
}

#[cfg(test)]
mod tests;
