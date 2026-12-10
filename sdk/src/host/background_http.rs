//! A bounded background channel shared by the package's HTTP consumers.
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

use serde_json::Value;

use super::{ApiError, Host};
use crate::{Result, anyhow};

pub const HTTP_POLL: Duration = Duration::from_millis(40);
const MAX_IN_FLIGHT: usize = 4;
const MAX_READS: usize = 32;
const MAX_CACHED_BYTES: usize = 16 * 1024 * 1024;
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

struct Slot;
impl Slot {
    fn acquire() -> Option<Self> {
        IN_FLIGHT
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used < MAX_IN_FLIGHT).then_some(used + 1)
            })
            .ok()
            .map(|_| Self)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Count(usize);

impl std::io::Write for Count {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub struct PendingHttp {
    response: Receiver<Result<(Value, usize)>>,
    discarded: Arc<AtomicBool>,
}

impl PendingHttp {
    pub(crate) fn start(
        request: impl FnOnce() -> Result<Value> + Send + 'static,
    ) -> Result<Option<Self>> {
        let Some(slot) = Slot::acquire() else {
            return Ok(None);
        };
        let (sender, response) = mpsc::sync_channel(1);
        let discarded = Arc::new(AtomicBool::new(false));
        let canceled = discarded.clone();
        std::thread::Builder::new()
            .name("extension-http".into())
            .spawn(move || {
                let _slot = slot;
                if !canceled.load(Ordering::Acquire) {
                    let result = request().and_then(|value| {
                        let mut count = Count(0);
                        serde_json::to_writer(&mut count, &value)?;
                        Ok((value, count.0))
                    });
                    if !canceled.load(Ordering::Acquire) {
                        let _ = sender.send(result);
                    }
                }
            })?;
        Ok(Some(Self {
            response,
            discarded,
        }))
    }

    pub fn try_result(&self) -> Option<Result<Value>> {
        self.try_sized_result()
            .map(|result| result.map(|(value, _)| value))
    }

    fn try_sized_result(&self) -> Option<Result<(Value, usize)>> {
        match self.response.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(anyhow!("HTTP-запрос завершился без ответа")))
            }
        }
    }
}

impl Drop for PendingHttp {
    fn drop(&mut self) {
        self.discarded.store(true, Ordering::Release);
    }
}

#[derive(Debug)]
pub struct HttpPending;
impl std::fmt::Display for HttpPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Загрузка…")
    }
}
impl std::error::Error for HttpPending {}

#[derive(Hash, Eq, PartialEq)]
struct ReadKey {
    session: Option<String>,
    workspace: Option<String>,
    path: String,
    query: Vec<(String, String)>,
}

struct ReadEntry {
    pending: Option<(PendingHttp, Wake)>,
    cached: Option<(Instant, usize, Result<Value>)>,
}

// One token per in-flight GET (or retry round); rendering and delivery both
// run on the protocol thread. Arc keeps the SDK host movable between threads.
#[derive(Default)]
struct Signal {
    ready: AtomicBool,
    without_view: AtomicBool,
}
type Wake = Arc<Signal>;

#[derive(Default)]
pub(super) struct Reads {
    requests: HashMap<ReadKey, ReadEntry>,
    retry: Option<Wake>,
    pub(super) unscoped_completion: bool,
    waiting_views: BTreeMap<String, Vec<Wake>>,
}

impl Reads {
    pub(super) fn forget_view(&mut self, view: &str) {
        self.waiting_views.remove(view);
    }

    pub(super) fn ready_views(&mut self) -> Vec<String> {
        self.waiting_views
            .extract_if(.., |_, reads| {
                reads.iter().any(|wake| wake.ready.load(Ordering::Relaxed))
            })
            .map(|(view, _)| view)
            .collect()
    }

    pub(super) fn pending(&self) -> bool {
        self.retry.is_some() || self.requests.values().any(|entry| entry.pending.is_some())
    }

    pub(super) fn tick(&mut self, live: impl Fn(Option<&str>, Option<&str>) -> bool) -> bool {
        let now = Instant::now();
        self.requests.retain(|key, entry| {
            live(key.session.as_deref(), key.workspace.as_deref())
                && (entry.pending.is_some()
                    || entry
                        .cached
                        .as_ref()
                        .is_some_and(|(deadline, _, _)| now < *deadline))
        });
        self.unscoped_completion = false;
        let mut updated = false;
        if let Some(wake) = self.retry.take() {
            self.unscoped_completion |= wake.without_view.load(Ordering::Relaxed);
            wake.ready.store(true, Ordering::Relaxed);
            updated = true;
        }
        let mut retained_bytes = self
            .requests
            .values()
            .filter_map(|entry| entry.cached.as_ref())
            .map(|(_, bytes, _)| *bytes)
            .sum::<usize>();
        for entry in self.requests.values_mut() {
            let Some((pending, wake)) = &entry.pending else {
                continue;
            };
            let Some(result) = pending.try_sized_result() else {
                continue;
            };
            self.unscoped_completion |= wake.without_view.load(Ordering::Relaxed);
            wake.ready.store(true, Ordering::Relaxed);
            entry.pending = None;
            let deadline = now + Duration::from_secs(1);
            let (bytes, result) = match result {
                Ok((value, bytes)) if bytes <= MAX_CACHED_BYTES.saturating_sub(retained_bytes) => {
                    (bytes, Ok(value))
                }
                Ok(_) => (0, Err(anyhow!("HTTP-снимок превышает бюджет расширения"))),
                Err(error) => (0, Err(error)),
            };
            retained_bytes += bytes;
            entry.cached = Some((deadline, bytes, result));
            updated = true;
        }
        updated
    }

