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

#[path = "http_worker.rs"]
mod http_worker;
use http_worker::Slot;

use super::{ApiError, Host};
use crate::{Result, anyhow, value::EncodedByteBudget};

pub const HTTP_POLL: Duration = Duration::from_millis(40);
const MAX_IN_FLIGHT: usize = 4;
const MAX_READS: usize = 32;
const MAX_CACHED_BYTES: usize = 16 * 1024 * 1024;
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

pub struct PendingHttp(Transfer<Value>);

impl PendingHttp {
    pub fn try_result(&self) -> Option<Result<Value>> {
        self.0.try_result()
    }
}

struct Transfer<T> {
    response: Receiver<Result<T>>,
    discarded: Arc<AtomicBool>,
}

impl<T: Send + 'static> Transfer<T> {
    fn start(request: impl FnOnce() -> Result<T> + Send + 'static) -> Result<Option<Self>> {
        Self::start_with_discard(&IN_FLIGHT, move |_| request)
    }

    fn start_with_discard<F>(
        in_flight: &'static AtomicUsize,
        prepare: impl FnOnce(&Arc<AtomicBool>) -> F,
    ) -> Result<Option<Self>>
    where
        F: FnOnce() -> Result<T> + Send + 'static,
    {
        let Some(slot) = Slot::claim(in_flight, MAX_IN_FLIGHT) else {
            return Ok(None);
        };
        let discarded = Arc::new(AtomicBool::new(false));
        let request = prepare(&discarded);
        let response = slot.spawn("extension-http", Some(Arc::clone(&discarded)), request)?;
        Ok(Some(Self {
            response,
            discarded,
        }))
    }

    fn try_result(&self) -> Option<Result<T>> {
        match self.response.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(anyhow!("HTTP-запрос завершился без ответа")))
            }
        }
    }
}

impl<T> Drop for Transfer<T> {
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
    revision: Option<Box<str>>,
    inspector: bool,
    session: Option<String>,
    workspace: Option<String>,
    path: String,
    query: Vec<(String, String)>,
}

impl ReadKey {
    fn matches(
        &self,
        path: &str,
        query: &[(&str, &str)],
        session: Option<&str>,
        workspace: Option<&str>,
        inspector: bool,
        revision: Option<&str>,
    ) -> bool {
        self.path == path
            && self.inspector == inspector
            && self.session.as_deref() == session
            && self.workspace.as_deref() == workspace
            && self.revision.as_deref() == revision
            && self.query.iter().map(|(k, v)| (k.as_str(), v.as_str())).eq(query.iter().copied())
    }
}

// Only cached GETs need the encoded size. Keep that walk on the worker;
// one-shot POST replies go straight to their caller without re-encoding.
type ReadTransfer = Transfer<(Value, usize)>;

impl ReadTransfer {
    fn start_read(
        request: impl FnOnce() -> Result<Value> + Send + 'static,
    ) -> Result<Option<Self>> {
        Self::start_read_accounted(&IN_FLIGHT, request, Self::response_bytes)
    }

    fn response_bytes(value: &Value) -> Result<usize> {
        // Only Reads::tick knows the remaining shared cache budget.
        let mut count = EncodedByteBudget::new(0, usize::MAX, "HTTP snapshot size overflow");
        serde_json::to_writer(&mut count, value)?;
        Ok(count.bytes())
    }

    fn start_read_accounted(
        in_flight: &'static AtomicUsize,
        request: impl FnOnce() -> Result<Value> + Send + 'static,
        account: impl FnOnce(&Value) -> Result<usize> + Send + 'static,
    ) -> Result<Option<Self>> {
        Self::start_with_discard(in_flight, move |discarded| {
            let owner = Arc::clone(discarded);
            move || {
                let value = request()?;
                // A close/invalidation may retire this GET while HTTP is in
                // flight. There is no next cache to charge in that case.
                if owner.load(Ordering::Acquire) {
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
                }
                let bytes = account(&value)?;
                Ok((value, bytes))
            }
        })
    }
}

// A GET owns its receiver until completion, then only its budgeted reply.
enum ReadEntry {
    Pending(ReadTransfer, Wake),
    Cached {
        deadline: Instant,
        bytes: usize,
        result: Result<Arc<Value>>,
    },
}

impl ReadEntry {
    fn expired(&self, now: Instant) -> bool {
        matches!(self, Self::Cached { deadline, .. } if *deadline <= now)
    }

    fn reuse(
        &self,
        host: &Host,
        waiting_views: &mut BTreeMap<Arc<str>, Vec<Wake>>,
        now: Instant,
    ) -> Option<Result<Arc<Value>>> {
        match self {
            Self::Cached { deadline, result, .. } if now < *deadline => {
                Some(match result {
                    Ok(value) => Ok(Arc::clone(value)),
                    Err(error) if error.is::<ApiError>() => {
                        Err(error.downcast_ref::<ApiError>().unwrap().clone().into())
                    }
                    Err(error) => Err(anyhow!("{error:#}")),
                })
            }
            Self::Pending(_, wake) => {
                subscribe(waiting_views, host, wake);
                Some(Err(HttpPending.into()))
            }
            _ => None,
        }
    }
}

// One token per in-flight GET (or retry round); rendering and delivery both
// run on the protocol thread. Arc keeps the SDK host movable between threads.
#[derive(Default)]
struct Signal {
    ready: AtomicBool,
    without_view: AtomicBool,
}
type Wake = Arc<Signal>;

