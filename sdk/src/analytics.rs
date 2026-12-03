use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::Value;

use crate::{Host, ValueExt, ui, value::EncodedByteBudget};

// A process may inspect many saved turns. Freshness does not limit retention:
// all analytics paths/queries share these entry and encoded-payload budgets.
const ENTRIES: usize = 16;
const BYTES: usize = 8 * 1024 * 1024;
const SESSION_ROSTER: &str = "/sessions";
type Query = Box<[(Box<str>, Box<str>)]>;
type Key = (String, Option<String>, Query);

struct Cached {
    key: Key,
    fetched: Instant,
    value: Arc<Value>,
    bytes: usize,
}

/// Pages that read the server API for an active or a chosen saved session.
pub struct Analytics {
    /// Saved session picked in the page; `None` follows the active chat.
    pub chosen: Option<String>,
    /// How long a fetched answer stays fresh; `None` keeps it until refresh.
    pub ttl: Option<Duration>,
    cached: VecDeque<Cached>,
    bytes: usize,
    entry_limit: usize,
    byte_limit: usize,
}

impl Analytics {
    pub fn new(ttl: Option<Duration>) -> Self {
        Self {
            chosen: None,
            ttl,
            cached: VecDeque::new(),
            bytes: 0,
            entry_limit: ENTRIES,
            byte_limit: BYTES,
        }
    }

    pub fn selected_session(&self, host: &Host) -> Option<String> {
        self.session_for(host, false).map(str::to_owned)
    }

    fn session_for<'a>(&'a self, host: &'a Host, active: bool) -> Option<&'a str> {
        if active {
            host.session.as_deref()
        } else {
            self.chosen
                .as_deref()
                .filter(|chosen| !chosen.is_empty())
                .or(host.session.as_deref())
        }
    }

    /// Cached GET; `active` reads the active chat instead of the chosen session.
    pub fn fetch(
        &mut self,
        host: &Host,
        path: &str,
        query: &[(&str, &str)],
        active: bool,
    ) -> Result<Value> {
        self.fetch_shared(host, path, query, active)
            .map(Arc::unwrap_or_clone)
    }

    /// Read-only handle to a cached answer. The handle remains valid across
    /// later fetches or eviction; the cache still owns only its budgeted entries.
    pub fn fetch_shared(
        &mut self,
        host: &Host,
        path: &str,
        query: &[(&str, &str)],
        active: bool,
    ) -> Result<Arc<Value>> {
        let index = self.cache_index(path, self.session_for(host, active), query);
        if let Some(value) = index.and_then(|index| self.touch_cached(index)) {
            return Ok(value);
        }

        // The lookup may reorder or expire an entry, but never changes the
        // selected session. Own a key only when there is an answer to retain.
        let session = self.session_for(host, active);
        let value = host.api_for(path, query, session)?;
        let key = (
            path.to_owned(),
            session.map(str::to_owned),
            query
                .iter()
                .map(|&(name, value)| (name.into(), value.into()))
                .collect(),
        );
        Ok(self.remember(key, value))
    }

    fn cache_index(
        &self,
        path: &str,
        session: Option<&str>,
        query: &[(&str, &str)],
    ) -> Option<usize> {
        self.cached.iter().position(|entry| {
            let (key_path, key_session, key_query) = &entry.key;
            key_path.as_str() == path
                && key_session.as_deref() == session
                && key_query.len() == query.len()
                && key_query
                    .iter()
                    .zip(query)
                    .all(|((key, value), &(name, expected))| {
                        key.as_ref() == name && value.as_ref() == expected
                    })
        })
    }

    #[cfg(test)]
    fn cached_value(&mut self, key: &Key) -> Option<Arc<Value>> {
        let index = self.cached.iter().position(|entry| entry.key == *key)?;
        self.touch_cached(index)
    }

    fn touch_cached(&mut self, index: usize) -> Option<Arc<Value>> {
        let entry = self.cached.remove(index)?;
        if self.ttl.is_some_and(|ttl| entry.fetched.elapsed() >= ttl) {
            self.bytes -= entry.bytes;
            return None;
        }
        let value = Arc::clone(&entry.value);
        self.cached.push_back(entry);
        Some(value)
    }

    fn remember(&mut self, key: Key, value: Value) -> Arc<Value> {
        let value = Arc::new(value);
        let Some(bytes) = encoded_size(&key, &value, self.byte_limit) else {
            // Keep an oversized answer only in its active view, without an
            // extra cache copy or eviction of useful small answers.
            return value;
        };
        if self.entry_limit == 0 {
            return value;
        }
        while self.cached.len() >= self.entry_limit || bytes > self.byte_limit - self.bytes {
            let removed = self.cached.pop_front().expect("occupied cache budget");
            self.bytes -= removed.bytes;
        }
        self.bytes += bytes;
        self.cached.push_back(Cached {
            key,
            fetched: Instant::now(),
            value: Arc::clone(&value),
            bytes,
        });
        value
    }

    /// Drops cached answers of one path, e.g. after `run_settled`.
    pub fn forget(&mut self, path: &str) {
        self.retain_cached(|key| key.0 != path);
    }

    fn retain_cached(&mut self, retain: impl Fn(&Key) -> bool) {
        self.cached.retain(|entry| {
            if retain(&entry.key) {
                true
            } else {
                self.bytes -= entry.bytes;
                false
            }
        });
    }

    pub fn clear(&mut self) {
        self.cached.clear();
        self.bytes = 0;
    }