    fn read(&mut self, host: &Host, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let now = Instant::now();
        let key = ReadKey {
            session: host.session.clone(),
            workspace: host.workspace.clone(),
            path: path.into(),
            query: query
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect(),
        };
        let mut subscribe = |wake: &Wake| {
            if let Some(view) = host.content_requests.rendering.as_deref()
                && host.surface(view) != Some(crate::Surface::Preview)
            {
                let waits = self.waiting_views.entry(view.to_owned()).or_default();
                if !waits.iter().any(|w| Arc::ptr_eq(w, wake)) {
                    waits.push(Arc::clone(wake));
                }
            } else if host.content_requests.rendering.is_none() {
                wake.without_view.store(true, Ordering::Relaxed);
            }
        };
        if let Some(entry) = self.requests.get(&key) {
            if let Some((deadline, _, result)) = &entry.cached
                && now < *deadline
            {
                return match result {
                    Ok(value) => Ok(value.clone()),
                    Err(error) if error.is::<ApiError>() => {
                        Err(error.downcast_ref::<ApiError>().unwrap().clone().into())
                    }
                    Err(error) => Err(anyhow!("{error:#}")),
                };
            }
            if let Some((_, wake)) = &entry.pending {
                subscribe(wake);
                return Err(HttpPending.into());
            }
        }
        self.requests.retain(|_, entry| {
            entry.pending.is_some()
                || entry
                    .cached
                    .as_ref()
                    .is_some_and(|(deadline, _, _)| *deadline > now)
        });
        if self.requests.len() < MAX_READS
            && let Some(pending) = PendingHttp::start(host.prepare_http(path, query, None, None)?)?
        {
            let wake = Wake::default();
            subscribe(&wake);
            self.requests.insert(
                key,
                ReadEntry {
                    pending: Some((pending, wake)),
                    cached: None,
                },
            );
        } else {
            subscribe(self.retry.get_or_insert_with(Wake::default));
        }
        Err(HttpPending.into())
    }

    pub(super) fn invalidate(&mut self, session: Option<&str>) {
        self.requests
            .retain(|key, _| key.session.as_deref() != session);
    }
}

impl Host {
    /// A read may report HttpPending; the SDK redraws attached views when its
    /// session's response is ready. No extension code runs on the HTTP worker.
    pub fn deferred_api(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        if !self.deferred_http {
            return self.api(path, query);
        }
        self.http_reads.borrow_mut().read(self, path, query)
    }

    pub fn invalidate_http_reads(&self) {
        self.http_reads
            .borrow_mut()
            .invalidate(self.session.as_deref());
    }

    /// A user mutation is admitted once, without coalescing or replay.
    pub fn background_post(
        &self,
        path: &str,
        body: Value,
        timeout: Duration,
    ) -> Result<PendingHttp> {
        PendingHttp::start(self.prepare_http(path, &[], Some(body), Some(timeout))?)?
            .ok_or_else(|| anyhow!("Слишком много запросов расширения. Повторите действие."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    fn reply(stream: &mut std::net::TcpStream, value: &str) {
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{value}",
            value.len(),
        )
        .unwrap();
    }

    fn read_request(stream: &mut std::net::TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let mut header = String::new();
        loop {
            header.clear();
            assert_ne!(reader.read_line(&mut header).unwrap(), 0);
            if header == "\r\n" {
                return first;
            }
        }
    }

    #[test]
    fn only_current_subscribers_wake_once_when_a_shared_read_completes() {
        let mut reads = Reads::default();
        let shared = Wake::default();
        let other = Wake::default();
        for view in ["first", "second", "closed", "rebound"] {
            reads
                .waiting_views
                .insert(view.into(), vec![shared.clone()]);
        }
        reads.forget_view("closed");
        reads.forget_view("rebound");
        reads
            .waiting_views
            .insert("rebound".into(), vec![other.clone()]);
        assert!(reads.ready_views().is_empty());
        shared.ready.store(true, Ordering::Relaxed);
        assert_eq!(reads.ready_views(), ["first", "second"]);
        assert!(reads.ready_views().is_empty());
        other.ready.store(true, Ordering::Relaxed);
        assert_eq!(reads.ready_views(), ["rebound"]);
    }

    #[test]
    fn closing_a_session_during_a_slow_read_preserves_the_new_session_response() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (old_started, started) = mpsc::channel();
        let (release, release_old) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut old = listener.accept().unwrap().0;
            assert!(read_request(&mut old).contains("session_dir=old"));
            old_started.send(()).unwrap();
            let mut new = listener.accept().unwrap().0;
            assert!(read_request(&mut new).contains("session_dir=new"));
            reply(&mut new, "\"new\"");
            release_old.recv_timeout(Duration::from_secs(2)).unwrap();
            let _ = old.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n\"old\"");
        });
        let mut host = Host::default();
        host.deferred_http = true;
        host.server = Some(super::super::Server {
            origin,
            token: "fixture".into(),
        });
        host.session = Some("old".into());
        assert!(
            host.deferred_api("/example", &[])
                .unwrap_err()
                .is::<HttpPending>()
        );
        started.recv_timeout(Duration::from_secs(2)).unwrap();

        host.session = Some("new".into());
        host.http_reads
            .get_mut()
            .tick(|session, _| session == Some("new"));
        assert!(
            host.deferred_api("/example", &[])
                .unwrap_err()
                .is::<HttpPending>()
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while !host
            .http_reads
            .get_mut()
            .tick(|session, _| session == Some("new"))
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(host.deferred_api("/example", &[]).unwrap(), "new");
        release.send(()).unwrap();
        server.join().unwrap();
        assert_eq!(host.deferred_api("/example", &[]).unwrap(), "new");
    }
}