fn subscribe(waiting_views: &mut BTreeMap<Arc<str>, Vec<Wake>>, host: &Host, wake: &Wake) {
    match host.rendering_address() {
        Some(view) if host.surface(view) != Some(crate::Surface::Preview) => {
            let waits = waiting_views.entry(Arc::clone(view)).or_default();
            if !waits.iter().any(|wait| Arc::ptr_eq(wait, wake)) {
                waits.push(Arc::clone(wake));
            }
        }
        None => wake.without_view.store(true, Ordering::Relaxed),
        Some(_) => {}
    }
}

#[derive(Default)]
pub(super) struct Reads {
    requests: HashMap<ReadKey, ReadEntry>,
    #[cfg(test)]
    owned_keys: usize,
    retry: Option<Wake>,
    first_expiry: Option<Instant>,
    waiting_views: BTreeMap<Arc<str>, Vec<Wake>>,
}

impl Reads {
    /// Drop expired bodies even if no later GET or completion drives the cache.
    /// This wait is housekeeping, not an extension poll or a retry.
    pub(super) fn receive<T>(
        &mut self,
        inbox: &Receiver<T>,
        timeout: Option<Duration>,
    ) -> std::result::Result<T, mpsc::RecvTimeoutError> {
        let started = Instant::now();
        loop {
            let now = Instant::now();
            if self.first_expiry.is_some_and(|d| d <= now) {
                let mut next = None;
                self.requests.retain(|_, entry| {
                    if let ReadEntry::Cached { deadline, .. } = entry {
                        if *deadline <= now {
                            return false;
                        }
                        next = Some(next.map_or(*deadline, |d: Instant| d.min(*deadline)));
                    }
                    true
                });
                self.first_expiry = next;
            }
            let remaining = timeout.map(|t| t.saturating_sub(now.duration_since(started)));
            let expiry = self
                .first_expiry
                .map(|deadline| deadline.saturating_duration_since(now))
                .filter(|expiry| remaining.is_none_or(|wait| *expiry < wait));
            match super::inbox::receive(inbox, expiry.or(remaining)) {
                Err(mpsc::RecvTimeoutError::Timeout) if expiry.is_some() => continue,
                result => return result,
            }
        }
    }

    pub(super) fn forget_view(&mut self, view: &str) {
        // A visible redraw is about to replace this view's subscriptions;
        // a re-registered read must still see the same admitted transfer.
        self.remove_waiter(view, false);
    }

    pub(super) fn retire_view(&mut self, view: &str) {
        self.remove_waiter(view, true);
    }

    fn remove_waiter(&mut self, view: &str, retiring: bool) {
        let Some(removed) = self.waiting_views.remove(view) else {
            return;
        };
        let waiters = &self.waiting_views;
        let orphaned = |wake: &Wake| {
            !wake.without_view.load(Ordering::Relaxed)
                && removed.iter().any(|old| Arc::ptr_eq(old, wake))
                && !waiters
                    .values()
                    .flatten()
                    .any(|other| Arc::ptr_eq(other, wake))
        };
        if self.retry.as_ref().is_some_and(&orphaned) {
            // Admission retries have no transfer to reap.
            self.retry = None;
        }
        // Forget only transfers whose final subscriber was just removed.
        // A running socket may still finish, but its abandoned reply is
        // neither cached nor reused by a later owner of this address.
        if retiring {
            self.requests.retain(|_, entry| match entry {
                ReadEntry::Pending(_, wake) => !orphaned(wake),
                ReadEntry::Cached { .. } => true,
            });
        }
    }

