use std::cell::Cell;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Weak};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use proteus_extension::{Host, Result, Value, anyhow};

#[path = "../../../sdk/src/host/http_worker.rs"]
mod http_worker;
use http_worker::Slot;

pub const POLL: Duration = Duration::from_millis(50);
const LIMIT: usize = 4;
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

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
    stage: Cell<Option<Stage>>,
    _reader: Arc<()>,
}

// The worker sends exactly once. Even when a view observes a reply before
// the shared poll, keep either the receiver or the result, never both.
enum Stage {
    Waiting(Receiver<Reply>),
    Staged(Reply),
    Publishable(Reply),
}

impl Pending {
    #[cfg(test)]
    fn new(receiver: Receiver<Reply>) -> Self {
        Self::with_reader(receiver, Arc::new(()))
    }

    fn with_reader(receiver: Receiver<Reply>, reader: Arc<()>) -> Self {
        Self { stage: Cell::new(Some(Stage::Waiting(receiver))), _reader: reader }
    }

    pub fn is_ready(&self) -> bool {
        self.observe(false)
    }

    /// Only results staged at the start of the shared poll may be published.
    pub fn begin_poll(&self) -> bool {
        self.observe(true)
    }

    fn observe(&self, for_poll: bool) -> bool {
        let stage = match self.stage.take() {
            Some(Stage::Waiting(receiver)) => match receiver.try_recv() {
                Ok(reply) => Stage::Staged(reply),
                Err(TryRecvError::Empty) => Stage::Waiting(receiver),
                Err(TryRecvError::Disconnected) => {
                    Stage::Staged(Reply::new(Err(anyhow!("quota request stopped"))))
                }
            },
            Some(stage) => stage,
            None => return false,
        };
        let ready = !matches!(stage, Stage::Waiting(_));
        self.stage.set(Some(match stage {
            Stage::Staged(reply) if for_poll => Stage::Publishable(reply),
            other => other,
        }));
        ready
    }

    pub fn take_for_poll(&mut self) -> Option<Reply> {
        match self.stage.take() {
            Some(Stage::Publishable(reply)) => Some(reply),
            other => {
                self.stage.set(other);
                None
            }
        }
    }
}

struct Job<F> {
    reader: Weak<()>,
    request: F,
}

impl<F: FnOnce() -> Result<Value>> Job<F> {
    fn run(self) -> Reply {
        // A replacement can drop the receiver before the new worker even
        // starts. Avoid sending that retired request. An already started
        // provider read keeps the existing bounded finish-and-discard behavior.
        if self.reader.strong_count() == 0 {
            return Reply::new(Err(anyhow!("quota request retired")));
        }
        Reply::new((self.request)())
    }
}

fn spawn_pending<F: FnOnce() -> Result<Value>>(
    request: F,
    spawn: impl FnOnce(Job<F>) -> std::io::Result<Receiver<Reply>>,
) -> Result<Pending> {
    let reader = Arc::new(());
    let receiver = spawn(Job { reader: Arc::downgrade(&reader), request })?;
    Ok(Pending::with_reader(receiver, reader))
}

pub fn start(host: &Host) -> Result<Option<Pending>> {
    let Some(slot) = Slot::claim(&IN_FLIGHT, LIMIT) else {
        return Ok(None);
    };
    let request = host.prepare_get("/model/quota")?;
    spawn_pending(request, |job| slot.spawn("quota-http", None, move || job.run())).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn request() -> (mpsc::SyncSender<Reply>, Pending) {
        let (send, receiver) = mpsc::sync_channel(1);
        (send, Pending::new(receiver))
    }

    #[test]
    fn retired_quota_fetch_does_not_start_an_ordinary_provider_read() {
        use std::sync::{Arc, atomic::Ordering};
        let started = Arc::new(AtomicUsize::new(0));
        for retire in [true, false] {
            let mut queued = None;
            let (sender, receiver) = mpsc::sync_channel(1);
            let counter = Arc::clone(&started);
            let pending = spawn_pending(
                move || {
                    counter.fetch_add(1, Ordering::Relaxed);
                    Ok(Value::Bool(true))
                },
                |job| {
                    queued = Some(job);
                    Ok(receiver)
                },
            ).unwrap();
            let active = if retire { drop(pending); None } else { Some(pending) };
            let reply = queued.take().unwrap().run();
            if let Some(mut pending) = active {
                sender.send(reply).ok().unwrap();
                assert!(pending.begin_poll());
                assert_eq!(pending.take_for_poll().unwrap().result.unwrap(), Value::Bool(true));
            } else {
                assert_eq!(started.load(Ordering::Relaxed), 0, "retired quota read started");
            }
        }
        assert_eq!(started.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn observation_stages_one_response_even_while_the_sender_is_open() {
        let (send, mut pending) = request();
        assert!(!pending.begin_poll());
        assert!(pending.take_for_poll().is_none());
        send.send(Reply::new(Ok(serde_json::json!({"used_percent": 20}))))
            .unwrap();
        assert!(pending.is_ready());
        assert!(matches!(
            send.try_send(Reply::new(Ok(Value::Null))),
            Err(mpsc::TrySendError::Disconnected(_))
        ));
        assert!(pending.is_ready());
        assert!(
            pending.take_for_poll().is_none(),
            "an individual view cannot publish a late result"
        );
        assert!(pending.begin_poll());
        assert!(pending.is_ready());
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
