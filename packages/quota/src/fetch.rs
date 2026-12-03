use std::cell::OnceCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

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

/// Dropping the receiver makes obsolete responses ineligible for presentation.
/// The bounded worker may finish its HTTP call in parallel with the new model.
pub struct Pending {
    receiver: Receiver<Result<Value>>,
    ready: OnceCell<Result<Value>>,
}

impl Pending {
    pub fn is_ready(&self) -> bool {
        if self.ready.get().is_some() {
            return true;
        }
        let result = match self.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(anyhow!("quota request stopped")),
        };
        // Stage once for the next session-wide publication. An individual
        // view may observe readiness but must not publish a result alone.
        let _ = self.ready.set(result);
        true
    }

    pub fn take_result(&mut self) -> Option<Result<Value>> {
        self.ready.take()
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
            let result = request();
            drop(slot);
            let _ = sender.send(result);
        })?;
    Ok(Some(Pending {
        receiver,
        ready: OnceCell::new(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> (mpsc::SyncSender<Result<Value>>, Pending) {
        let (send, receiver) = mpsc::sync_channel(1);
        (
            send,
            Pending {
                receiver,
                ready: OnceCell::new(),
            },
        )
    }

    #[test]
    fn observation_stages_one_response_even_while_the_sender_is_open() {
        let (send, mut pending) = request();
        assert!(!pending.is_ready());
        assert!(pending.take_result().is_none());
        send.send(Ok(serde_json::json!({"used_percent": 20})))
            .unwrap();
        assert!(pending.is_ready());
        assert!(pending.is_ready());
        assert_eq!(
            pending.take_result().unwrap().unwrap(),
            serde_json::json!({"used_percent": 20})
        );
        assert!(pending.take_result().is_none());
        assert!(!pending.is_ready());
        drop(send);
    }

    #[test]
    fn closed_channel_and_worker_error_keep_distinct_results() {
        let (send, mut pending) = request();
        send.send(Err(anyhow!("quota provider failed"))).unwrap();
        drop(send);
        assert!(pending.is_ready());
        assert_eq!(
            pending.take_result().unwrap().unwrap_err().to_string(),
            "quota provider failed"
        );

        let (send, mut pending) = request();
        drop(send);
        assert!(pending.is_ready());
        assert!(pending.is_ready());
        assert_eq!(
            pending.take_result().unwrap().unwrap_err().to_string(),
            "quota request stopped"
        );
    }
}
