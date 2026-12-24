use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};
use serde::Serialize;
use serde_json::{Value, json};

#[cfg(test)]
use crate::ui;
use crate::widget_primitives::SharedColumn;
use crate::{Extension, Result, Surface, ValueExt};

/// HTTP status with the server's existing user-facing error message.
#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

#[cfg(feature = "http-api")]
mod api;
#[cfg(feature = "http-api")]
pub(crate) mod background_http;
mod content_requests;
mod documents;
mod inbox;
mod instances;
mod scopes;
mod session_settings;
mod views;
mod visual_preferences;
use scopes::{Scope, SessionContext};
use session_settings::PendingSettings;
use views::OnContent::{Release, Retain};
use views::{Fill, Publication, Shown};

/// Адрес и токен HTTP API сервера из `hello`.
#[derive(Clone, Debug)]
pub struct Server {
    pub origin: String,
    pub token: String,
}

/// Typed original source of one completed fenced block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub language: String,
    pub source: String,
    pub context: Value,
    pub source_revision: Option<u64>,
}

impl Content {
    fn take_from(message: &mut Value) -> Result<Self> {
        // The protocol loop already owns this message. Move its source and
        // context into the retained view instead of cloning both payloads.
        // Keep language-before-source validation and optional metadata rules.
        let Some(Value::Object(mut content)) = message.get_mut("content").map(Value::take) else {
            bail!("content.language is required");
        };
        let Some(Value::String(language)) = content.remove("language") else {
            bail!("content.language is required");
        };
        let Some(Value::String(source)) = content.remove("source") else {
            bail!("content.source is required");
        };
        Ok(Self {
            language,
            source,
            context: content.remove("context").unwrap_or(Value::Null),
            source_revision: content.get("source_revision").and_then(Value::as_u64),
        })
    }
}

/// Views currently consuming one resource of one extension instance.
/// Call `acquire` on a read, `release` on close or when the same ID is
/// rebound to a surface that no longer reads. A mounted badge need not
/// consume data: the package chooses demand, not just the surface kind.
#[derive(Default)]
pub struct ViewReaders(HashSet<Arc<str>>);

impl ViewReaders {
    pub fn acquire(&mut self, host: &Host, view: &str) {
        if !self.0.contains(view) {
            // Share the route ID with the host. Standalone renders can run
            // directly with a default host and no protocol route.
            self.0.insert(host.view_address(view));
        }
    }

