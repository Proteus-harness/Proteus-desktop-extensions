use std::cell::{Cell, OnceCell};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use proteus_extension::{Host, Result, Value, anyhow};

pub const POLL: Duration = Duration::from_millis(50);
const LIMIT: usize = 4;
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

struct Slot;

impl Slot {
    fn try_acquire() -> Option<Self> {
        IN_FLIGHT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < LIMIT).then_some(count + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Freshness begins when the worker finishes, even if no quota view is mounted.
pub(super) struct Reply {
    pub received: Instant,
    pub result: Result<Value>,
}

impl Reply {
    pub fn new(result: Result<Value>) -> Self {
        Self {
            received: Instant::now(),
            result,
        }
    }
}

/// Dropping the receiver makes obsolete responses ineligible for presentation.
/// The bounded worker may finish its HTTP call in parallel with the new model.
pub struct Pending {
    receiver: Receiver<Reply>,
    ready: OnceCell<Reply>,
    publishable: Cell<bool>,
}

impl Pending {
    fn new(receiver: Receiver<Reply>) -> Self {
        Self {
            receiver,
            ready: OnceCell::new(),
            publishable: Cell::new(false),
        }
    }

    pub fn is_ready(&self) -> bool {
        if self.ready.get().is_some() {
            return true;
        }
        let result = match self.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Reply::new(Err(anyhow!("quota request stopped"))),
        };
        // Stage once for the next session-wide publication. An individual
        // view may observe readiness but must not publish a result alone.
        let _ = self.ready.set(result);
        true
    }

    /// Only results staged at the start of the shared poll may be published.
    pub fn begin_poll(&self) -> bool {
        let ready = self.is_ready();
        self.publishable.set(ready);
        ready
    }

    pub fn take_for_poll(&mut self) -> Option<Reply> {
        if self.publishable.take() {
            self.ready.take()
        } else {
            None
        }
    }
}

pub fn start(host: &Host) -> Result<Option<Pending>> {
    let Some(slot) = Slot::try_acquire() else {
        return Ok(None);
    };
    let request = host.prepare_get("/model/quota")?;
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("quota-http".into())
        .spawn(move || {
            let result = Reply::new(request());
            drop(slot);
            let _ = sender.send(result);
        })?;
    Ok(Some(Pending::new(receiver)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> (mpsc::SyncSender<Reply>, Pending) {
        let (send, receiver) = mpsc::sync_channel(1);
        (send, Pending::new(receiver))
    }

    #[test]
    fn observation_stages_one_response_even_while_the_sender_is_open() {
        let (send, mut pending) = request();
        assert!(!pending.begin_poll());
        assert!(pending.take_for_poll().is_none());
        send.send(Reply::new(Ok(serde_json::json!({"used_percent": 20}))))
            .unwrap();
        assert!(pending.is_ready());
        assert!(pending.is_ready());
        assert!(
            pending.take_for_poll().is_none(),
            "an individual view cannot publish a late result"
        );
        assert!(pending.begin_poll());
        assert_eq!(
            pending.take_for_poll().unwrap().result.unwrap(),
            serde_json::json!({"used_percent": 20})
        );
        assert!(pending.take_for_poll().is_none());
        assert!(!pending.is_ready());
        drop(send);
    }

    #[test]
    fn closed_channel_and_worker_error_keep_distinct_results() {
        let (send, mut pending) = request();
        send.send(Reply::new(Err(anyhow!("quota provider failed"))))
            .unwrap();
        drop(send);
        assert!(pending.is_ready());
        assert!(pending.begin_poll());
        assert_eq!(
            pending
                .take_for_poll()
                .unwrap()
                .result
                .unwrap_err()
                .to_string(),
            "quota provider failed"
        );

        let (send, mut pending) = request();
        drop(send);
        assert!(pending.is_ready());
        assert!(pending.is_ready());
        assert!(pending.begin_poll());
        assert_eq!(
            pending
                .take_for_poll()
                .unwrap()
                .result
                .unwrap_err()
                .to_string(),
            "quota request stopped"
        );
    }
}