    /// Select of saved sessions; sends action `session`.
    pub fn session_picker(&mut self, host: &Host) -> Result<Value> {
        let index = self.cache_index(SESSION_ROSTER, None, &[]);
        let sessions = match index.and_then(|index| self.touch_cached(index)) {
            Some(sessions) => sessions,
            None => self.remember(
                (SESSION_ROSTER.to_owned(), None, Box::default()),
                host.api_for(SESSION_ROSTER, &[], None)?,
            ),
        };
        let selected = self
            .selected_session(host)
            .map(Value::from)
            .unwrap_or(Value::Null);
        Ok(session_select(
            sessions.as_array().map(Vec::as_slice).unwrap_or(&[]),
            &selected,
        ))
    }

    /// Handles `session` and `refresh`; returns true when the inspected session changed.
    pub fn action(&mut self, action: &str, value: &Value) -> bool {
        match action {
            "session" => {
                self.chosen = value.as_str().map(str::to_owned);
                if self.ttl.is_some() {
                    // Core's global roster does not change when the picker
                    // selects a different report. Keep only its existing TTL.
                    self.retain_cached(|(path, session, query)| {
                        path == SESSION_ROSTER && session.is_none() && query.is_empty()
                    });
                } else {
                    self.clear();
                }
                true
            }
            "refresh" => {
                self.clear();
                false
            }
            _ => false,
        }
    }
}

fn session_label(session: &Value) -> String {
    format!(
        "{} · {} сообщ.",
        session_preview(session),
        session.i64("message_count").unwrap_or(0)
    )
}

fn session_select(sessions: &[Value], selected: &Value) -> Value {
    let mut title = None;
    let options = sessions
        .iter()
        .map(|session| {
            let value = session.at("session_dir");
            let selected = value == selected;
            let label = session_label(session);
            if selected && title.is_none() {
                title = Some(label.clone());
            }
            ui::select_option(value.clone(), label, selected)
        })
        .collect();
    ui::select_options(
        "session",
        title.unwrap_or_else(|| "Сохранённая сессия".to_owned()),
        options,
        "session",
    )
}

fn session_preview(session: &Value) -> &str {
    let text = session
        .opt_str("preview")
        .filter(|text| !text.is_empty())
        .unwrap_or("Новая сессия");
    match text.char_indices().nth(59) {
        Some((start, scalar)) => &text[..start + scalar.len_utf8()],
        None => text,
    }
}

#[cfg(test)]
mod session_preview_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_select_preserves_choice_order_and_first_matching_title() {
        let sessions = vec![
            json!({"session_dir":"/same","preview":"first 🧪","message_count":2}),
            json!({"session_dir":"/same","preview":"second","message_count":4}),
            json!({"preview":"missing identifier","message_count":3}),
            json!({"session_dir":37,"preview":"", "message_count":"invalid"}),
            json!({"session_dir":"/long","preview":"λ".repeat(65)}),
        ];
        let expected = [
            "first 🧪 · 2 сообщ.".to_owned(),
            "second · 4 сообщ.".to_owned(),
            "missing identifier · 3 сообщ.".to_owned(),
            "Новая сессия · 0 сообщ.".to_owned(),
            format!("{} · 0 сообщ.", "λ".repeat(60)),
        ];
        let choices: Vec<_> = [
            json!("/same"),
            json!("/same"),
            Value::Null,
            json!(37),
            json!("/long"),
        ]
        .into_iter()
        .zip(expected.iter().cloned())
        .collect();
        for (selected, title) in [
            (json!("/same"), expected[0].as_str()),
            (Value::Null, expected[2].as_str()),
            (json!(37), expected[3].as_str()),
            (json!("/missing"), "Сохранённая сессия"),
        ] {
            assert_eq!(
                session_select(&sessions, &selected).to_string(),
                ui::select("session", title, &choices, &selected, "session").to_string(),
            );
        }
        assert_eq!(
            session_select(&[], &Value::Null),
            ui::select(
                "session",
                "Сохранённая сессия",
                &[],
                &Value::Null,
                "session"
            ),
        );
    }

    #[test]
    fn preview_prefix_borrows_exact_sixty_scalar_prefix() {
        for session in [
            json!({}),
            json!({"preview":null}),
            json!({"preview":false}),
            json!({"preview":""}),
        ] {
            assert_eq!(session_preview(&session), "Новая сессия");
        }
        for text in [
            "  \n".to_owned(),
            "λ".repeat(59),
            "𐐷".repeat(60),
            format!("{}🧪\u{200d}e\u{301}", "λ".repeat(59)),
            format!("{}e\u{301}", "λ".repeat(59)),
        ] {
            let session = json!({"preview":text});
            let original = session.str("preview");
            let preview = session_preview(&session);
            assert_eq!(preview, original.chars().take(60).collect::<String>());
            assert_eq!(preview.as_ptr(), original.as_ptr());
        }
    }
}

/// Measure serde's exact UTF-8 encoding without allocating a second JSON body.
/// Stop walking a large answer as soon as retaining it would exceed the budget.
fn encoded_size(key: &Key, value: &Value, limit: usize) -> Option<usize> {
    let bytes = key
        .0
        .len()
        .checked_add(key.1.as_ref().map_or(0, String::len))?;
    let mut size = EncodedByteBudget::new(bytes, limit, "analytics cache budget exceeded");
    // Keep the previous encoded-key charge without materializing a Debug string.
    std::fmt::write(&mut size, format_args!("{:?}", key.2)).ok()?;
    serde_json::to_writer(&mut size, value).ok()?;
    Some(size.bytes())
}

#[cfg(test)]
mod tests;