    /// True only when this call retires the last reader. An unrelated or
    /// repeated close must not invalidate a later cached result.
    pub fn release(&mut self, view: &str) -> bool {
        self.0.remove(view) && self.0.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

// A route survives a rehost or a new surface. Only close ends its action sequence.
#[derive(Default)]
struct ViewRoute {
    context: Arc<str>,
    sequence: u64,
    hidden: bool,
    // Distinguish the first mount from a rebind; a root can already be shown.
    surface: Option<Surface>,
    // A callback may retarget the document while rendering its original argument.
    argument: Option<Arc<String>>,
    // Only Content and a preview with an explicit source carry a payload.
    // A rehost moves the entire route; closing it drops the source as well.
    content: Option<Arc<Content>>,
    publication: Publication,
    background_panel_root: Cell<bool>,
}

impl ViewRoute {
    fn source_revision(&self) -> Option<u64> {
        self.content.as_ref()?.source_revision
    }

    fn switch_from(&self, active: Option<&Arc<str>>) -> Option<Arc<str>> {
        (active != Some(&self.context)).then(|| Arc::clone(&self.context))
    }
}

// The addressed ID, the use of a render subscription, and deferring an
// immediate action redraw belong to the same synchronous callback.
enum Callback {
    Render(Arc<str>),
    Addressed(Arc<str>),
    Action { view: Arc<str>, visual_write: bool },
}

impl Callback {
    fn view(&self) -> &Arc<str> {
        match self {
            Self::Render(view) | Self::Addressed(view) | Self::Action { view, .. } => view,
        }
    }
}

/// Состояние, которое клиент присылает процессу, и способы ему ответить.
#[derive(Default)]
pub struct Host {
    pub server: Option<Server>,
    pub features: HashSet<String>,
    pub workspace: Option<String>,
    /// Сессия активного чата.
    pub session: Option<String>,
    /// Последнее состояние сессии (`session_snapshot`/`session_update`),
    /// с учётом локальной проекции, если пакет явно её включил.
    pub state: Option<Value>,
    /// Новый чат открыт, его снимок ещё не пришёл: значки ждут, а не мигают пустыми.
    pub awaiting_snapshot: bool,
    pub entries: Vec<Value>,
    session_event_epoch: u64,
    mounted_entries_epoch: u64,
    session_snapshot_epoch: u64,
    mounted_snapshot_epoch: u64,
    project_session_state: Option<fn(&mut Value)>,
    project_session_entries: Option<fn(&mut [Value])>,
    ignores_projected_null_tail: bool,
    session_state_render_key: Option<fn(&Value) -> &Value>,
    session_state_render_compare: Option<fn(&Value, &Value) -> bool>,
    ordered_render_key: bool,
    pub active_document: Option<Value>,
    pub command_error: Option<String>,
    poll_render: bool,
    background_render: bool,
    // The public SDK can show before a route arrives. Move this fallback
    // into the route on its first mount; it cannot admit actions or closes.
    unbound_roots: HashMap<String, Shown>,
    content_requests: content_requests::ContentRequests,
    pending: PendingSettings,
    counter: u64,
    #[cfg(feature = "http-api")]
    http: api::Client,
    #[cfg(feature = "http-api")]
    deferred_http: bool,
    #[cfg(feature = "http-api")]
    http_reads: std::cell::RefCell<background_http::Reads>,
    current_context: Option<Arc<str>>,
    callback: Option<Callback>,
    empty_preferences: crate::Preferences,
    contexts: HashMap<Arc<str>, Scope>,
    sessions: HashMap<Option<String>, SessionContext>,
    sessions_need_prune: bool,
    session_prune_epoch: u64,
    // One owner also provides the ordered iteration used for rendering.
    routes: BTreeMap<Arc<str>, ViewRoute>,
    #[cfg(test)]
    sent: std::cell::RefCell<Vec<Value>>,
}

fn write_frame(out: impl std::io::Write, message: &impl Serialize) {
    use std::io::Write as _;
    // JSON escaping writes many short fragments; buffer them without keeping a whole frame.
    let mut out = std::io::BufWriter::with_capacity(8 * 1024, out);
    if serde_json::to_writer(&mut out, message).is_ok() {
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
    // Don't retry buffered output on drop after a failed explicit flush.
    let _ = out.into_parts();
}

#[cfg(test)]
mod frame_writer_tests {
    use super::*;

    #[derive(Default)]
    struct Probe {
        bytes: Vec<u8>,
        fail_at: Option<usize>,
        failed_writes: usize,
        flushes: usize,
    }

    impl std::io::Write for Probe {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let room = self
                .fail_at
                .map_or(buf.len(), |limit| limit.saturating_sub(self.bytes.len()));
            if room == 0 && !buf.is_empty() {
                self.failed_writes += 1;
                return Err(std::io::Error::other("fixture pipe failure"));
            }
            let n = buf.len().min(3).min(room);
            self.bytes.extend_from_slice(&buf[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    #[test]
    fn frame_flush_preserves_bytes_under_short_writes() {
        let value = json!({"fixture": "Ж\n\\abc"});
        let bytes = (value.to_string() + "\n").into_bytes();
        let mut probe = Probe::default();
        write_frame(&mut probe, &value);
        assert_eq!(probe.bytes, bytes);
        assert_eq!((probe.failed_writes, probe.flushes), (0, 1));
        let mut probe = Probe {
            fail_at: Some(9),
            ..Probe::default()
        };
        write_frame(&mut probe, &value);
        assert_eq!(probe.bytes, bytes[..9]);
        assert_eq!((probe.failed_writes, probe.flushes), (1, 0));
    }

    #[test]
    fn serialization_failure_flushes_prefix_without_a_delimiter() {
        struct Fail;
        impl Serialize for Fail {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let mut fields = serializer.serialize_map(None)?;
                fields.serialize_entry("fixture", "prefix")?;
                Err(serde::ser::Error::custom("fixture serializer"))
            }
        }
        let mut probe = Probe::default();
        write_frame(&mut probe, &Fail);
        assert_eq!(probe.bytes, br#"{"fixture":"prefix""#);
        assert_eq!(probe.flushes, 1);
    }
}

impl Host {
    fn poll_views(&self) -> impl Iterator<Item = (&Arc<str>, &Option<String>)> {
        self.routes.iter().filter_map(|(id, route)| {
            (!route.hidden && route.surface.is_some_and(|s| s != Surface::Preview))
                .then(|| (id, self.route_session_key(route)))
        })
    }

    #[cfg(feature = "http-api")]
    fn tick_http_reads(&self) -> Option<(Vec<Arc<str>>, bool)> {
        // Most windows share one chat. Keep it inline, including a live
        // session-less view (Some(None)), and index only other chats.
        let mut sessions = self.poll_views().map(|(_, session)| session.as_deref());
        let first = sessions.next();
        let others: HashSet<_> = sessions.filter(|session| Some(*session) != first).collect();
        self.http_reads
            .borrow_mut()
            .tick(|session, _| Some(session) == first || others.contains(&session))
    }

    /// Only sessions that can render on a timer contribute a deadline.
    fn poll<E: Extension + Default>(
        &self,
        extension: &instances::Instances<E>,
    ) -> Option<Duration> {
        // Isolated trees may contain ordinary Content surfaces. Their Hello
        // has no server, so children cannot start production refresh timers.
        self.server.as_ref()?;
        let mut sessions = self.poll_views().map(|(_, session)| session);
        let first = sessions.next()?;
        let first_timeout = extension.session_poll(first);
        if self.contexts.len() <= 1 {
            return first_timeout;
        }
        // Query each instance once: poll() may consume a one-shot wake.
        // Multiple views of the first session need no set allocation.
        let mut others = HashSet::new();
        sessions
            .filter(|session| *session != first && others.insert(*session))
            .filter_map(|session| extension.session_poll(session))
            .chain(first_timeout)
            .min()
    }

    fn render_poll_ready<E: Extension + Default>(
        &mut self,
        extension: &mut instances::Instances<E>,
    ) {
        self.render_ready(extension, Vec::new(), true);
    }

    /// HTTP waiters are naturally sorted by view ID. Include legacy polling
    /// recipients only for a timer or a read initiated outside a render.
    fn render_ready<E: Extension + Default>(
        &mut self,
        extension: &mut instances::Instances<E>,
        waiters: Vec<Arc<str>>,
        include_poll: bool,
    ) {
        // Like poll(), keep the first session inline. A tick may visit several
        // views of one chat; even a false readiness result is consumed only once.
        let mut first = None;
        let mut others = HashMap::new();
        let mut poll_ready = |session| {
            let (key, ready) =
                *first.get_or_insert_with(|| (session, extension.session_poll_ready(session)));
            if session == key {
                return ready;
            }
            *others
                .entry(session)
                .or_insert_with(|| extension.session_poll_ready(session))
        };
        let mut views: Vec<_> = if include_poll {
            self.poll_views()
                .filter_map(|(view, session)| {
                    let polled = poll_ready(session);
                    (polled || waiters.binary_search(view).is_ok())
                        .then(|| (Arc::clone(view), polled))
                })
                .collect()
        } else {
            // A render-only completion never visits unrelated views.
            waiters
                .into_iter()
                .map(|view| {
                    let polled = poll_ready(self.view_session_key(&view));
                    (view, polled)
                })
                .collect()
        };
        if E::poll_badges_last() {
            views.sort_by_key(|(view, _)| self.surface(view) == Some(Surface::Badge));
        }
        self.background_render = true;
        for (view, polled) in views {
            self.poll_render = polled;
            self.render_view(extension, &view);
        }
        self.poll_render = false;
        self.background_render = false;
    }

    /// True for background refresh callbacks (timer or HTTP completion),
    /// never for an explicit render, action, or incoming state event.
    pub fn is_background_render(&self) -> bool {
        self.background_render
    }

    /// True in render callbacks started by the idle refresh timer. A package
    /// may omit an unchanged view while still acknowledging explicit actions.
    pub fn is_poll_render(&self) -> bool {
        self.poll_render
    }

    pub fn send(&self, mut message: Value) {
        // Public raw output predates show*. Preserve its &self API and legacy
        // wire, while assigning modern causality from the active callback.
        // Caller-supplied tokens cannot label another request or view.
        let kind = message.str("type");
        if matches!(kind, "view" | "content_error")
            && let Some(view) = message.opt_str("view")
            && self.content_render_enabled(view)
        {
            let render = self.record_content_output(view, kind == "content_error");
            message["content_render"] =
                serde_json::to_value(render).expect("content render metadata");
        }
        self.send_ref(&message);
    }

    fn send_ref(&self, message: &impl Serialize) {
        #[cfg(test)]
        {
            let sent = serde_json::to_value(message).expect("serializing a wire message");
            self.sent.borrow_mut().push(sent);
        }
        #[cfg(not(test))]
        write_frame(std::io::stdout().lock(), message);
    }

    /// Monotonic input counters, independent of redraws and surface opens.
    /// A failed read can retry after a new snapshot/metadata update; a
    /// successful compact projection can distinguish a new full baseline.
    pub fn session_event_epoch(&self) -> u64 {
        self.session_event_epoch
    }

    /// Last SDK-installed snapshot or effective splice of this session’s entries.
    /// A projected one-slot null replacement, metadata updates, view switches
    /// and writes in other sessions leave entry-derived projections valid.
    /// Opted-in projections also keep the epoch for null-only tail splices.
    pub fn mounted_entries_epoch(&self) -> u64 {
        self.mounted_entries_epoch
    }

    pub fn session_snapshot_epoch(&self) -> u64 {
        self.session_snapshot_epoch
    }

    /// Last full snapshot actually installed in the mounted session. Unlike
    /// the process input counter, another session's snapshot cannot change it.
    pub fn mounted_snapshot_epoch(&self) -> u64 {
        self.mounted_snapshot_epoch
    }

    pub fn badge(&self, view: &str, title: &str, lines: Vec<String>, face: Option<Value>) {
        self.send_badge(view, title, lines, face, false);
    }

    pub fn hide_badge(&self, view: &str, title: &str) {
        self.send_badge(view, title, Vec::new(), None, true);
    }

    /// Значок целиком; скрытый значок может сохранить строки и лицо до следующего показа.
    pub fn send_badge(
        &self,
        view: &str,
        title: &str,
        lines: Vec<String>,
        face: Option<Value>,
        hidden: bool,
    ) {
        struct Lines<'a> {
            base: &'a [String],
            errors: [Option<&'a str>; 2],
        }

        impl Serialize for Lines<'_> {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                serializer.collect_seq(
                    self.base
                        .iter()
                        .map(String::as_str)
                        .chain(self.errors.into_iter().flatten()),
                )
            }
        }
        fn serialize_face<S: serde::Serializer>(
            face: &Option<Value>,
            serializer: S,
        ) -> std::result::Result<S::Ok, S::Error> {
            match face {
                Some(face) => face.serialize(serializer),
                None => serializer.collect_map([("type", "icon"), ("tone", "muted")]),
            }
        }

        #[derive(Serialize)]
        #[serde(tag = "type", rename = "badge")]
        struct Badge<'a> {
            view: &'a str,
            session_dir: Option<&'a str>,
            hidden: bool,
            title: &'a str,
            lines: Lines<'a>,
            #[serde(serialize_with = "serialize_face")]
            face: Option<Value>,
        }
        self.send_ref(&Badge {
            view,
            session_dir: self.session.as_deref(),
            hidden,
            title,
            lines: Lines {
                base: &lines,
                errors: [
                    self.command_error.as_deref(),
                    self.visual_preferences_error(),
                ],
            },
            face,
        });
    }

    pub fn show(&mut self, view: &str, root: Value) {
        self.show_with_keys(view, root, json!({}));
    }

    /// Set a document's visible caption without changing its stable argument.
    pub fn show_with_title(&mut self, view: &str, root: Value, title: &str) {
        self.show_root(view, Shown::Owned(root), Release, Some(title), None);
    }

    pub fn show_with_keys(&mut self, view: &str, root: Value, keys: Value) {
        self.show_root(view, Shown::Owned(root), Release, None, Some(keys));
    }

    /// Show one immutable root shared with a render cache or another view.
    pub fn show_shared_root(&mut self, view: &str, root: Arc<Value>) {
        self.show_shared_root_with_keys(view, root, json!({}));
    }

    /// On Content, release this root after delivery. The renderer must own
    /// any roots it wants to reuse. Other surfaces retain their error fallback.
    pub fn show_transient_root(&mut self, view: &str, root: Arc<Value>) {
        self.show_root(view, Shown::Shared(root), Release, None, Some(json!({})));
    }

    /// Show an immutable root with this view's own key bindings.
    pub fn show_shared_root_with_keys(&mut self, view: &str, root: Arc<Value>, keys: Value) {
        self.show_root(view, Shown::Shared(root), Retain, None, Some(keys));
    }

    /// Show an immutable column, retaining its children until replacement or close.
    pub fn show_shared_column(&mut self, view: &str, root: SharedColumn) {
        self.show_root(view, Shown::Column(root), Retain, None, Some(json!({})));
    }

    /// On Content, release this column after delivery. The renderer must own
    /// any children it wants to reuse. Other surfaces retain their error fallback.
    pub fn show_transient_column(&mut self, view: &str, root: SharedColumn) {
        self.show_root(view, Shown::Column(root), Release, None, Some(json!({})));
    }

    /// Show a fill view without copying its immutable children from a cache.
    pub fn show_shared_fill(&mut self, view: &str, children: Vec<Arc<Value>>) {
        let root = Shown::Fill(Fill { children });
        self.show_root(view, root, Retain, None, Some(json!({})));
    }

    /// Вид уже показан с открытия поверхности; новая поверхность — повод перечитать данные.
    pub fn is_shown(&self, view: &str) -> bool {
        self.routes.get(view).map_or_else(
            || self.unbound_roots.contains_key(view),
            |route| route.publication.was_shown(),
        )
    }

    /// Source belonging to this content view. Never inferred from a document argument.
    pub fn content(&self, view: &str) -> Option<&Content> {
        self.routes.get(view)?.content.as_deref()
    }

    /// Share the immutable input with a renderer that needs its original
    /// bytes between revisions. Ordinary renderers can borrow `content()`.
    pub fn share_content(&self, view: &str) -> Option<Arc<Content>> {
        self.routes.get(view)?.content.clone()
    }

    pub fn surface(&self, view: &str) -> Option<Surface> {
        self.routes.get(view)?.surface
    }

    /// Whether a visible surface in the active session matches this predicate.
    pub fn has_session_view(&self, matches: impl Fn(Surface, Option<&str>) -> bool) -> bool {
        self.routes.values().any(|route| {
            !route.hidden
                && self.route_session_key(route) == &self.session
                && route.surface.is_some_and(|surface| {
                    matches(surface, route.argument.as_deref().map(String::as_str))
                })
        })
    }

    pub fn argument(&self, view: &str) -> Option<&str> {
        let route = self.routes.get(view)?;
        route.argument.as_deref().map(String::as_str)
    }

    fn sequence(&self, view: &str) -> u64 {
        self.routes.get(view).map_or(0, |route| route.sequence)
    }

    fn index_view(&mut self, view: &str) -> &mut ViewRoute {
        let id: Arc<str> = view.into();
        self.routes.entry(id).or_insert_with(|| ViewRoute {
            publication: self
                .unbound_roots
                .remove(view)
                .map_or(Publication::default(), |root| {
                    Publication::Retained(Box::new(root))
                }),
            ..ViewRoute::default()
        })
    }

    #[cfg(test)]
    fn fixture_view(&mut self, view: &str, surface: Surface) -> &mut ViewRoute {
        let route = self.index_view(view);
        route.surface = Some(surface);
        route
    }

    pub fn has_feature(&self, feature: &str) -> bool {
        self.features.contains(feature)
    }

    /// Refresh this package's content surfaces across chats and windows after
    /// changing shared preferences. The client coalesces in-flight renders;
    /// each process reloads its own package preferences when rendered again.
    pub fn invalidate_content(&self) -> Result {
        if !self.has_feature("surfaces.content.invalidate.v1") {
            bail!("host does not support content invalidation");
        }
        self.send(json!({"type": "invalidate_content"}));
        Ok(())
    }

    /// Apply package preferences to retained production surfaces and demos.
    /// Settings pages keep their current drafts and focus.
    pub fn invalidate_surfaces(&self) -> Result {
        if !self.has_feature("surfaces.invalidate.v1") {
            bail!("host does not support surface invalidation");
        }
        self.send(json!({"type": "invalidate_surfaces"}));
        Ok(())
    }

    pub fn close_popup(&self) {
        self.send(json!({"type": "close_popup", "context": self.current_context}));
    }

    pub fn close_popup_for(&self, view: &str) {
        if self.surface(view) == Some(Surface::Popup)
            && let Some(route) = self.routes.get(view)
        {
            self.send(json!({"type": "close_popup", "context": route.context}));
        }
    }

    /// Фокус на контрол поверхности `view` (`None` — на саму поверхность).
    pub fn focus(&self, view: &str, control: Option<&str>) {
        self.send(json!({"type": "focus", "view": view, "control": control}));
    }

    pub fn clipboard(&self, text: &str) {
        #[derive(Serialize)]
        #[serde(tag = "type", rename = "clipboard")]
        struct Clipboard<'a> {
            text: &'a str,
        }
        self.send_ref(&Clipboard { text });
    }

    fn select_settings(&self) -> impl Iterator<Item = (&Value, &Value)> {
        let config = self
            .state
            .as_ref()
            .map(|state| state.at("config"))
            .unwrap_or(&Value::Null);
        config
            .list("session_settings")
            .iter()
            .filter_map(|setting| {
                let control = setting.at("control");
                (control.str("type") == "select").then_some((setting, control))
            })
    }

    /// Настройки-select в порядке конфигурации, без промежуточного списка.
    pub fn iter_session_settings(&self) -> impl Iterator<Item = &Value> {
        self.select_settings().map(|(setting, _)| setting)
    }

    /// Настройки-select из конфигурации сессии.
    pub fn session_settings(&self) -> Vec<&Value> {
        self.iter_session_settings().collect()
    }

    pub fn setting(&self, id: &str) -> Option<&Value> {
        self.select_settings()
            .find(|(setting, _)| setting.str("id") == id)
            .map(|(_, control)| control)
    }

    /// Последнее отправленное значение настройки до ответа Core.
    pub fn pending_setting(&self, id: &str) -> Option<&Value> {
        self.pending
            .iter()
            .rev()
            .find(|(_, kind, _)| kind == id)
            .map(|(_, _, value)| value)
    }

    /// Значение настройки с учётом ещё не подтверждённых изменений.
    /// Явный pending null сохраняется, а настроенный null считается отсутствием.
    pub fn setting_value_ref(&self, id: &str) -> Option<&Value> {
        if let Some(value) = self.pending_setting(id) {
            return Some(value);
        }
        self.setting(id)
            .map(|control| control.at("value"))
            .filter(|value| !value.is_null())
    }

    /// Собственная копия значения, когда оно должно пережить чтение Host.
    pub fn setting_value(&self, id: &str) -> Option<Value> {
        self.setting_value_ref(id).cloned()
    }

    fn view_address(&self, view: &str) -> Arc<str> {
        self.routes
            .get_key_value(view)
            .map_or_else(|| Arc::from(view), |(id, _)| Arc::clone(id))
    }

    fn current_view(&self) -> Option<&str> {
        self.callback
            .as_ref()
            .map(|callback| callback.view().as_ref())
    }

    /// Only a render may claim a content request or subscribe to an HTTP read.
    fn rendering_address(&self) -> Option<&Arc<str>> {
        match &self.callback {
            Some(Callback::Render(view)) => Some(view),
            _ => None,
        }
    }

    fn rendering_view(&self) -> Option<&str> {
        self.rendering_address().map(AsRef::as_ref)
    }

    // Callers catch extension failures inside `run`, before restoring the
    // displaced address. The active window/session are not callback state.
    fn with_callback<R>(
        &mut self,
        callback: Option<Callback>,
        run: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let previous = std::mem::replace(&mut self.callback, callback);
        let result = run(self);
        self.callback = previous;
        result
    }

    /// Render only the requested surface. A retained heavy document must
    /// never delay opening an unrelated panel or picker.
    fn render_view(&mut self, extension: &mut dyn Extension, view: &str) {
        #[cfg(feature = "http-api")]
        self.http_reads.get_mut().forget_view(view);
        let Some((id, route)) = self
            .routes
            .get_key_value(view)
            .filter(|(_, route)| !route.hidden)
        else {
            return;
        };
        let Some(surface) = route.surface else {
            return;
        };
        let argument = route.argument.clone();
        let id = Arc::clone(id);
        if let Some(context) = route.switch_from(self.current_context.as_ref()) {
            self.switch_context(context);
        }
        if surface == Surface::Badge && self.awaiting_snapshot {
            return;
        }
        let argument = argument.as_deref().map(String::as_str);
        self.with_callback(Some(Callback::Render(id)), |host| {
            if let Err(error) = guard(|| extension.render(host, view, surface, argument)) {
                if surface == Surface::Badge {
                    host.badge(view, "Ошибка расширения", vec![error], None);
                } else {
                    host.failed(view, &error);
                }
            }
            if surface != Surface::Badge
                && let Some(error) = host.visual_preferences_error()
            {
                host.failed(view, error);
            }
        });
    }

    fn render_all(&mut self, extension: &mut dyn Extension) {
        self.render_all_from(extension, None);
    }

    /// An action changes shared data, so other retained views still
    /// refresh, after the surface the user is currently interacting with.
    fn render_all_from(&mut self, extension: &mut dyn Extension, first: Option<&str>) {
        self.render_matching_views(extension, first, |host, route| {
            host.route_session_key(route) == &host.session
        });
    }

    fn change_session(&mut self, extension: &mut dyn Extension, session: Option<String>) -> bool {
        if session == self.session {
            return false;
        }
        self.sessions_need_prune = true;
        let closing: Vec<_> = self
            .routes
            .iter()
            .filter(|(_, route)| Some(&route.context) == self.current_context.as_ref())
            .map(|(view, _)| view.clone())
            .collect();
        for view in &closing {
            self.close_callback(extension, view);
        }
        let fresh = self.activate_session(session);
        if let Some(context) = self
            .current_context
            .as_ref()
            .and_then(|id| self.contexts.get_mut(id))
        {
            let previous = std::mem::replace(&mut context.session, self.session.clone());
            self.retire_orphan_http_reads(previous.as_deref());
        }
        for view in closing {
            self.routes
                .get_mut(&view)
                .expect("closed session route")
                .publication = Publication::default();
        }
        if self.current_context.is_none() {
            self.unbound_roots.clear();
        }
        if fresh {
            extension.session_changed(self);
        }
        true
    }

    // Projected controls can forward opaque JSON without reordering its keys.
    fn same_render_key(old: &Value, new: &Value) -> bool {
        match (old, new) {
            (Value::Object(old), Value::Object(new)) => {
                old.len() == new.len()
                    && old
                        .iter()
                        .zip(new.iter())
                        .all(|((a, x), (b, y))| a == b && Self::same_render_key(x, y))
            }
            (Value::Array(old), Value::Array(new)) => {
                old.len() == new.len()
                    && old
                        .iter()
                        .zip(new)
                        .all(|(x, y)| Self::same_render_key(x, y))
            }
            (Value::Number(old), Value::Number(new)) if old.is_f64() && new.is_f64() => {
                old.as_f64().map(f64::to_bits) == new.as_f64().map(f64::to_bits)
            }
            _ => old == new,
        }
    }

    fn take_projected_state(&self, payload: &mut Value) -> Value {
        let mut state = payload
            .get_mut("state")
            .map(Value::take)
            .unwrap_or_default();
        if let Some(project) = self.project_session_state {
            project(&mut state);
        }
        state
    }

    fn take_projected_entries(&self, message: &mut Value) -> Vec<Value> {
        let mut entries = take_entries(message);
        if let Some(project) = self.project_session_entries {
            project(&mut entries);
        }
        entries
    }

    fn handle(
        &mut self,
        extension: &mut dyn Extension,
        mut message: Value,
    ) -> std::result::Result<(), InputFailure> {
        let kind = take_text(&mut message, "type").unwrap_or_default();
        let request = self.content_requests.enabled
            && kind == "render"
            && (message.str("surface") == "content" || message.get("render_request_id").is_some());
        let result = if request {
            self.handle_content_request(extension, message)
        } else {
            self.handle_message(extension, &kind, message)
        };
        result.map_err(|error| InputFailure {
            fatal: request || matches!(kind.as_str(), "hello" | "enable_content_render_ack"),
            error,
        })
    }

    fn handle_message(
        &mut self,
        extension: &mut dyn Extension,
        kind: &str,
        mut message: Value,
    ) -> Result {
        match kind {
            "enable_content_render_ack" => self.enable_content_render_ack(&message)?,
            "context" => {
                self.route_context(kind, &message)?;
                let visual_changed = self.update_visual_context(&mut message)?;
                let session = take_text(&mut message, "session_dir");
                self.change_session(extension, session);
                // The active host owns this path. activate_context parks it
                // in the outgoing scope before switching to a sibling window.
                self.workspace = take_text(&mut message, "workspace");
                if visual_changed {
                    self.render_visual_context(extension, message.str("context"), None);
                }
            }
            "rehost" => {
                let view = message.str("view");
                let Some((context, _)) = self
                    .contexts
                    .get_key_value(message.str("context"))
                    .filter(|_| self.surface(view).is_some())
                else {
                    bail!("rehost requires a live view and context");
                };
                self.move_view(extension, view, Arc::clone(context));
                self.render_view(extension, view);
            }
            "close_context" => {
                self.close_context(message.str("context"));
            }
            "hello" => {
                if message.at("protocol").as_u64() != Some(1) {
                    bail!("This extension requires protocol 1");
                }
                self.features = message
                    .list("features")
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                let server = message.at("server");
                self.server = (!server.str("origin").is_empty()).then(|| Server {
                    origin: server.str("origin").to_owned(),
                    token: server.str("token").to_owned(),
                });
                self.workspace = take_text(&mut message, "workspace");
                if self.features.contains(content_requests::FEATURE) {
                    self.send(
                        json!({"type":"capabilities", "features":[content_requests::FEATURE]}),
                    );
                }
            }
            "visual_preferences_result" => {
                self.visual_preferences_result(extension, message)?;
            }
            "command_result" => {
                self.route_context(kind, &message)?;
                let session = message.opt_str("session_dir");
                let removed = self.acknowledge(session, message.str("id"));
                if session != self.session.as_deref() {
                    // The source window moved on. A rejection still invalidates
                    // the optimistic value in surviving views of the old chat.
                    // Do not install the late config or error in either chat.
                    if removed
                        && message.opt_str("error").is_some()
                        && let Some(route) = self.current_context.clone()
                    {
                        self.render_matching_views(extension, None, |host, route| {
                            host.route_session_key(route).as_deref() == session
                        });
                        self.activate_context(&route);
                    }
                    return Ok(());
                }
                self.command_error = take_text(&mut message, "error");
                if let Some(config) = message.get_mut("config").filter(|config| !config.is_null()) {
                    let state = self.state.get_or_insert_with(|| json!({}));
                    state["config"] = config.take();
                    if let Some(project) = self.project_session_state {
                        project(state);
                    }
                }
                self.render_all(extension);
            }
            "session_snapshot" => {
                self.route_context(kind, &message)?;
                self.session_event_epoch = self.session_event_epoch.wrapping_add(1);
                self.session_snapshot_epoch = self.session_snapshot_epoch.wrapping_add(1);
                self.change_session(extension, take_text(&mut message, "session_dir"));
                self.mounted_snapshot_epoch = self.session_snapshot_epoch;
                self.awaiting_snapshot = false;
                self.state = Some(self.take_projected_state(&mut message));
                self.entries = self.take_projected_entries(&mut message);
                self.mounted_entries_epoch = self.session_event_epoch;
                self.render_all(extension);
            }
            "session_update" => {
                self.route_context(kind, &message)?;
                if message.opt_str("session_dir") != self.session.as_deref() {
                    return Ok(());
                }
                self.session_event_epoch = self.session_event_epoch.wrapping_add(1);
                let mut redraw = true;
                if let Some(update) = message.get_mut("update") {
                    match update.str("type") {
                        "state" => {
                            let next = self.take_projected_state(update);
                            redraw = self.session_state_render_key.is_none_or(|key| {
                                let old = key(self.state.as_ref().unwrap_or(&Value::Null));
                                let new = key(&next);
                                if let Some(equal) = self.session_state_render_compare {
                                    !equal(old, new)
                                } else if self.ordered_render_key {
                                    !Self::same_render_key(old, new)
                                } else {
                                    old != new
                                }
                            });
                            self.state = Some(next);
                        }
                        "entries" => {
                            let start = (update.at("start").as_u64().unwrap_or(0) as usize)
                                .min(self.entries.len());
                            let end = (start + update.at("removed").as_u64().unwrap_or(0) as usize)
                                .min(self.entries.len());
                            let added = self.take_projected_entries(update);
                            // Tool-filtered Desktop sessions replace an
                            // unrelated tool update with null at the same
                            // index. Keep row-derived caches and the mounted
                            // entries revision when that slot is already null.
                            // The input epoch and render callback still run.
                            let same_discarded_slot = self.project_session_entries.is_some()
                                && end == start + 1
                                && matches!(added.as_slice(), [Value::Null])
                                && self.entries[start].is_null();
                            if !same_discarded_slot && (start != end || !added.is_empty()) {
                                // For opted-in projections a null tail changes no
                                // meaningful row, index or boundary. Still install
                                // it so subsequent splices address the real window.
                                let inert_tail = self.ignores_projected_null_tail
                                    && self.project_session_entries.is_some()
                                    && end == self.entries.len()
                                    && self.entries[start..end].iter().all(Value::is_null)
                                    && added.iter().all(Value::is_null);
                                if start == 0 && end == self.entries.len() {
                                    // The whole old projection is gone. Park the caller's
                                    // new buffer, not the previous session high-water mark.
                                    self.entries = added;
                                } else {
                                    let old_len = self.entries.len();
                                    self.entries.splice(start..end, added);
                                    // A series of small deletions can pin the old window
                                    // just like one large deletion. Measure slack against
                                    // capacity and leave room for a new tail.
                                    let len = self.entries.len();
                                    if len < old_len && len <= self.entries.capacity() / 4 {
                                        self.entries.shrink_to(len * 2);
                                    }
                                }
                                if !inert_tail {
                                    self.mounted_entries_epoch = self.session_event_epoch;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if redraw {
                    self.render_all(extension);
                }
            }
            "render" => {
                self.route_context(kind, &message)?;
                // Capture the admitted context before a callback can switch
                // the active window while closing the previous session.
                let context = Arc::clone(self.current_context.as_ref().expect("routed context"));
                let session = take_text(&mut message, "session_dir");
                let surface = Surface::parse(message.str("surface"))
                    .ok_or_else(|| anyhow!("unknown surface"))?;
                let changed_session = self.change_session(extension, session);
                let content = if surface == Surface::Content
                    || surface == Surface::Preview && message.get("content").is_some()
                {
                    Some(Content::take_from(&mut message)?)
                } else {
                    None
                };
                let argument = take_text(&mut message, "argument");
                let view = message.str("view");
                let hidden = surface == Surface::Panel && message.bool("hidden");
                let route = match self.routes.get_mut(view) {
                    Some(route) if route.context != context => {
                        self.move_view(extension, view, context);
                        self.routes.get_mut(view).expect("moved route")
                    }
                    Some(route) => route,
                    None => {
                        let route = self.index_view(view);
                        route.context = context;
                        route
                    }
                };
                let previous = route.surface.replace(surface);
                let changed_argument = route.argument.as_deref() != argument.as_ref();
                if changed_argument {
                    route.argument = argument.map(Arc::new);
                }
                route.hidden = hidden;
                match (route.content.as_mut().and_then(Arc::get_mut), content) {
                    (Some(slot), Some(next)) => *slot = next,
                    (_, next) => route.content = next.map(Arc::new),
                }
                if previous.is_some_and(|old| old != surface || changed_argument) {
                    // A reused ID is not evidence that its new route has shown a root.
                    route.publication = Publication::default();
                }
                #[cfg(feature = "http-api")]
                if hidden {
                    // The view survives for later reuse, but is no longer
                    // a deferred-read subscriber or redraw recipient.
                    self.http_reads.get_mut().retire_view(view);
                }
                if changed_session {
                    self.render_all_from(extension, Some(view));
                } else if !hidden {
                    self.render_view(extension, view);
                }
            }
            "close" => {
                let view = message.str("view");
                self.route_view(kind, view)?;
                self.close_callback(extension, view);
                if let Some(route) = self.routes.remove(view) {
                    self.forget_visual_view(&route.context, view);
                }
            }
            "event" => {
                self.route_context(kind, &message)?;
                self.active_document = message
                    .get_mut("document")
                    .map(Value::take)
                    .filter(|document| !document.is_null());
                let event = take_text(&mut message, "event").unwrap_or_default();
                if matches!(event.as_str(), "session_opened" | "run_settled") {
                    self.session_event_epoch = self.session_event_epoch.wrapping_add(1);
                }
                if event == "session_opened" {
                    let session = take_text(&mut message, "session_dir");
                    self.change_session(extension, session);
                }
                extension.event(self, &event);
                self.render_all(extension);
            }
            "action" => {
                let view = take_text(&mut message, "view").unwrap_or_default();
                self.route_view(kind, &view)?;
                self.callback = Some(Callback::Action {
                    view: self.view_address(&view),
                    visual_write: false,
                });
                if let Some(route) = self.routes.get_mut(view.as_str()) {
                    route.sequence = message.at("sequence").as_u64().unwrap_or(0);
                }
                let result = guard(|| {
                    extension.action(self, &view, message.str("action"), message.at("value"))
                });
                // All callback borrows have ended. Don't retain its input through sibling renders.
                drop(message);
                if let Err(error) = result {
                    if self.surface(&view) != Some(Surface::Badge) {
                        self.failed(&view, &error);
                    }
                    self.callback = None;
                    return Ok(());
                }
                // A presentation edit is rendered once its authoritative
                // window acknowledgement arrives, not with stale values here.
                if !matches!(
                    &self.callback,
                    Some(Callback::Action {
                        visual_write: true,
                        ..
                    })
                ) {
                    self.render_all_from(extension, Some(&view));
                }
                self.callback = None;
            }
            _ => {}
        }
        self.prune_sessions();
        Ok(())
    }

    // Both rehost and render can move a live ID. Close the old session's
    // reader while its original surface, argument and content are still bound.
    fn move_view(&mut self, extension: &mut dyn Extension, view: &str, context: Arc<str>) {
        if self.view_session(view) != self.contexts[&context].session.as_deref() {
            self.activate_view_context(view);
            self.close_callback(extension, view);
            if let Some(route) = self.routes.get_mut(view) {
                route.publication = Publication::default();
            }
            // A hidden view won't activate its destination through render_view.
            self.activate_context(&context);
        }
        // Publish the route before pruning writes: that may dispatch the next one.
        if let Some(route) = self.routes.get_mut(view)
            && route.context != context
        {
            let old = std::mem::replace(&mut route.context, context);
            self.forget_visual_view(&old, view);
        }
    }

    fn close_callback(&mut self, extension: &mut dyn Extension, view: &str) {
        #[cfg(feature = "http-api")]
        self.http_reads.get_mut().retire_view(view);
        let addressed = Callback::Addressed(self.view_address(view));
        self.with_callback(Some(addressed), |host| {
            if let Err(error) = guard(|| {
                extension.closed(host, view);
                Ok(())
            }) {
                eprintln!("extension closed: {error}");
            }
        });
    }
}

// The dispatcher, not the transport loop, owns the negotiated error policy.
#[derive(Debug)]
struct InputFailure {
    fatal: bool,
    error: anyhow::Error,
}

impl std::fmt::Display for InputFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.error, f)
    }
}

// Owned counterpart of opt_str, after routing and validation. Empty strings
// are present; missing, null and other JSON types are not.
fn take_text(message: &mut Value, key: &str) -> Option<String> {
    match message.get_mut(key) {
        Some(Value::String(text)) => Some(std::mem::take(text)),
        _ => None,
    }
}

/// The SDK owns incoming messages; invalid or absent entry arrays have always
/// meant an empty projection, without tightening the protocol's input rules.
fn take_entries(message: &mut Value) -> Vec<Value> {
    match message.get_mut("entries").map(Value::take) {
        Some(Value::Array(entries)) => entries,
        _ => Vec::new(),
    }
}

/// Runs the protocol loop until the client closes stdin.
pub fn run<E: Extension + Default>(extension: E) {
    let mut extension = instances::Instances::new(extension);
    let inbox = inbox::start();
    let mut host = Host {
        project_session_state: E::project_session_state(),
        project_session_entries: E::project_session_entries(),
        ignores_projected_null_tail: E::ignores_projected_null_tail(),
        session_state_render_key: E::session_state_render_key(),
        session_state_render_compare: E::session_state_render_compare(),
        ordered_render_key: E::ordered_render_key(),
        #[cfg(feature = "http-api")]
        deferred_http: true,
        ..Host::default()
    };
    let poll_during_input = E::poll_during_input();
    let mut poll_deadline: Option<Instant> = None;
    loop {
        #[cfg(feature = "http-api")]
        if host.http_reads.get_mut().pending()
            && let Some((waiters, unscoped)) = host.tick_http_reads()
        {
            host.render_ready(&mut extension, waiters, unscoped);
        }
        let mut poll = host.poll(&extension);
        #[cfg(feature = "http-api")]
        let poll_during_input = if host.http_reads.get_mut().pending() {
            poll = Some(poll.map_or(background_http::HTTP_POLL, |wait| {
                wait.min(background_http::HTTP_POLL)
            }));
            true
        } else {
            poll_during_input
        };
        if poll_during_input {
            let now = Instant::now();
            poll_deadline = poll
                .and_then(|timeout| now.checked_add(timeout))
                .map(|candidate| {
                    poll_deadline.map_or(candidate, |deadline| deadline.min(candidate))
                });
            if let Some(deadline) = poll_deadline {
                poll = Some(deadline.saturating_duration_since(now));
            }
        }
        // Once a poll is due, service it before the next input, then allow
        // queued input (or EOF) through even if another immediate tick is due.
        let serviced = poll == Some(Duration::ZERO) && poll_during_input;
        if serviced {
            poll_deadline = None;
            host.render_poll_ready(&mut extension);
        }
        #[cfg(feature = "http-api")]
        let received = host.http_reads.get_mut().receive(&inbox, poll);
        #[cfg(not(feature = "http-api"))]
        let received = inbox::receive(&inbox, poll);
        let mut incoming = match received {
            Ok(message) => message,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !serviced {
                    poll_deadline = None;
                    host.render_poll_ready(&mut extension);
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        // Keep its permit through handling and prune, including synchronous HTTP.
        if let Err(error) = host.handle(&mut extension, incoming.take()) {
            eprintln!("extension: {error}");
            if error.fatal {
                std::process::exit(1);
            }
        }
        extension.prune(&host);
    }
}

/// Turns an error or a panic of extension code into a message for the user.
fn guard(call: impl FnOnce() -> Result) -> std::result::Result<(), String> {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(Ok(())) => Ok(()),
        #[cfg(feature = "http-api")]
        Ok(Err(error)) if error.is::<background_http::HttpPending>() => Ok(()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(panic) => Err(panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| text.to_string()))
            .unwrap_or_else(|| "внутренняя ошибка расширения".to_owned())),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod payload_tests;