    fn retain_requests(&mut self, mut keep: impl FnMut(&ReadKey, &ReadEntry) -> bool) {
        let mut abandoned = Vec::new();
        self.requests.retain(|key, entry| {
            let keep = keep(key, entry);
            if !keep && let ReadEntry::Pending(_, wake) = entry {
                abandoned.push(Arc::clone(wake));
            }
            keep
        });
        if !abandoned.is_empty() {
            // Dropping a receiver stops delivery, so its wake will never
            // become ready. Remove only those subscriptions without redrawing.
            self.waiting_views.retain(|_, waits| {
                waits.retain(|wake| !abandoned.iter().any(|old| Arc::ptr_eq(old, wake)));
                !waits.is_empty()
            });
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.retry.is_some()
            || self
                .requests
                .values()
                .any(|entry| matches!(entry, ReadEntry::Pending(..)))
    }

    pub(super) fn tick(
        &mut self,
        live: impl Fn(Option<&str>, Option<&str>) -> bool,
    ) -> Option<(Vec<Arc<str>>, bool)> {
        let now = Instant::now();
        let mut retained_bytes = 0;
        self.retain_requests(|key, entry| {
            if !live(key.session.as_deref(), key.workspace.as_deref()) || entry.expired(now) {
                return false;
            }
            if let ReadEntry::Cached { bytes, .. } = entry {
                retained_bytes += *bytes;
            }
            true
        });
        let mut include_poll = None;
        let mut complete = |wake: &Wake| {
            *include_poll.get_or_insert(false) |= wake.without_view.load(Ordering::Relaxed);
            wake.ready.store(true, Ordering::Relaxed);
        };
        // A redraw cannot start a retry while either admission budget is
        // still full. Keep the existing token pending so the protocol loop
        // checks again even if no other response wakes this view.
        if self.requests.len() < MAX_READS
            && IN_FLIGHT.load(Ordering::Acquire) < MAX_IN_FLIGHT
            && let Some(wake) = self.retry.take()
        {
            complete(&wake);
        }
        for entry in self.requests.values_mut() {
            let ReadEntry::Pending(pending, wake) = entry else {
                continue;
            };
            let Some(result) = pending.try_result() else {
                continue;
            };
            complete(wake);
            let deadline = now + Duration::from_secs(1);
            // Fixed TTL and monotonically assigned deadlines: no new completion
            // expires earlier. Invalidation may leave one harmless early wake.
            self.first_expiry.get_or_insert(deadline);
            let (bytes, result) = match result {
                Ok((value, bytes)) if bytes <= MAX_CACHED_BYTES.saturating_sub(retained_bytes) => {
                    (bytes, Ok(Arc::new(value)))
                }
                Ok(_) => (0, Err(anyhow!("HTTP-снимок превышает бюджет расширения"))),
                Err(error) => (0, Err(error)),
            };
            retained_bytes += bytes;
            *entry = ReadEntry::Cached {
                deadline,
                bytes,
                result,
            };
        }
        let include_poll = include_poll?;
        let waiters = self
            .waiting_views
            .extract_if(.., |_, reads| {
                reads.iter().any(|wake| wake.ready.load(Ordering::Relaxed))
            })
            .map(|(view, _)| view)
            .collect();
        Some((waiters, include_poll))
    }

    fn read(
        &mut self,
        host: &Host,
        path: &str,
        query: &[(&str, &str)],
        inspector: bool,
        revision: Option<&str>,
    ) -> Result<Arc<Value>> {
        self.read_in_workspace(
            host,
            path,
            query,
            inspector,
            revision,
            host.workspace.as_deref(),
        )
    }

    /// An explicitly addressed history read belongs to its session, not the
    /// workspace of the window displaying that same history.
    pub(super) fn read_session_only(
        &mut self,
        host: &Host,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Arc<Value>> {
        self.read_in_workspace(host, path, query, false, None, None)
    }

    /// Consume just this completed reading, so its decoded allocation can
    /// move into a one-shot projection. An independently shared reply remains valid.
    pub(super) fn take_session_only(
        &mut self,
        host: &Host,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Value> {
        let reply = self.read_session_only(host, path, query)?;
        self.requests.retain(|key, _| !key.matches(path, query, host.session.as_deref(), None, false, None));
        Ok(Arc::unwrap_or_clone(reply))
    }

    fn read_in_workspace(
        &mut self,
        host: &Host,
        path: &str,
        query: &[(&str, &str)],
        inspector: bool,
        revision: Option<&str>,
        workspace: Option<&str>,
    ) -> Result<Arc<Value>> {
        let now = Instant::now();
        // A package often has one active reading. Compare its borrowed
        // address before copying workspace paths, revision and query pairs.
        // A previously wide table stays on the normal hashed lookup path.
        if self.requests.len() == 1
            && self.requests.capacity() <= 7
            && let Some((key, entry)) = self.requests.iter().next()
            && key.matches(path, query, host.session.as_deref(), workspace, inspector, revision)
            && let Some(result) = entry.reuse(host, &mut self.waiting_views, now)
        {
            return result;
        }
        #[cfg(test)]
        {
            self.owned_keys += 1;
        }
        let key = ReadKey {
            revision: revision.map(Into::into),
            inspector,
            session: host.session.clone(),
            workspace: workspace.map(str::to_owned),
            path: path.into(),
            query: query
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect(),
        };
        if let Some(entry) = self.requests.get(&key)
            && let Some(result) = entry.reuse(host, &mut self.waiting_views, now)
        {
            return result;
        }
        self.requests.retain(|_, entry| !entry.expired(now));
        if self.requests.len() < MAX_READS
            && let Some(pending) = {
                let request = host.prepare_http(path.to_owned(), query, None, None, inspector)?;
                ReadTransfer::start_read(request)?
            }
        {
            let wake = Wake::default();
            subscribe(&mut self.waiting_views, host, &wake);
            self.requests.insert(key, ReadEntry::Pending(pending, wake));
        } else {
            let retry = self.retry.get_or_insert_with(Wake::default);
            subscribe(&mut self.waiting_views, host, retry);
        }
        Err(HttpPending.into())
    }

    pub(super) fn invalidate(&mut self, session: Option<&str>) {
        self.retain_requests(|key, _| key.session.as_deref() != session);
    }
}

impl Host {
    /// A read may report HttpPending; the SDK redraws attached views when its
    /// session's response is ready. No extension code runs on the HTTP worker.
    pub fn deferred_api(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        if !self.deferred_http {
            return self.api(path, query);
        }
        self.http_reads
            .borrow_mut()
            .read(self, path, query, false, None)
            .map(|value| value.as_ref().clone())
    }

    /// Hold an immutable GET snapshot without copying it out of the SDK cache.
    /// Invalidation and expiry affect subsequent reads, not existing owners.
    pub fn deferred_shared_api(&self, path: &str, query: &[(&str, &str)]) -> Result<Arc<Value>> {
        self.deferred_shared_api_for_revision(path, query, None)
    }

    /// Include the observed resource revision in the local cache key. It
    /// never enters the HTTP query. A late response from an older revision
    /// cannot replace the new snapshot, even within one session.
    pub fn deferred_shared_api_for_revision(
        &self,
        path: &str,
        query: &[(&str, &str)],
        revision: Option<&str>,
    ) -> Result<Arc<Value>> {
        if !self.deferred_http {
            return self.api(path, query).map(Arc::new);
        }
        self.http_reads
            .borrow_mut()
            .read(self, path, query, false, revision)
    }

    /// Ask the same scoped commit endpoint for inspector metadata. Older Core
    /// versions reply with their usual full commit; either reply is explicit.
    pub fn deferred_commit_inspector(&self, hash: &str) -> Result<Value> {
        let path = "/workspace/commit";
        let query = [("hash", hash)];
        if self.deferred_http {
            self.http_reads
                .borrow_mut()
                .read(self, path, &query, true, None)
                .map(Arc::unwrap_or_clone)
        } else {
            self.prepare_http(path, &query, None, None, true)?()
        }
    }

    /// Transfer an inspector reply to its next cache only after the caller
    /// confirms it can retain the response. Declined replies and separately
    /// requested full/diff replies keep their existing SDK-cache lifetime.
    pub fn deferred_take_commit_inspector(
        &self,
        hash: &str,
        accept: impl FnOnce(&Value, usize) -> bool,
    ) -> Result<Value> {
        let path = "/workspace/commit";
        let query = [("hash", hash)];
        if !self.deferred_http {
            return self.prepare_http(path, &query, None, None, true)?();
        }
        let mut reads = self.http_reads.borrow_mut();
        let value = reads.read(self, path, &query, true, None)?;
        let matches = |key: &ReadKey| {
            key.matches(
                path,
                &query,
                self.session.as_deref(),
                self.workspace.as_deref(),
                true,
                None,
            )
        };
        let bytes = reads.requests.iter().find_map(|(key, entry)| {
            if matches(key) && let ReadEntry::Cached { bytes, .. } = entry {
                return Some(*bytes);
            }
            None
        });
        if bytes.is_some_and(|bytes| accept(&value, bytes)) {
            reads.requests.retain(|key, _| !matches(key));
        }
        Ok(Arc::unwrap_or_clone(value))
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
        let request = self.prepare_http(path.to_owned(), &[], Some(body), Some(timeout), false)?;
        Transfer::start(request)?
            .map(PendingHttp)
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
    fn an_abandoned_http_body_does_not_begin_cache_accounting() {
        // Drive the same worker without borrowing another test's HTTP slots.
        static TEST_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut host = Host::default();
        host.server = Some(super::super::Server {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            token: "fixture".into(),
        });

        for abandoned in [false, true] {
            let (measured, measurement) = mpsc::channel();
            let request = host.prepare_http("/fixture", &[], None, None, false).unwrap();
            let lease = ReadTransfer::start_read_accounted(&TEST_IN_FLIGHT, request, move |value| {
                let bytes = ReadTransfer::response_bytes(value)?;
                measured.send((value.as_array().unwrap().len(), bytes)).unwrap();
                Ok(bytes)
            })
            .unwrap()
            .expect("read worker slot");
            let (mut stream, _) = listener.accept().unwrap();
            assert!(read_request(&mut stream).starts_with("GET /fixture "));
            let mut live = Some(lease);
            if abandoned {
                drop(live.take());
            }
            let body = format!("[{}0]", "17,".repeat(50_000));
            reply(&mut stream, &body);
            drop(stream);
            let observed = measurement.recv_timeout(Duration::from_secs(4));
            if abandoned {
                assert_eq!(observed, Err(mpsc::RecvTimeoutError::Disconnected),
                    "an abandoned response must not count 50,001 decoded entries");
            } else {
                assert_eq!(observed, Ok((50_001, body.len())));
                let live = live.unwrap();
                let (value, bytes) =
                    live.response.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
                assert_eq!(value.as_array().unwrap().len(), 50_001);
                assert_eq!(bytes, body.len());
            }
        }
    }

    #[test]
    fn closing_last_window_retires_its_cached_http_snapshot_immediately() {
        let mut host = Host::default();
        for (context, session) in [("left", "/a"), ("sibling", "/a"), ("other", "/b")] {
            host.route_context("context", &serde_json::json!({"context": context})).unwrap();
            host.activate_session(Some(session.into()));
            host.contexts.get_mut(context).unwrap().session = Some(session.into());
        }
        let mut weak = Vec::new();
        for session in ["/a", "/b"] {
            let body = Arc::new(Value::String("x".repeat(4 * 1024 * 1024)));
            weak.push(Arc::downgrade(&body));
            host.http_reads.get_mut().requests.insert(ReadKey {
                revision: None, inspector: false, session: Some(session.into()),
                workspace: None, path: "/fixture".into(), query: vec![],
            }, ReadEntry::Cached {
                deadline: Instant::now() + Duration::from_secs(60),
                bytes: 4 * 1024 * 1024 + 2, result: Ok(body),
            });
        }
        host.close_context("left");
        assert!(weak[0].upgrade().is_some(), "the sibling still owns the session");
        host.close_context("sibling");
        assert!(weak[0].upgrade().is_none(), "closed session still owns its HTTP body");
        assert!(weak[1].upgrade().is_some(), "the unrelated session is still live");
    }

    #[test]
    fn switching_last_window_releases_the_displaced_session_http_cache() {
        use crate::{Extension, Surface};
        use serde_json::json;

        struct Fixture;
        impl Extension for Fixture {
            fn render(&mut self, _: &mut Host, _: &str, _: Surface, _: Option<&str>) -> Result {
                Ok(())
            }
        }
        let mut host = Host::default();
        let mut worker = Fixture;
        for context in ["left", "right"] {
            host.handle(&mut worker, json!({"type":"context","context":context,"session_dir":"/old"}))
                .unwrap();
        }
        let body = Arc::new(Value::String("x".repeat(4 * 1024 * 1024)));
        let old = Arc::downgrade(&body);
        host.http_reads.get_mut().requests.insert(
            ReadKey {
                revision: None, inspector: false, session: Some("/old".into()),
                workspace: None, path: "/fixture".into(), query: vec![],
            },
            ReadEntry::Cached {
                deadline: Instant::now() + Duration::from_secs(60),
                bytes: 4 * 1024 * 1024 + 2, result: Ok(body),
            },
        );
        host.handle(&mut worker, json!({"type":"context","context":"left","session_dir":"/new"}))
            .unwrap();
        assert!(old.upgrade().is_some(), "right still owns /old");
        host.handle(&mut worker, json!({"type":"session_snapshot","context":"right",
            "session_dir":"/other","entries":[],"state":{}})).unwrap();
        assert!(old.upgrade().is_none(), "displaced session still has a cached HTTP body");
    }

    #[test]
    fn consuming_tool_state_moves_its_payload_without_evicting_other_reads() {
        let session = "/fixture";
        let mut host = Host {
            deferred_http: true,
            session: Some(session.into()),
            workspace: Some("/window".into()),
            ..Host::default()
        };
        host.features.insert("session.tool_state.v1".into());
        let body = Arc::new(serde_json::json!({"revision":"proof","tool":{
            "call_id":"saved","name":"update_plan","status":"done","effective_args":null,
            "args":{"plan":[{"step":"task ".repeat(60_000),"status":"completed"}]}
        }}));
        let path = |tool: &Value| tool["args"]["plan"][0]["step"].as_str().unwrap().as_ptr();
        let old = path(&body["tool"]);
        for (name, value) in [("other_tool", Arc::new(Value::Null)), ("update_plan", body)] {
            host.http_reads.get_mut().requests.insert(
                ReadKey {
                    revision: None,
                    inspector: false,
                    session: Some(session.into()),
                    workspace: None,
                    path: "/history/tool-state".into(),
                    query: vec![("name".into(), name.into())],
                },
                ReadEntry::Cached {
                    deadline: Instant::now() + Duration::from_secs(60),
                    bytes: 300_100,
                    result: Ok(value),
                },
            );
        }
        let tool = host.deferred_take_latest_tool_state("update_plan").unwrap().unwrap();
        assert_eq!(tool["args"]["plan"][0]["step"].as_str().unwrap().len(), 300_000);
        assert_eq!(path(&tool), old, "deep copied the decoded plan");
        let reads = host.http_reads.borrow();
        assert_eq!(reads.requests.len(), 1);
        assert_eq!(reads.requests.keys().next().unwrap().query[0].1, "other_tool");
    }

    #[test]
    fn a_single_cached_read_reuses_its_exact_key_without_copying_query_paths() {
        let mut host = Host {
            deferred_http: true,
            session: Some("/fixture/session".into()),
            workspace: Some("/fixture/workspace".into()),
            ..Host::default()
        };
        let payload = Arc::new(serde_json::json!({"text":"fixture"}));
        let path = "/workspace/file";
        let file = "component/".repeat(32) + "notes.rs";
        let query = [("path", file.as_str()), ("view", "text")];
        host.http_reads.get_mut().requests.insert(
            ReadKey {
                revision: Some("v1".into()),
                inspector: false,
                session: host.session.clone(),
                workspace: host.workspace.clone(),
                path: path.into(),
                query: query.iter().map(|&(k,v)| (k.into(),v.into())).collect(),
            },
            ReadEntry::Cached {
                deadline: Instant::now() + Duration::from_secs(60),
                bytes: 40,
                result: Ok(Arc::clone(&payload)),
            },
        );
        for _ in 0..512 {
            let read = host.deferred_shared_api_for_revision(path, &query, Some("v1")).unwrap();
            assert!(Arc::ptr_eq(&payload, &read));
        }
        assert_eq!(host.http_reads.borrow().owned_keys, 0, "rebuilt a hot request key");
        assert!(host.deferred_shared_api_for_revision(path, &query, Some("v2")).is_err());
        assert!(host.deferred_shared_api_for_revision(path, &[query[1],query[0]], Some("v1")).is_err());
        host.workspace = Some("/another".into());
        assert!(host.deferred_shared_api_for_revision(path, &query, Some("v1")).is_err());
        host.workspace = Some("/fixture/workspace".into());
        host.session = Some("/other-session".into());
        assert!(host.deferred_shared_api_for_revision(path, &query, Some("v1")).is_err());
    }

    #[test]
    fn inspector_and_shared_full_commit_have_separate_cache_entries() {
        let mut host = Host::default();
        host.deferred_http = true;
        let hash = "abcdef0";
        let full = Arc::new(serde_json::json!({"hash":hash, "patch":"full"}));
        let summary = Arc::new(serde_json::json!({"commit_summary":{"hash":hash}}));
        for (inspector, reply) in [(true, &summary), (false, &full)] {
            let key = ReadKey {
                revision: None,
                inspector,
                session: None,
                workspace: None,
                path: "/workspace/commit".into(),
                query: vec![("hash".into(), hash.into())],
            };
            let deadline = Instant::now() + Duration::from_secs(60);
            host.http_reads.get_mut().requests.insert(
                key,
                ReadEntry::Cached {
                    deadline,
                    bytes: 64,
                    result: Ok(Arc::clone(reply)),
                },
            );
        }
        let mut owned = host.deferred_commit_inspector(hash).unwrap();
        assert_eq!(&owned, summary.as_ref());
        owned.take();
        assert_eq!(
            &host.deferred_commit_inspector(hash).unwrap(),
            summary.as_ref()
        );
        let shared = host
            .deferred_shared_api("/workspace/commit", &[("hash", hash)])
            .unwrap();
        assert!(Arc::ptr_eq(&shared, &full));
        host.invalidate_http_reads();
        assert!(host.http_reads.borrow().requests.is_empty());
        assert_eq!(shared["patch"], "full");
    }

    #[test]
    fn closing_the_last_saturated_read_waiter_retires_only_its_retry_tick() {
        use super::super::Callback;
        use crate::Surface;

        for unscoped in [false, true] {
            let mut host = Host { deferred_http: true, ..Host::default() };
            for index in 0..MAX_READS {
                host.http_reads.get_mut().requests.insert(
                    ReadKey {
                        revision: None, inspector: false, session: None, workspace: None,
                        path: format!("/fixture/{index}"), query: vec![],
                    },
                    ReadEntry::Cached {
                        deadline: Instant::now() + Duration::from_secs(60),
                        bytes: 4, result: Ok(Arc::new(Value::Null)),
                    },
                );
            }
            for view in ["one", "two"] {
                host.fixture_view(view, Surface::Panel);
                let id = host.view_address(view);
                host.with_callback(Some(Callback::Render(id)), |host| {
                    assert!(host.deferred_shared_api("/waiting", &[]).unwrap_err().is::<HttpPending>());
                });
            }
            if unscoped {
                assert!(host.deferred_shared_api("/background", &[]).unwrap_err().is::<HttpPending>());
            }

            host.http_reads.get_mut().forget_view("one");
            assert!(host.http_reads.get_mut().pending(), "the sibling still needs its retry");
            host.http_reads.get_mut().forget_view("two");
            assert_eq!(host.http_reads.get_mut().pending(), unscoped,
                "a retry timer with no consumer must not keep ticking");
            assert_eq!(host.http_reads.get_mut().requests.len(), MAX_READS);
        }
    }

    #[test]
    fn final_view_release_discards_only_pending_gets_without_an_unscoped_owner() {
        for unscoped in [false, true] {
            let mut reads = Reads::default();
            let wake = Wake::default();
            wake.without_view.store(unscoped, Ordering::Relaxed);
            let discarded = Arc::new(AtomicBool::new(false));
            let (_send, response) = mpsc::channel();
            reads.requests.insert(
                ReadKey {
                    revision: None,
                    inspector: false,
                    session: None,
                    workspace: None,
                    path: "/fixture".into(),
                    query: vec![],
                },
                ReadEntry::Pending(
                    Transfer { response, discarded: Arc::clone(&discarded) },
                    Arc::clone(&wake),
                ),
            );
            for view in ["first", "sibling"] {
                reads.waiting_views.insert(view.into(), vec![Arc::clone(&wake)]);
            }
            reads.retire_view("first");
            assert!(reads.pending());
            assert!(!discarded.load(Ordering::Acquire));

            // An ordinary redraw replaces its subscriptions without
            // abandoning the transfer it is about to rejoin.
            reads.forget_view("sibling");
            assert!(reads.pending());
            assert!(!discarded.load(Ordering::Acquire));
            reads.waiting_views.insert("sibling".into(), vec![Arc::clone(&wake)]);

            reads.retire_view("sibling");
            assert_eq!(reads.pending(), unscoped);
            assert_eq!(discarded.load(Ordering::Acquire), !unscoped);
        }
    }

    #[test]
    fn a_full_http_cache_does_not_redraw_waiting_views_on_each_tick() {
        use super::super::Callback;
        use crate::Surface;

        let mut host = Host {
            deferred_http: true,
            ..Host::default()
        };
        host.fixture_view("visible", Surface::Panel);
        let view = host.view_address("visible");
        let key = |index| ReadKey {
            revision: None,
            inspector: false,
            session: None,
            workspace: None,
            path: format!("/fixture/{index}"),
            query: vec![],
        };
        for index in 0..MAX_READS {
            host.http_reads.get_mut().requests.insert(
                key(index),
                ReadEntry::Cached {
                    deadline: Instant::now() + Duration::from_secs(60),
                    bytes: 4,
                    result: Ok(Arc::new(Value::Null)),
                },
            );
        }
        host.with_callback(Some(Callback::Render(view.clone())), |host| {
            assert!(
                host.deferred_shared_api("/waiting", &[])
                    .unwrap_err()
                    .is::<HttpPending>()
            );
        });
        let reads = host.http_reads.get_mut();
        let wake = reads.retry.as_ref().unwrap().clone();
        for _ in 0..25 {
            assert!(reads.tick(|_, _| true).is_none());
            assert!(reads.pending());
            assert!(Arc::ptr_eq(reads.retry.as_ref().unwrap(), &wake));
        }
        let Some(ReadEntry::Cached { deadline, .. }) = reads.requests.get_mut(&key(0)) else {
            panic!("test entry must still be cached");
        };
        *deadline = Instant::now();
        // Other SDK unit tests may temporarily occupy the process-wide pool.
        let timeout = Instant::now() + Duration::from_secs(2);
        let wakes = loop {
            if let Some(wakes) = reads.tick(|_, _| true) {
                break wakes;
            }
            assert!(Instant::now() < timeout);
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(wakes, (vec![view], false));
        assert!(!reads.pending());
        assert!(reads.tick(|_, _| true).is_none());
    }

    #[test]
    fn cache_expiry_neither_wakes_a_view_nor_renews_its_poll_timeout() {
        let mut reads = Reads::default();
        let key = |path: &str| ReadKey {
            revision: None,
            inspector: false,
            session: None,
            workspace: None,
            query: vec![],
            path: path.into(),
        };
        let now = Instant::now();
        for (path, wait) in [("first", 10), ("second", 60000)] {
            let deadline = now + Duration::from_millis(wait);
            reads.first_expiry.get_or_insert(deadline);
            reads.requests.insert(
                key(path),
                ReadEntry::Cached {
                    deadline,
                    bytes: 3,
                    result: Ok(Arc::new(Value::Null)),
                },
            );
        }
        let (sender, inbox) = mpsc::channel();
        sender.send(1).unwrap();
        assert_eq!(reads.receive(&inbox, None), Ok(1));
        assert_eq!(
            reads.receive(&inbox, Some(Duration::from_millis(50))),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        assert!(!reads.requests.contains_key(&key("first")));
        assert!(reads.requests.contains_key(&key("second")));
        assert!(reads.waiting_views.is_empty());
        assert!(reads.tick(|_, _| true).is_none());
        drop(sender);
        assert_eq!(
            reads.receive(&inbox, None),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn invalidated_or_out_of_scope_reads_release_waiters_without_redrawing() {
        let mut reads = Reads::default();
        let shared_view: Arc<str> = "mounted".into();
        let retired_view: Arc<str> = "retired".into();
        let add_read = |reads: &mut Reads, session: &str, views: &[&Arc<str>]| {
            let (sender, response) = mpsc::channel();
            let discarded = Arc::new(AtomicBool::new(false));
            let pending = Transfer {
                response,
                discarded: discarded.clone(),
            };
            let wake = Wake::default();
            for view in views {
                reads
                    .waiting_views
                    .entry(Arc::clone(view))
                    .or_default()
                    .push(wake.clone());
            }
            let key = ReadKey {
                revision: None,
                inspector: false,
                session: Some(session.into()),
                workspace: None,
                path: "/history".into(),
                query: Vec::new(),
            };
            assert!(
                reads
                    .requests
                    .insert(key, ReadEntry::Pending(pending, wake.clone()))
                    .is_none()
            );
            (sender, discarded, wake)
        };
        let (survivor, _, survivor_wake) = add_read(&mut reads, "live", &[&shared_view]);
        for index in 0..96 {
            let (sender, discarded, wake) =
                add_read(&mut reads, "old", &[&shared_view, &retired_view]);
            if index % 2 == 0 {
                reads.invalidate(Some("old"));
                assert!(reads.tick(|_, _| true).is_none());
            } else {
                assert!(reads.tick(|session, _| session != Some("old")).is_none());
            }
            assert!(discarded.load(Ordering::Acquire));
            assert!(sender.send(Ok((Value::Null, 4))).is_err());
            assert!(!reads.waiting_views.contains_key(&retired_view));
            assert_eq!(Arc::strong_count(&wake), 1);
            let waits = &reads.waiting_views[&shared_view];
            assert_eq!(waits.len(), 1);
            assert!(Arc::ptr_eq(&waits[0], &survivor_wake));
        }
        survivor.send(Ok((Value::Null, 4))).unwrap();
        assert_eq!(reads.tick(|_, _| true), Some((vec![shared_view], false)));
        assert!(reads.waiting_views.is_empty());
    }

    #[test]
    fn a_render_waiter_shares_the_route_address_until_delivery() {
        use super::super::Callback;
        use crate::Surface;

        let mut host = Host::default();
        host.fixture_view("ordinary panel", Surface::Panel);
        host.fixture_view("preview", Surface::Preview);
        let id = host.view_address("ordinary panel");
        let preview = host.view_address("preview");
        let mut reads = Reads::default();
        let wake = Wake::default();
        host.with_callback(Some(Callback::Render(id.clone())), |host| {
            subscribe(&mut reads.waiting_views, host, &wake);
            subscribe(&mut reads.waiting_views, host, &wake);
        });
        let (registered, waits) = reads.waiting_views.get_key_value(id.as_ref()).unwrap();
        assert!(Arc::ptr_eq(registered, &id));
        assert_eq!(waits.len(), 1);

        host.with_callback(Some(Callback::Render(preview)), |host| {
            subscribe(&mut reads.waiting_views, host, &wake);
        });
        assert!(!reads.waiting_views.contains_key("preview"));
        assert!(!wake.without_view.load(Ordering::Relaxed));

        reads.retry = Some(wake);
        let (ready, unscoped) = reads.tick(|_, _| true).unwrap();
        assert!(!unscoped);
        assert_eq!(ready.len(), 1);
        assert!(Arc::ptr_eq(&ready[0], &id));
        assert!(reads.waiting_views.is_empty());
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
        assert!(reads.tick(|_, _| true).is_none());
        reads.retry = Some(shared);
        let (views, poll) = reads.tick(|_, _| true).unwrap();
        assert!(views.iter().map(Arc::as_ref).eq(["first", "second"]));
        assert!(!poll);
        assert!(reads.tick(|_, _| true).is_none());
        other.without_view.store(true, Ordering::Relaxed);
        reads.retry = Some(other);
        let (views, poll) = reads.tick(|_, _| true).unwrap();
        assert!(views.iter().map(Arc::as_ref).eq(["rebound"]));
        assert!(poll);
    }

    #[test]
    fn revision_is_local_and_a_late_response_cannot_replace_a_fresher_patch() {
        let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let origin = format!("http://{}", server.local_addr().unwrap());
        let (started, first) = mpsc::channel();
        let (release, go) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut old = server.accept().unwrap().0;
            let old_request = read_request(&mut old);
            assert!(old_request.starts_with("GET /workspace/diff?path=test.txt HTTP/"));
            started.send(()).unwrap();
            let mut new = server.accept().unwrap().0;
            assert_eq!(
                read_request(&mut new).lines().next(),
                old_request.lines().next()
            );
            reply(&mut new, "\"new\"");
            go.recv_timeout(Duration::from_secs(3)).unwrap();
            reply(&mut old, "\"old\"");
        });
        let mut host = Host::default();
        host.deferred_http = true;
        host.server = Some(super::super::Server {
            origin,
            token: "fixture".into(),
        });
        let read = |revision| {
            host.deferred_shared_api_for_revision(
                "/workspace/diff",
                &[("path", "test.txt")],
                Some(revision),
            )
        };
        let settle = || {
            let deadline = Instant::now() + Duration::from_secs(3);
            while host.http_reads.borrow_mut().tick(|_, _| true).is_none() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        assert!(read("r1").unwrap_err().is::<HttpPending>());
        first.recv_timeout(Duration::from_secs(3)).unwrap();
        for _ in 0..32 {
            assert!(read("r1").unwrap_err().is::<HttpPending>());
        }
        assert_eq!(host.http_reads.borrow().owned_keys, 1);
        assert!(read("r2").unwrap_err().is::<HttpPending>());
        settle();
        let fresh = read("r2").unwrap();
        assert_eq!(fresh.as_ref(), "new");
        release.send(()).unwrap();
        worker.join().unwrap();
        settle();
        assert_eq!(read("r1").unwrap().as_ref(), "old");
        assert!(Arc::ptr_eq(&fresh, &read("r2").unwrap()));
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
        assert!(
            host.http_reads
                .get_mut()
                .tick(|session, _| session == Some("new"))
                .is_none()
        );
        assert!(
            host.deferred_api("/example", &[])
                .unwrap_err()
                .is::<HttpPending>()
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while host
            .http_reads
            .get_mut()
            .tick(|session, _| session == Some("new"))
            .is_none()
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(host.deferred_api("/example", &[]).unwrap(), "new");
        let snapshot = host.deferred_shared_api("/example", &[]).unwrap();
        assert!(Arc::ptr_eq(
            &snapshot,
            &host.deferred_shared_api("/example", &[]).unwrap()
        ));
        // A caller using the original API still owns an independent tree.
        let mut owned = host.deferred_api("/example", &[]).unwrap();
        owned.take();
        assert_eq!(snapshot.as_ref(), "new");
        release.send(()).unwrap();
        server.join().unwrap();
        assert_eq!(host.deferred_api("/example", &[]).unwrap(), "new");
        host.invalidate_http_reads();
        assert!(host.http_reads.borrow().requests.is_empty());
        assert_eq!(snapshot.as_ref(), "new");
    }
}

#[cfg(test)]
#[test]
fn accepted_inspector_reply_moves_into_the_package_without_retiring_its_full_sibling() {
    let mut host = Host::default();
    host.deferred_http = true;
    let hash = "0123456789abcdef";
    let summary = serde_json::json!({"commit_summary":{"body":"x".repeat(128 * 1024)}});
    let body = summary["commit_summary"]["body"].as_str().unwrap().as_ptr();
    let full = Arc::new(serde_json::json!({"patch":"full"}));
    for (inspector, value) in [(true, Arc::new(summary)), (false, Arc::clone(&full))] {
        host.http_reads.get_mut().requests.insert(
            ReadKey {
                revision: None,
                inspector,
                session: None,
                workspace: None,
                path: "/workspace/commit".into(),
                query: vec![("hash".into(), hash.into())],
            },
            ReadEntry::Cached {
                deadline: Instant::now() + Duration::from_secs(60),
                bytes: 131_120,
                result: Ok(value),
            },
        );
    }
    let declined = host.deferred_take_commit_inspector(hash, |_, _| false).unwrap();
    assert_ne!(declined["commit_summary"]["body"].as_str().unwrap().as_ptr(), body);
    assert_eq!(host.http_reads.borrow().requests.len(), 2);
    let admitted = host.deferred_take_commit_inspector(hash, |value, bytes| {
        assert_eq!(bytes, 131_120);
        value.get("commit_summary").is_some()
    }).unwrap();
    assert_eq!(admitted["commit_summary"]["body"].as_str().unwrap().as_ptr(), body);
    assert_eq!(host.http_reads.borrow().requests.len(), 1);
    let other = host.deferred_shared_api("/workspace/commit", &[("hash", hash)]).unwrap();
    assert!(Arc::ptr_eq(&other, &full));
}
