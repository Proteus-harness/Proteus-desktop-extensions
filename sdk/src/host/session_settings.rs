//! Admission for outgoing session-setting requests.

use std::collections::VecDeque;
use std::io;

use anyhow::bail;
use serde::Serialize;
use serde_json::Value;

use super::{Host, scopes::SessionContext};
use crate::Result;
use crate::value::{EncodedByteBudget, compact};

type Request = (String, String, Value);

struct PendingRequest {
    request: Request,
    bytes: usize,
}

/// Values are immutable after admission. Keep their encoded sizes with their
/// owner so parking, acknowledgement and pruning cannot leave stale accounting.
#[derive(Default)]
pub(super) struct PendingSettings {
    requests: VecDeque<PendingRequest>,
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
        self.requests.push_back(PendingRequest { request, bytes });
    }

    pub(super) fn acknowledge(&mut self, id: &str) -> bool {
        // Generated command IDs are unique. FIFO replies stop at the
        // front and remove it without moving other pending writes; an
        // out-of-order reply still preserves the order of surviving edits.
        let Some(index) = self.requests.iter().position(|pending| {
            #[cfg(test)]
            SETTINGS_ACK_PROBES.set(SETTINGS_ACK_PROBES.get() + 1);
            pending.request.0 == id
        }) else {
            return false;
        };
        let pending = self.requests.remove(index).expect("matched pending request");
        self.request_bytes -= pending.bytes;
        true
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "set_session")]
struct Message<'a> {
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
    /// `io::ErrorKind::WouldBlock` means pending settings used the count or
    /// byte capacity before this value received a command ID or went to the host.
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
            context: self.current_context.as_deref(),
            view: self.current_view(),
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
    const ENVELOPE: usize = 64;
    const EMPTY_OWNER: usize = 2; // []
    const LIMIT: usize = 1024 * 1024;
    const FULL: &str = "pending session settings exceed 1 MiB";
    let mut counter = EncodedByteBudget::new(ENVELOPE, LIMIT, FULL);
    let mut count = 0usize;
    for session in pending {
        count = count.saturating_add(session.len());
        if count >= 128 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "too many pending session settings",
            ));
        }
        counter
            .charge(session.encoded_bytes())
            .map_err(io::Error::other)?;
    }
    // Count this pair once. A value that cannot fit even in an empty
    // queue is not retryable. Only an otherwise fitting value can wait for
    // acknowledgements of requests already charged to the queue.
    let mut candidate = EncodedByteBudget::new(0, LIMIT - ENVELOPE - EMPTY_OWNER, FULL);
    serde_json::to_writer(&mut candidate, &(kind, value))?;
    let bytes = candidate.bytes();
    counter
        .charge(bytes)
        .map_err(|message| io::Error::new(io::ErrorKind::WouldBlock, message))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    static SETTINGS_ACK_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn fifo_setting_acknowledgements_probe_each_front_request_only_once() {
    let mut host = Host::default();
    host.features.insert("session.settings.v1".into());
    host.session = Some("/fixture".into());
    for index in 1..=127 {
        host.set_session("reasoning_effort", serde_json::json!(index)).unwrap();
    }
    SETTINGS_ACK_PROBES.set(0);
    for index in 1..=127 {
        assert!(host.acknowledge(Some("/fixture"), &format!("setting-{index}")));
    }
    assert_eq!(host.pending.encoded_bytes(), 2);
    let probes = SETTINGS_ACK_PROBES.get();
    eprintln!("127 ordinary setting acknowledgements: {probes} request probes");
    assert_eq!(probes, 127);
}
