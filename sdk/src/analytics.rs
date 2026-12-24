use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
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
    cache: Cache,
}

// Requests arrive with their final session key. This cache never has to
// decide which chat a page follows, including the unscoped session roster.
struct Cache {
    entries: VecDeque<Cached>,
    entry_limit: usize,
    byte_limit: usize,
}

impl Analytics {
    pub fn new(ttl: Option<Duration>) -> Self {
        Self {
            chosen: None,
            ttl,
            cache: Cache {
                entries: VecDeque::new(),
                entry_limit: ENTRIES,
                byte_limit: BYTES,
            },
        }
    }

    pub fn selected_session(&self, host: &Host) -> Option<String> {
        selected_session_ref(self.chosen.as_deref(), host).map(str::to_owned)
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
        let session = if active {
            host.session.as_deref()
        } else {
            selected_session_ref(self.chosen.as_deref(), host)
        };
        self.cache.fetch(host, path, query, session, self.ttl)
    }

    /// Drops cached answers of one path, e.g. after `run_settled`.
    pub fn forget(&mut self, path: &str) {
        self.cache.entries.retain(|entry| entry.key.0 != path);
    }

    pub fn clear(&mut self) {
        self.cache.entries.clear();
    }

    /// Select of saved sessions; sends action `session`.
    pub fn session_picker(&mut self, host: &Host) -> Result<Value> {
        let roster = self
            .cache
            .fetch(host, SESSION_ROSTER, &[], None, self.ttl)?;
        let sessions = roster.as_array().context("expected an array from /sessions")?;
        let selected = Value::from(self.selected_session(host));
        Ok(session_select(sessions, &selected))
    }

