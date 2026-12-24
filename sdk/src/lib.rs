//! SDK процессных расширений Proteus.
//!
//! Расширение — отдельная программа: клиент пишет ей JSON-строки в stdin и
//! читает ответы из stdout (см. PROTOCOL.md). [`run`] ведёт этот цикл,
//! [`Host`] хранит состояние сессии и отправляет сообщения, [`ui`] строит
//! виджеты. Возможность Cargo `http-api` (включена по умолчанию) добавляет
//! HTTP-методы и `Analytics` для страниц, которые читают API сервера.

#[cfg(feature = "http-api")]
mod analytics;
mod clock;
mod conversation;
mod format;
mod host;
mod preferences;
pub mod ui;
mod value;
mod widget_primitives;

#[cfg(feature = "http-api")]
pub use analytics::Analytics;
pub use anyhow::{Context as _, Error, anyhow, bail};
pub use clock::{LocalTime, local, local_time, local_timestamp_millis, utc};
pub use conversation::ConversationView;
pub use format::{exact, file_icon, file_name_icon, file_suffix_icon, tokens};
#[cfg(feature = "http-api")]
pub use host::background_http::{HTTP_POLL, HttpPending, PendingHttp};
pub use host::{ApiError, Content, Host, Server, ViewReaders, run};
pub use preferences::Preferences;
pub use serde_json::{Map, Value, json};
pub use value::ValueExt;

pub type Result<T = ()> = anyhow::Result<T>;

/// Где показан вид расширения.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Page,
    Panel,
    Document,
    Badge,
    Popup,
    Content,
    /// Explicit, synthetic demonstration without an active session or server.
    Preview,
}

impl Surface {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "page" => Self::Page,
            "panel" => Self::Panel,
            "document" => Self::Document,
            "badge" => Self::Badge,
            "popup" => Self::Popup,
            "content" => Self::Content,
            "preview" => Self::Preview,
            _ => return None,
        })
    }
}

/// Поведение расширения. Ошибка или паника в `render`/`action` не роняет
/// процесс: SDK показывает её поверх последнего удачного вида.
pub trait Extension {
    /// Как часто перерисовывать открытые виды без сообщений клиента.
    fn poll(&self) -> Option<std::time::Duration> {
        None
    }

    /// Keep the polling deadline when input arrives, for background work
    /// whose result should be published without waiting for input to go idle.
    fn poll_during_input() -> bool
    where
        Self: Sized,
    {
        false
    }

    /// Optionally narrow this worker's private copy of the session state before
    /// retaining it. Called for snapshots, state updates and acknowledged config
    /// replacements, even without a mounted view. Preserve all fields read by the
    /// extension, its SDK helpers, and its render key. This projection must be
    /// idempotent: a config replacement can revisit an already narrowed state.
    /// None retains the complete state, as before; other workers are unaffected.
    fn project_session_state() -> Option<fn(&mut Value)>
    where
        Self: Sized,
    {
        None
    }

    /// Optionally narrow this worker's private copy of newly received entries.
    /// Receives the whole snapshot or just the inserted rows of a splice, even
    /// without a mounted view. Keep the positions and order of all rows.
    /// None retains the complete entries. The wire protocol, other workers,
    /// and the client's history remain unchanged.
    fn project_session_entries() -> Option<fn(&mut [Value])>
    where
        Self: Sized,
    {
        None
    }

    /// With entry projection enabled, keep the derived-entry epoch for
    /// appending or removing only null rows at the tail. Opt in only if these
    /// rows cannot affect derived data. Positions, callbacks and the general
    /// input epoch are unchanged.
    fn ignores_projected_null_tail() -> bool
    where
        Self: Sized,
    {
        false
    }

    /// Optional borrowed key for rendering incremental session state updates.
    /// An unchanged key suppresses only the state-driven render; session
    /// snapshots, explicit renders, actions, and timer ticks are unchanged.
    fn session_state_render_key() -> Option<fn(&Value) -> &Value>
    where
        Self: Sized,
    {
        None
    }

    /// Optional equality for projected render keys. Use this when a view
    /// presents a coarser value while still retaining the accurate state.
    /// Only an incremental state-driven render can be suppressed.
    fn session_state_render_compare() -> Option<fn(&Value, &Value) -> bool>
    where
        Self: Sized,
    {
        None
    }

    /// Opt in when the view forwards opaque JSON and its field order matters.
    /// Other views use ordinary JSON equality, including for reordered objects.
    fn ordered_render_key() -> bool
    where
        Self: Sized,
    {
        false
    }

    /// Whether a timer tick should redraw, for example after background IO completes.
    fn poll_ready(&self) -> bool {
        true
    }

    /// Let detailed surfaces refresh shared data before badges on timer ticks.
    /// Explicit renders and action redraws keep their normal order.
    fn poll_badges_last() -> bool
    where
        Self: Sized,
    {
        false
    }

    fn render(
        &mut self,
        host: &mut Host,
        view: &str,
        surface: Surface,
        argument: Option<&str>,
    ) -> Result;

    fn action(&mut self, _host: &mut Host, _view: &str, _action: &str, _value: &Value) -> Result {
        Ok(())
    }

    /// Событие клиента (`session_opened`, `document_changed` …) до перерисовки.
    fn event(&mut self, _host: &mut Host, _event: &str) {}

    /// Активный чат переключился на другую сессию: сбросьте выбор старой.
    fn session_changed(&mut self, _host: &mut Host) {}

    /// One surface closed; metadata and source are still available during
    /// this callback. A same-session rehost skips it. A cross-session rehost
    /// calls it on the old instance before retiring that view's shown root.
    fn closed(&mut self, _host: &mut Host, _view: &str) {}
}
