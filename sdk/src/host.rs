use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{anyhow, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::ui::{self, Node as _};
use crate::{Extension, Result, Surface, ValueExt};

/// HTTP status with the server's existing user-facing error message.
#[derive(Debug)]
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

mod documents;
mod inbox;
mod instances;
mod scopes;
mod views;
mod visual_preferences;
use scopes::{Scope, SessionContext};
use views::{Fill, Shown};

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

/// Состояние, которое клиент присылает процессу, и способы ему ответить.
pub struct Host {
    pub server: Option<Server>,
    pub features: HashSet<String>,
    pub workspace: Option<String>,
    /// Сессия активного чата.
    pub session: Option<String>,
    /// Последнее состояние сессии (`session_snapshot`/`session_update`).
    pub state: Option<Value>,
    /// Новый чат открыт, его снимок ещё не пришёл: значки ждут, а не мигают пустыми.
    pub awaiting_snapshot: bool,
    pub entries: Vec<Value>,
    session_event_epoch: u64,
    session_snapshot_epoch: u64,
    pub active_document: Option<Value>,
    pub command_error: Option<String>,
    views: BTreeMap<String, (Surface, Option<String>)>,
    shown: HashMap<String, Shown>,
    content: HashMap<String, Content>,
    sequences: HashMap<String, u64>,
    pending: Vec<(String, String, Value)>,
    counter: u64,
    agent: ureq::Agent,
    current_context: Option<String>,
    current_view: Option<String>,
    empty_preferences: crate::Preferences,
    visual_action: bool,
    contexts: HashMap<String, Scope>,
    sessions: HashMap<Option<String>, SessionContext>,
    view_contexts: HashMap<String, String>,
    #[cfg(test)]
    sent: std::cell::RefCell<Vec<Value>>,
}

impl Default for Host {
    fn default() -> Self {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .into();
        Self {
            server: None,
            features: HashSet::new(),
            workspace: None,
            session: None,
            state: None,
            awaiting_snapshot: false,
            entries: Vec::new(),
            session_event_epoch: 0,
            session_snapshot_epoch: 0,
            active_document: None,
            command_error: None,
            views: BTreeMap::new(),
            shown: HashMap::new(),
            content: HashMap::new(),
            sequences: HashMap::new(),
            pending: Vec::new(),
            counter: 0,
            agent,
            current_context: None,
            current_view: None,
            empty_preferences: crate::Preferences::default(),
            visual_action: false,
            contexts: HashMap::new(),
            sessions: HashMap::new(),
            view_contexts: HashMap::new(),
            #[cfg(test)]
            sent: Default::default(),
        }
    }
}

impl Host {
    /// Preview processes are entirely demand-driven, even if a package has a
    /// production refresh timer. Closing the last view also disables polling.
    fn poll(&self, extension: &dyn Extension) -> Option<Duration> {
        // Isolated trees may contain ordinary Content surfaces. Their Hello
        // has no server, so children cannot start production refresh timers.
        self.server.as_ref()?;
        self.views
            .values()
            .any(|(surface, _)| *surface != Surface::Preview)
            .then(|| extension.poll())
            .flatten()
    }

    fn render_poll_ready<E: Extension + Default>(
        &mut self,
        extension: &mut instances::Instances<E>,
    ) {
        let mut readiness = HashMap::new();
        let views = self
            .views
            .iter()
            .filter(|(view, (surface, _))| {
                if *surface == Surface::Preview {
                    return false;
                }
                let session = self.view_session_key(view);
                *readiness
                    .entry(session)
                    .or_insert_with(|| extension.session_poll_ready(session))
            })
            .map(|(view, _)| view.clone())
            .collect();
        self.render_view_ids(extension, views, None);
    }

    pub fn send(&self, message: Value) {
        self.send_ref(&message);
    }

    fn send_ref(&self, message: &impl Serialize) {
        #[cfg(test)]
        {
            let sent = serde_json::to_value(message).expect("serializing a wire message");
            self.sent.borrow_mut().push(sent);
        }
        #[cfg(not(test))]
        {
            use std::io::Write as _;
            let mut out = std::io::stdout().lock();
            if serde_json::to_writer(&mut out, message).is_ok() {
                let _ = out.write_all(b"\n");
            }
            let _ = out.flush();
        }
    }

    /// GET к API сервера для активной сессии.
    pub fn api(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.request(path, query, None, self.session.as_deref(), None)
    }

    /// Captures a GET for this session so blocking HTTP can run off the input loop.
    /// The caller owns admission and decides whether its response is still current.
    pub fn prepare_get(
        &self,
        path: &'static str,
    ) -> Result<impl FnOnce() -> Result<Value> + Send + 'static> {
        let server = self
            .server
            .clone()
            .ok_or_else(|| anyhow!("сервер ещё не подключён"))?;
        let agent = self.agent.clone();
        let session = self.session.clone();
        Ok(move || {
            let text = Self::call_with(&agent, &server, path, &[], None, session.as_deref(), None)?;
            Ok(serde_json::from_str(&text)?)
        })
    }

    /// GET для выбранной сессии (`None` — без `session_dir`).
    pub fn api_for(
        &self,
        path: &str,
        query: &[(&str, &str)],
        session: Option<&str>,
    ) -> Result<Value> {
        self.request(path, query, None, session, None)
    }

    /// Полная структурированная история активной сессии, без UI-проекции.
    pub fn conversation(&self) -> Result<crate::ConversationView> {
        self.conversation_for(self.session.as_deref())
    }

    /// Read-only history of an explicitly selected session; never activates it.
    pub fn conversation_for(&self, session: Option<&str>) -> Result<crate::ConversationView> {
        crate::ConversationView::from_value(self.api_for("/conversation", &[], session)?)
    }

    /// Latest accepted exact-name tool state, including history outside the
    /// client's resident window. Only a successful `tool:null` means absence;
    /// HTTP 409 remains an [`ApiError`] while the server cache is not ready.
    pub fn latest_tool_state(&self, name: &str) -> Result<Option<Value>> {
        if !self.has_feature("session.tool_state.v1") {
            bail!("клиент не поддерживает session.tool_state.v1");
        }
        if self.session.as_deref().is_none_or(str::is_empty) {
            bail!("активная сессия не выбрана");
        }
        if name.is_empty() {
            bail!("имя инструмента не задано");
        }
        let mut response = self.api("/history/tool-state", &[("name", name)])?;
        if response.opt_str("revision").is_none_or(str::is_empty) {
            bail!("tool-state: отсутствует revision");
        }
        let tool = response
            .get_mut("tool")
            .map(Value::take)
            .ok_or_else(|| anyhow!("tool-state: отсутствует tool"))?;
        if tool.is_null() {
            return Ok(None);
        }
        if !tool.is_object()
            || tool.opt_str("call_id").is_none_or(str::is_empty)
            || tool.opt_str("name") != Some(name)
            || tool.opt_str("status").is_none()
            || tool.get("args").is_none()
            || tool.get("effective_args").is_none()
        {
            bail!("tool-state: неверный ответ для инструмента {name}");
        }
        Ok(Some(tool))
    }

    /// Monotonic input counters, independent of redraws and surface opens.
    /// A failed read can retry after a new snapshot/metadata update; a
    /// successful compact projection can distinguish a new full baseline.
    pub fn session_event_epoch(&self) -> u64 {
        self.session_event_epoch
    }

    pub fn session_snapshot_epoch(&self) -> u64 {
        self.session_snapshot_epoch
    }

    /// POST с JSON-телом для активной сессии.
    pub fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.request(path, &[], Some(body), self.session.as_deref(), None)
    }

    /// POST для долгих операций (например, git-хуков) со своим пределом вместо 15 с.
    pub fn post_with_timeout(&self, path: &str, body: Value, timeout: Duration) -> Result<Value> {
        self.request(
            path,
            &[],
            Some(body),
            self.session.as_deref(),
            Some(timeout),
        )
    }

    /// Ответ сервера как текст.
    pub fn api_text(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        self.call(path, query, None, self.session.as_deref(), None)
    }

    fn request(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
        session: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let text = self.call(path, query, body, session, timeout)?;
        Ok(serde_json::from_str(&text)?)
    }

    fn call(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
        session: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let server = self
            .server
            .as_ref()
            .ok_or_else(|| anyhow!("сервер ещё не подключён"))?;
        Self::call_with(&self.agent, server, path, query, body, session, timeout)
    }

    fn call_with(
        agent: &ureq::Agent,
        server: &Server,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
        session: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let mut url = server.origin.clone() + path;
        let pairs: Vec<(&str, &str)> = query
            .iter()
            .copied()
            .chain(session.map(|session| ("session_dir", session)))
            .collect();
        for (index, (key, value)) in pairs.iter().enumerate() {
            url.push(if index == 0 { '?' } else { '&' });
            url.push_str(&encode(key));
            url.push('=');
            url.push_str(&encode(value));
        }
        let authorization = format!("Bearer {}", server.token);
        let timeout = Some(timeout.unwrap_or(Duration::from_secs(15)));
        let mut response = match body {
            Some(body) => agent
                .post(&url)
                .config()
                .timeout_global(timeout)
                .build()
                .header("Authorization", &authorization)
                .header("Content-Type", "application/json")
                .send(body.to_string())?,
            None => agent
                .get(&url)
                .config()
                .timeout_global(timeout)
                .build()
                .header("Authorization", &authorization)
                .call()?,
        };
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string()?;
        if status >= 400 {
            // Сервер объясняет отказ как {"error": "..."}; показываем его, а не код ответа.
            let reason = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| value.opt_str("error").map(str::to_owned));
            return Err(ApiError {
                status,
                message: reason.unwrap_or_else(|| format!("HTTP {status}")),
            }
            .into());
        }
        Ok(text)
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
        mut lines: Vec<String>,
        face: Option<Value>,
        hidden: bool,
    ) {
        lines.extend(self.command_error.clone());
        lines.extend(self.visual_preferences_error().map(str::to_owned));
        let lines = lines.into_iter().map(Value::String).collect();
        let face = face.unwrap_or_else(|| json!({"type": "icon", "tone": "muted"}));
        self.send(
            json!({"type": "badge", "view": view, "session_dir": self.session, "hidden": hidden,
                         "title": title})
            .with("lines", Value::Array(lines))
            .with("face", face),
        );
    }

    pub fn show(&mut self, view: &str, root: Value) {
        self.show_with_keys(view, root, json!({}));
    }

    /// Set a document's visible caption without changing its stable argument.
    pub fn show_with_title(&mut self, view: &str, root: Value, title: &str) {
        self.show_root(view, Shown::Owned(root), Some(title), None);
    }

    pub fn show_with_keys(&mut self, view: &str, root: Value, keys: Value) {
        self.show_root(view, Shown::Owned(root), None, Some(keys));
    }

    /// Show one immutable root shared with a render cache or another view.
    pub fn show_shared_root(&mut self, view: &str, root: Arc<Value>) {
        self.show_root(view, Shown::Shared(root), None, Some(json!({})));
    }

    /// Show an immutable column backed by the widgets of a render cache.
    pub fn show_shared_column(&mut self, view: &str, root: ui::SharedColumn) {
        self.show_root(view, Shown::Column(root), None, Some(json!({})));
    }

    /// Show a fill view without copying its immutable children from a cache.
    pub fn show_shared_fill(&mut self, view: &str, children: Vec<Arc<Value>>) {
        self.show_root(
            view,
            Shown::Fill(Fill::new(children)),
            None,
            Some(json!({})),
        );
    }

    /// Вид уже показан с открытия поверхности; новая поверхность — повод перечитать данные.
    pub fn is_shown(&self, view: &str) -> bool {
        self.shown.contains_key(view)
    }

    /// Source belonging to this content view. Never inferred from a document argument.
    pub fn content(&self, view: &str) -> Option<&Content> {
        self.content.get(view)
    }

    pub fn surface(&self, view: &str) -> Option<Surface> {
        self.views.get(view).map(|(surface, _)| *surface)
    }

    pub fn argument(&self, view: &str) -> Option<&str> {
        self.views.get(view)?.1.as_deref()
    }

    fn sequence(&self, view: &str) -> u64 {
        self.sequences.get(view).copied().unwrap_or(0)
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

    pub fn open_document(&self, argument: &str, preview: bool, focus: bool) {
        self.send(json!({"type": "open_document", "context": self.current_context, "view": self.current_view, "argument": argument, "preview": preview, "focus": focus}));
    }

    /// A single selection replaces the shared preview tab; double click or
    /// Enter (`open`) retains the document and moves focus into it.
    pub fn browse_document(&self, argument: &str, event: &str) {
        self.open_document(argument, event != "open", event == "open");
    }

    pub fn close_popup(&self) {
        self.send(json!({"type": "close_popup", "context": self.current_context}));
    }

    /// Фокус на контрол поверхности `view` (`None` — на саму поверхность).
    pub fn focus(&self, view: &str, control: Option<&str>) {
        self.send(json!({"type": "focus", "view": view, "control": control}));
    }

    pub fn clipboard(&self, text: &str) {
        self.send(json!({"type": "clipboard", "text": text}));
    }

    /// Меняет настройку сессии (`session.settings.v1`); ответ придёт как `command_result`.
    pub fn set_session(&mut self, kind: &str, value: Value) -> Result {
        if !self.has_feature("session.settings.v1") {
            bail!("The client does not support session.settings.v1");
        }
        let Some(session) = self.session.clone() else {
            return Ok(());
        };
        inbox::settings_budget(
            std::iter::once(self.pending.as_slice())
                .chain(self.sessions.values().map(SessionContext::pending)),
            kind,
            &value,
        )?;
        self.counter += 1;
        let id = format!("setting-{}", self.counter);
        self.pending
            .push((id.clone(), kind.to_owned(), value.clone()));
        self.command_error = None;
        self.send(
            json!({"type": "set_session", "context": self.current_context, "view": self.current_view, "id": id, "session_dir": session,
                         "setting": {"id": kind, "value": value}}),
        );
        Ok(())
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

    /// Настройки-select из конфигурации сессии.
    pub fn session_settings(&self) -> Vec<&Value> {
        self.select_settings().map(|(setting, _)| setting).collect()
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

    fn failed(&mut self, view: &str, error: &str) {
        if self.surface(view) == Some(Surface::Content) {
            self.send(json!({"type":"content_error", "session_dir":self.session,
                "view":view, "error":error, "sequence":self.sequence(view),"source_revision":self.content(view).and_then(|content| content.source_revision)}));
            return;
        }
        // Прежний вид остаётся под ошибкой, его элементы работают дальше.
        let notice = ui::row(vec![
            ui::text(error).with("tone", "danger"),
            ui::button("Повторить", "refresh").with("icon", "refresh-cw"),
        ]);
        self.send_failure(view, &notice);
    }

    /// Render only the requested surface. A retained heavy document must
    /// never delay opening an unrelated panel or picker.
    fn render_view(&mut self, extension: &mut dyn Extension, view: &str) {
        let Some((surface, argument)) = self.views.get(view).cloned() else {
            return;
        };
        if let Some(context) = self.view_contexts.get(view).cloned() {
            self.activate_context(&context);
        }
        if surface == Surface::Badge && self.awaiting_snapshot {
            return;
        }
        let previous_view = self.current_view.replace(view.into());
        if let Err(error) = guard(|| extension.render(self, view, surface, argument.as_deref())) {
            if surface == Surface::Badge {
                self.badge(view, "Ошибка расширения", vec![error], None);
            } else {
                self.failed(view, &error);
            }
        }
        if surface != Surface::Badge
            && let Some(error) = self.visual_preferences_error().map(str::to_owned)
        {
            self.failed(view, &error);
        }
        self.current_view = previous_view;
    }

    fn render_all(&mut self, extension: &mut dyn Extension) {
        self.render_all_from(extension, None);
    }

    /// An action changes shared data, so other retained views still
    /// refresh, after the surface the user is currently interacting with.
    fn render_all_from(&mut self, extension: &mut dyn Extension, first: Option<&str>) {
        self.render_matching_views(extension, first, |host, view| {
            host.view_session(view) == host.session.as_deref()
        });
    }

    fn change_session(&mut self, extension: &mut dyn Extension, session: Option<String>) -> bool {
        if session == self.session {
            return false;
        }
        let closing: Vec<_> = self
            .view_contexts
            .iter()
            .filter(|(_, context)| Some(*context) == self.current_context.as_ref())
            .map(|(view, _)| view.clone())
            .collect();
        for view in closing {
            self.close_callback(extension, &view);
        }
        let fresh = self.activate_session(session);
        if let Some(context) = self
            .current_context
            .as_ref()
            .and_then(|id| self.contexts.get_mut(id))
        {
            context.session = self.session.clone();
        }
        self.shown
            .retain(|view, _| self.view_contexts.get(view) != self.current_context.as_ref());
        if fresh {
            extension.session_changed(self);
        }
        true
    }

    fn handle(&mut self, extension: &mut dyn Extension, mut message: Value) -> Result {
        self.route_message(&message)?;
        match message.str("type") {
            "context" => {
                let visual_changed = self.update_visual_context(&mut message)?;
                let context = message.str("context").to_owned();
                let session = message.opt_str("session_dir").map(str::to_owned);
                self.change_session(extension, session);
                self.workspace = message.opt_str("workspace").map(str::to_owned);
                if let Some(scope) = self.contexts.get_mut(&context) {
                    scope.workspace = self.workspace.clone();
                }
                if visual_changed {
                    self.render_visual_context(extension, &context, None);
                }
            }
            "rehost" => {
                let view = message.str("view");
                let context = message.str("context");
                if !self.views.contains_key(view) || !self.contexts.contains_key(context) {
                    bail!("rehost requires a live view and context");
                }
                let changed_session = self.view_session(view)
                    != self
                        .contexts
                        .get(context)
                        .and_then(|scope| scope.session.as_deref());
                if changed_session {
                    if let Some(old) = self.view_contexts.get(view).cloned() {
                        self.activate_context(&old);
                    }
                    self.close_callback(extension, view);
                }
                if let Some(old) = self.view_contexts.insert(view.into(), context.into()) {
                    if old != context {
                        self.forget_visual_view(&old, view);
                    }
                }
                self.render_view(extension, view);
            }
            "close_context" => {
                self.close_context(message.str("context"));
            }
            "hello" => {
                if message.at("protocol").as_u64() != Some(4) {
                    bail!("This extension requires protocol 4");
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
                self.workspace = message.opt_str("workspace").map(str::to_owned);
            }
            "visual_preferences_result" => {
                self.visual_preferences_result(extension, message)?;
            }
            "command_result" => {
                let id = message.str("id");
                self.acknowledge(message.opt_str("session_dir"), id);
                if message.opt_str("session_dir") != self.session.as_deref() {
                    return Ok(());
                }
                self.command_error = message.opt_str("error").map(str::to_owned);
                if let Some(config) = message.get_mut("config").filter(|config| !config.is_null()) {
                    let state = self.state.get_or_insert_with(|| json!({}));
                    state["config"] = config.take();
                }
                self.render_all(extension);
            }
            "session_snapshot" => {
                self.session_event_epoch = self.session_event_epoch.wrapping_add(1);
                self.session_snapshot_epoch = self.session_snapshot_epoch.wrapping_add(1);
                self.change_session(extension, message.opt_str("session_dir").map(str::to_owned));
                self.awaiting_snapshot = false;
                self.state = Some(
                    message
                        .get_mut("state")
                        .map(Value::take)
                        .unwrap_or_default(),
                );
                self.entries = take_entries(&mut message);
                self.render_all(extension);
            }
            "session_update" => {
                if message.opt_str("session_dir") != self.session.as_deref() {
                    return Ok(());
                }
                self.session_event_epoch = self.session_event_epoch.wrapping_add(1);
                if let Some(update) = message.get_mut("update") {
                    match update.str("type") {
                        "state" => {
                            self.state =
                                Some(update.get_mut("state").map(Value::take).unwrap_or_default());
                        }
                        "entries" => {
                            let start = (update.at("start").as_u64().unwrap_or(0) as usize)
                                .min(self.entries.len());
                            let end = (start + update.at("removed").as_u64().unwrap_or(0) as usize)
                                .min(self.entries.len());
                            self.entries.splice(start..end, take_entries(update));
                        }
                        _ => {}
                    }
                }
                self.render_all(extension);
            }
            "render" => {
                let session = message.opt_str("session_dir").map(str::to_owned);
                let surface = Surface::parse(message.str("surface"))
                    .ok_or_else(|| anyhow!("unknown surface"))?;
                let argument = message.opt_str("argument").map(str::to_owned);
                let changed_session = self.change_session(extension, session);
                let content = if surface == Surface::Content
                    || surface == Surface::Preview && message.get("content").is_some()
                {
                    Some(Content::take_from(&mut message)?)
                } else {
                    None
                };
                let view = message.str("view");
                if let Some(content) = content {
                    self.content.insert(view.to_owned(), content);
                } else {
                    self.content.remove(view);
                }
                self.views.insert(view.to_owned(), (surface, argument));
                if let Some(old) = self
                    .view_contexts
                    .insert(view.to_owned(), message.str("context").to_owned())
                    && old != message.str("context")
                {
                    self.forget_visual_view(&old, view);
                }
                if changed_session {
                    self.render_all_from(extension, Some(view));
                } else {
                    self.render_view(extension, view);
                }
            }
            "close" => {
                let view = message.str("view");
                self.close_callback(extension, view);
                self.views.remove(view);
                self.content.remove(view);
                self.shown.remove(view);
                self.sequences.remove(view);
                if let Some(context) = self.view_contexts.remove(view) {
                    self.forget_visual_view(&context, view);
                }
                self.prune_sessions();
            }
            "event" => {
                self.active_document =
                    Some(message.at("document").clone()).filter(|document| !document.is_null());
                let event = message.str("event");
                if matches!(event, "session_opened" | "run_settled") {
                    self.session_event_epoch = self.session_event_epoch.wrapping_add(1);
                }
                if event == "session_opened" {
                    let session = message.opt_str("session_dir").map(str::to_owned);
                    self.change_session(extension, session);
                }
                extension.event(self, event);
                self.render_all(extension);
            }
            "action" => {
                let view = message.str("view").to_owned();
                self.current_view = Some(view.clone());
                self.visual_action = false;
                self.sequences
                    .insert(view.clone(), message.at("sequence").as_u64().unwrap_or(0));
                let value = message.at("value");
                if let Err(error) =
                    guard(|| extension.action(self, &view, message.str("action"), value))
                {
                    if self.surface(&view) != Some(Surface::Badge) {
                        self.failed(&view, &error);
                    }
                    self.current_view = None;
                    return Ok(());
                }
                // A presentation edit is rendered once its authoritative
                // window acknowledgement arrives, not with stale values here.
                if !std::mem::take(&mut self.visual_action) {
                    self.render_all_from(extension, Some(&view));
                }
                self.current_view = None;
            }
            _ => {}
        }
        self.prune_sessions();
        Ok(())
    }

    fn close_callback(&mut self, extension: &mut dyn Extension, view: &str) {
        let previous = self.current_view.replace(view.into());
        if let Err(error) = guard(|| {
            extension.closed(self, view);
            Ok(())
        }) {
            eprintln!("extension closed: {error}");
        }
        self.current_view = previous;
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
pub fn run(extension: impl Extension + Default) {
    let mut extension = instances::Instances::new(extension);
    let inbox = inbox::start();
    let mut host = Host::default();
    loop {
        let poll = host.poll(&extension);
        let mut incoming = match poll {
            Some(timeout) => match inbox.recv_timeout(timeout) {
                Ok(message) => message,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    host.render_poll_ready(&mut extension);
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            },
            None => match inbox.recv() {
                Ok(message) => message,
                Err(_) => return,
            },
        };
        // Keep its permit through handling and prune, including synchronous HTTP.
        let message = incoming.take();
        let hello = message.str("type") == "hello";
        if let Err(error) = host.handle(&mut extension, message) {
            if hello {
                eprintln!("extension: {error}");
                std::process::exit(1);
            }
            eprintln!("extension: {error}");
        }
        extension.prune(&host);
    }
}

/// Turns an error or a panic of extension code into a message for the user.
fn guard(call: impl FnOnce() -> Result) -> std::result::Result<(), String> {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(panic) => Err(panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| text.to_string()))
            .unwrap_or_else(|| "внутренняя ошибка расширения".to_owned())),
    }
}

fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod payload_tests;