    /// Handles `session` and `refresh`; returns true when the inspected session changed.
    pub fn action(&mut self, action: &str, value: &Value) -> bool {
        match action {
            "session" => {
                let chosen = value.as_str().filter(|id| !id.is_empty());
                let current = self.chosen.as_deref().filter(|id| !id.is_empty());
                if current == chosen {
                    return false;
                }
                self.chosen = chosen.map(str::to_owned);
                if self.ttl.is_some() {
                    // Core's global roster does not change when the picker
                    // selects a different report. Keep only its existing TTL.
                    self.cache.entries.retain(|entry| {
                        let (path, session, query) = &entry.key;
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

fn selected_session_ref<'a>(chosen: Option<&'a str>, host: &'a Host) -> Option<&'a str> {
    chosen
        .filter(|id| !id.is_empty())
        .or(host.session.as_deref())
}

impl Cache {
    fn fetch(
        &mut self,
        host: &Host,
        path: &str,
        query: &[(&str, &str)],
        session: Option<&str>,
        ttl: Option<Duration>,
    ) -> Result<Arc<Value>> {
        if let Some(value) = self.lookup(path, session, query, ttl) {
            return Ok(value);
        }

        // Freshness is measured from fetch, not from LRU promotion. Retire
        // all expired responses before a slow miss or its admission can keep
        // their payloads alive or displace a still-fresh report.
        if let Some(ttl) = ttl {
            let now = Instant::now();
            self.entries.retain(|entry| now.saturating_duration_since(entry.fetched) < ttl);
        }

        let value = host.api_for(path, query, session)?;
        // An unexpected roster is not an empty workspace. Don't retain it
        // under the global roster key or evict a valid cached report for it.
        if path == SESSION_ROSTER && session.is_none() && query.is_empty() {
            ensure!(value.is_array(), "expected an array from /sessions");
        }
        // Measure the borrowed key before copying it. A large reply or
        // query that cannot enter the cache needs no owned request strings.
        let bytes = encoded_size_parts(path, session, query, &value, self.byte_limit);
        Ok(self.remember_measured(value, bytes, || {
            #[cfg(test)]
            OWNED_ANALYTICS_KEYS.set(OWNED_ANALYTICS_KEYS.get() + 1);
            (
                path.to_owned(),
                session.map(str::to_owned),
                query
                    .iter()
                    .map(|&(name, value)| (name.into(), value.into()))
                    .collect(),
            )
        }))
    }

    fn lookup(
        &mut self,
        path: &str,
        session: Option<&str>,
        query: &[(&str, &str)],
        ttl: Option<Duration>,
    ) -> Option<Arc<Value>> {
        // Probe the most recent key first for repeated renders. Keep forward
        // traversal for other keys so a cold hit costs at most one extra probe.
        let recent = self.entries.len().checked_sub(1)?;
        let matches = |entry: &Cached| {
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
        };
        let index = if matches(&self.entries[recent]) {
            recent
        } else {
            self.entries.iter().take(recent).position(matches)?
        };
        let entry = &self.entries[index];
        if ttl.is_some_and(|ttl| entry.fetched.elapsed() >= ttl) {
            self.entries.remove(index);
            return None;
        }
        let value = Arc::clone(&entry.value);
        if index + 1 != self.entries.len() {
            let entry = self.entries.remove(index)?;
            self.entries.push_back(entry);
        }
        Some(value)
    }

    #[cfg(test)]
    fn remember(&mut self, key: Key, value: Value) -> Arc<Value> {
        let bytes = encoded_size(&key, &value, self.byte_limit);
        self.remember_measured(value, bytes, || key)
    }

    fn remember_measured(
        &mut self,
        value: Value,
        bytes: Option<usize>,
        key: impl FnOnce() -> Key,
    ) -> Arc<Value> {
        let value = Arc::new(value);
        let Some(bytes) = bytes else {
            // Keep an oversized answer only in its active view, without an
            // extra cache copy or eviction of useful small answers.
            return value;
        };
        if self.entry_limit == 0 {
            return value;
        }
        // Sum at most ENTRIES stored sizes on admission. Expiry and invalidation
        // can drop entries without maintaining a second byte ledger.
        let mut retained: usize = self.entries.iter().map(|entry| entry.bytes).sum();
        while self.entries.len() >= self.entry_limit || bytes > self.byte_limit - retained {
            let removed = self.entries.pop_front().expect("occupied cache budget");
            retained -= removed.bytes;
        }
        self.entries.push_back(Cached {
            key: key(),
            fetched: Instant::now(),
            value: Arc::clone(&value),
            bytes,
        });
        value
    }
}

fn session_label(session: &Value) -> String {
    let count = session.i64("message_count").unwrap_or(0);
    let preview = session_preview(session);
    let title = preview.or_else(|| {
        let path = std::path::Path::new(session.opt_str("workspace_path")?);
        path.file_name()?.to_str()
    });
    let label = title.unwrap_or("Сессия без превью");
    // The roster can return neither a preview nor a count for a chat whose
    // history has not been read. That does not mean the chat is new or empty.
    if preview.is_some() || count > 0 {
        format!("{label} · {count} сообщ.")
    } else {
        label.to_owned()
    }
}

fn session_select(sessions: &[Value], selected: &Value) -> Value {
    let mut picked = None;
    let mut options: Vec<_> = sessions
        .iter()
        .enumerate()
        .map(|(index, session)| {
            let value = session.at("session_dir");
            let selected = value == selected;
            if selected {
                picked.get_or_insert(index);
            }
            ui::select_option(value.clone(), session_label(session), selected)
        })
        .collect();
    distinguish_session_labels(&mut options);
    let title = picked
        .map(|index| options[index].str("label"))
        .unwrap_or("Сохранённая сессия");
    ui::select_options("session", title.to_owned(), options, "session")
}

fn distinguish_session_labels(options: &mut [Value]) {
    use std::collections::HashMap;

    if options.len() < 2 {
        return;
    }
    let mut counts = HashMap::<&str, usize>::with_capacity(options.len());
    for option in options.iter() {
        *counts.entry(option.str("label")).or_default() += 1;
    }
    if counts.len() == options.len() {
        return;
    }
    // Keep ordinals at the visible start of a truncated label. Reserve
    // authored labels so numbering never introduces another collision.
    let has_numbered_labels = counts.keys().any(|label| label.starts_with('№'));
    let mut candidate = String::new();
    let mut ordinal = 0;
    let mut replacements = Vec::new();
    for (index, option) in options.iter().enumerate() {
        let label = option.str("label");
        if counts[label] < 2 {
            continue;
        }
        loop {
            ordinal += 1;
            if has_numbered_labels {
                use std::fmt::Write;
                candidate.clear();
                write!(candidate, "№{ordinal} · {label}").expect("writing to String");
                if counts.contains_key(candidate.as_str()) {
                    continue;
                }
            }
            replacements.push((index, ordinal));
            break;
        }
    }
    drop(counts);
    // Once the original labels are no longer borrowed, replace one at a time
    // rather than keeping both complete sets of strings alive.
    for (index, ordinal) in replacements {
        let label = format!("№{ordinal} · {}", options[index].str("label"));
        options[index]["label"] = Value::String(label);
    }
}

fn session_preview(session: &Value) -> Option<&str> {
    let text = session.opt_str("preview").filter(|text| !text.is_empty())?;
    Some(match text.char_indices().nth(59) {
        Some((start, scalar)) => &text[..start + scalar.len_utf8()],
        None => text,
    })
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
            "Сессия без превью".to_owned(),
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
    fn absent_preview_does_not_claim_an_uncached_session_is_new_or_empty() {
        let sessions = [
            json!({"session_dir":"/sessions/one", "workspace_path":"/private/team/alpha",
                "preview":null, "message_count":0}),
            json!({"session_dir":"/sessions/two", "workspace_path":"/private/other/beta",
                "preview":"", "message_count":7}),
            json!({"session_dir":"/sessions/three", "workspace_path":"/",
                "preview":null, "message_count":0}),
            json!({"session_dir":"/sessions/four", "workspace_path":"/private/team/alpha",
                "preview":"Existing title", "message_count":4}),
        ];
        let selected = json!("/sessions/one");
        let display = session_select(&sessions, &selected);
        assert_eq!(display["label"], "alpha");
        assert_eq!(
            display["options"]
                .as_array()
                .unwrap()
                .iter()
                .map(|option| option.str("label"))
                .collect::<Vec<_>>(),
            [
                "alpha",
                "beta · 7 сообщ.",
                "Сессия без превью",
                "Existing title · 4 сообщ."
            ],
        );
        for (row, option) in sessions.iter().zip(display["options"].as_array().unwrap()) {
            assert_eq!(option["value"], row["session_dir"]);
            assert_eq!(option["selected"], row["session_dir"] == selected);
        }
        assert!(!display.to_string().contains("/private/"));
    }

    #[test]
    fn identical_summaries_distinguish_chats_without_renaming_other_choices() {
        let sessions = [
            json!({"session_dir":"/s/a", "workspace_path":"/private/team/alpha",
                "preview":null, "message_count":0, "updated_at_ms":100}),
            json!({"session_dir":"/s/b", "workspace_path":"/private/other/alpha",
                "preview":null, "message_count":0, "updated_at_ms":100}),
            json!({"session_dir":"/s/reserved", "workspace_path":"/private/№1 · alpha",
                "preview":null, "message_count":0}),
            json!({"session_dir":"/s/anonymous", "preview":null, "message_count":0}),
            json!({"session_dir":"/s/another", "preview":null, "message_count":0}),
            json!({"session_dir":"/s/known", "workspace_path":"/private/alpha",
                "preview":"Known title", "message_count":5}),
        ];
        let selected = json!("/s/b");
        let picker = session_select(&sessions, &selected);
        let options = picker["options"].as_array().unwrap();
        let labels: Vec<_> = options.iter().map(|o| o.str("label")).collect();
        assert_eq!(
            labels,
            [
                "№2 · alpha",
                "№3 · alpha",
                "№1 · alpha",
                "№4 · Сессия без превью",
                "№5 · Сессия без превью",
                "Known title · 5 сообщ.",
            ]
        );
        assert_eq!(picker["label"], labels[1]);
        for (row, option) in sessions.iter().zip(options) {
            assert_eq!(option["value"], row["session_dir"]);
            assert_eq!(option["selected"], row["session_dir"] == selected);
        }
        assert!(!picker.to_string().contains("/private/"));
    }

    #[test]
    fn preview_prefix_borrows_exact_sixty_scalar_prefix() {
        for session in [
            json!({}),
            json!({"preview":null}),
            json!({"preview":false}),
            json!({"preview":""}),
        ] {
            assert_eq!(session_preview(&session), None);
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
            let preview = session_preview(&session).unwrap();
            assert_eq!(preview, original.chars().take(60).collect::<String>());
            assert_eq!(preview.as_ptr(), original.as_ptr());
        }
    }
}

#[cfg(test)]
thread_local! {
    static OWNED_ANALYTICS_KEYS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn oversized_analytics_reads_do_not_copy_an_unretained_query_key() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut host = Host::default();
    host.server = Some(crate::Server {
        origin: format!("http://{}", listener.local_addr().unwrap()),
        token: "fixture".into(),
    });
    host.session = Some("/fixture".into());
    let worker = std::thread::spawn(move || {
        for (expected, body) in [("big", "{\"result\":1}"), ("short", "{\"result\":2}")] {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert!(request.contains(expected), "{request}");
            loop {
                request.clear();
                assert_ne!(reader.read_line(&mut request).unwrap(), 0);
                if request == "\r\n" {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ).unwrap();
        }
    });

    let mut page = Analytics::new(None);
    page.cache.byte_limit = 120;
    let long = format!("big{}", "x".repeat(8192));
    OWNED_ANALYTICS_KEYS.set(0);
    let first = page.fetch_shared(&host, "/analysis", &[("turn_id", &long)], true).unwrap();
    assert_eq!(first["result"], 1);
    assert!(page.cache.entries.is_empty());
    let rejected = OWNED_ANALYTICS_KEYS.get();
    let query = [("turn_id", "short")];
    let next = page.fetch_shared(&host, "/analysis", &query, true).unwrap();
    let hit = page.fetch_shared(&host, "/analysis", &query, true).unwrap();
    assert_eq!(next["result"], 2);
    assert!(Arc::ptr_eq(&next, &hit));
    worker.join().unwrap();
    assert_eq!((rejected, OWNED_ANALYTICS_KEYS.get()), (0, 1));
}

#[cfg(test)]
#[test]
fn malformed_session_roster_does_not_become_an_empty_cached_picker() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut host = Host::default();
    host.server = Some(crate::Server {
        origin: format!("http://{}", listener.local_addr().unwrap()),
        token: "fixture".into(),
    });
    host.session = Some("/saved".into());
    let worker = std::thread::spawn(move || {
        for body in [
            "{}",
            r#"[{"session_dir":"/saved","preview":"Saved chat","message_count":2}]"#,
            "[]",
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("GET /sessions HTTP/"), "{line}");
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ).unwrap();
        }
    });

    let mut page = Analytics::new(Some(Duration::from_secs(60)));
    let first = page.session_picker(&host);
    assert!(first.is_err(), "malformed roster was rendered: {first:?}");
    assert!(page.cache.entries.is_empty());
    let recovered = page.session_picker(&host).unwrap();
    assert_eq!(recovered["options"][0]["value"], "/saved");
    assert_eq!(recovered["options"][0]["selected"], true);
    assert_eq!(page.session_picker(&host).unwrap(), recovered);
    page.action("refresh", &Value::Null);
    let empty = page.session_picker(&host).unwrap();
    assert_eq!(empty["options"].as_array().unwrap().len(), 0);
    worker.join().unwrap();
}

#[cfg(test)]
fn encoded_size(key: &Key, value: &Value, limit: usize) -> Option<usize> {
    encoded_size_parts(&key.0, key.1.as_deref(), &key.2, value, limit)
}

/// Measure serde's exact UTF-8 encoding without allocating a second JSON body.
/// Stop walking a large answer as soon as retaining it would exceed the budget.
fn encoded_size_parts(
    path: &str,
    session: Option<&str>,
    query: &(impl std::fmt::Debug + ?Sized),
    value: &Value,
    limit: usize,
) -> Option<usize> {
    let bytes = path.len().checked_add(session.map_or(0, str::len))?;
    let mut size = EncodedByteBudget::new(bytes, limit, "analytics cache budget exceeded");
    // Borrowed string pairs and boxed pairs have the same Debug representation.
    std::fmt::write(&mut size, format_args!("{query:?}")).ok()?;
    serde_json::to_writer(&mut size, value).ok()?;
    Some(size.bytes())
}

#[cfg(test)]
mod tests;
