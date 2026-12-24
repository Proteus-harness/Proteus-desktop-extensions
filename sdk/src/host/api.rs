//! Optional HTTP client for extensions that query the Core API.
use std::{sync::Arc, time::Duration};

use anyhow::{anyhow, bail};
use serde_json::Value;

use super::{ApiError, Host, Server};
use crate::{Result, ValueExt};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) struct Client {
    agent: ureq::Agent,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            agent: ureq::Agent::config_builder()
                .proxy(None)
                .http_status_as_error(false)
                .timeout_global(Some(DEFAULT_TIMEOUT))
                .build()
                .into(),
        }
    }
}

impl Host {
    /// GET к API сервера для активной сессии.
    pub fn api(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.api_for(path, query, self.session.as_deref())
    }

    /// Captures a GET for this session so blocking HTTP can run off the input loop.
    /// The caller owns admission and decides whether its response is still current.
    pub fn prepare_get(
        &self,
        path: &'static str,
    ) -> Result<impl FnOnce() -> Result<Value> + Send + 'static> {
        self.prepare_http(path, &[], None, None, false)
    }

    pub(super) fn prepare_http(
        &self,
        path: impl AsRef<str> + Send + 'static,
        query: &[(&str, &str)],
        body: Option<Value>,
        timeout: Option<Duration>,
        inspector: bool,
    ) -> Result<impl FnOnce() -> Result<Value> + Send + 'static> {
        let server = self.connected_server()?.clone();
        let agent = self.http.agent.clone();
        // The prepared request owns its final URL, not a second copy of its
        // query strings and session. Only network work remains deferred.
        let url = request_url(
            &server.origin,
            path.as_ref(),
            query.iter().copied(),
            self.session.as_deref(),
        );
        Ok(move || {
            Self::send_http(&agent, &server, &url, body, timeout, inspector).and_then(decode_json)
        })
    }

    /// GET для выбранной сессии (`None` — без `session_dir`).
    pub fn api_for(
        &self,
        path: &str,
        query: &[(&str, &str)],
        session: Option<&str>,
    ) -> Result<Value> {
        self.call(path, query, None, session, None)
            .and_then(decode_json)
    }

    /// Полная структурированная история активной сессии, без UI-проекции.
    pub fn conversation(&self) -> Result<crate::ConversationView> {
        self.conversation_for(self.session.as_deref())
    }

    /// Read-only history of an explicitly selected session; never activates it.
    pub fn conversation_for(&self, session: Option<&str>) -> Result<crate::ConversationView> {
        crate::ConversationView::from_value(self.api_for("/conversation", &[], session)?)
    }

    /// Read aggregate usage for the addressed chat. Window workspaces do
    /// not affect this endpoint or its deferred cache identity.
    pub fn deferred_usage_summary(&self, query: &[(&str, &str)]) -> Result<Arc<Value>> {
        self.deferred_addressed_session_read("/usage/summary", query)
    }

    /// Compatibility read for older Core servers without aggregate usage.
    pub fn deferred_cached_usage(&self) -> Result<Arc<Value>> {
        self.deferred_addressed_session_read("/usage", &[("source", "cache")])
    }

    /// Read the context report of the addressed chat. Only the compact/full
    /// selector changes the response; sibling window workspaces do not.
    pub fn deferred_context_report(&self, compact: bool) -> Result<Arc<Value>> {
        let query: &[(&str, &str)] = if compact { &[("view", "usage")] } else { &[] };
        self.deferred_addressed_session_read("/context", query)
    }

    fn deferred_addressed_session_read(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Arc<Value>> {
        if self.session.as_deref().is_none_or(str::is_empty) {
            bail!("активная сессия не выбрана");
        }
        if self.deferred_http {
            self.http_reads.borrow_mut().read_session_only(self, path, query)
        } else {
            self.api(path, query).map(Arc::new)
        }
    }

    /// Latest accepted exact-name tool state, including history outside the
    /// client's resident window. Only a successful `tool:null` means absence;
    /// HTTP 409 remains an [`ApiError`] while the server cache is not ready.
    pub fn latest_tool_state(&self, name: &str) -> Result<Option<Value>> {
        self.check_tool_state_request(name)?;
        Self::decode_tool_state(name, self.api("/history/tool-state", &[("name", name)])?)
    }

    /// The same checked read, without blocking the protocol callback.
    /// HttpPending wakes the attached views when the scoped reply is ready.
    pub fn deferred_latest_tool_state(&self, name: &str) -> Result<Option<Value>> {
        self.read_deferred_tool_state(name, false)
    }

    /// Like the deferred read, but consumes that completed cache entry.
    /// Use when the caller immediately keeps its own detached projection.
    pub fn deferred_take_latest_tool_state(&self, name: &str) -> Result<Option<Value>> {
        self.read_deferred_tool_state(name, true)
    }

    fn read_deferred_tool_state(&self, name: &str, consume: bool) -> Result<Option<Value>> {
        const PATH: &str = "/history/tool-state";
        self.check_tool_state_request(name)?;
        let query = [("name", name)];
        let reply = if self.deferred_http {
            let mut reads = self.http_reads.borrow_mut();
            if consume {
                reads.take_session_only(self, PATH, &query)?
            } else {
                std::sync::Arc::unwrap_or_clone(reads.read_session_only(self, PATH, &query)?)
            }
        } else {
            self.api(PATH, &query)?
        };
        Self::decode_tool_state(name, reply)
    }

    fn check_tool_state_request(&self, name: &str) -> Result<()> {
        if !self.has_feature("session.tool_state.v1") {
            bail!("клиент не поддерживает session.tool_state.v1");
        }
        if self.session.as_deref().is_none_or(str::is_empty) {
            bail!("активная сессия не выбрана");
        }
        if name.is_empty() {
            bail!("имя инструмента не задано");
        }
        Ok(())
    }

    fn decode_tool_state(name: &str, mut response: Value) -> Result<Option<Value>> {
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

    /// POST с JSON-телом для активной сессии.
    pub fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.post_with_timeout(path, body, DEFAULT_TIMEOUT)
    }

    /// POST для долгих операций (например, git-хуков) со своим пределом вместо 15 с.
    pub fn post_with_timeout(&self, path: &str, body: Value, timeout: Duration) -> Result<Value> {
        self.call(
            path,
            &[],
            Some(body),
            self.session.as_deref(),
            Some(timeout),
        )
        .and_then(decode_json)
    }

    /// Ответ сервера как текст.
    pub fn api_text(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        self.call(path, query, None, self.session.as_deref(), None)
    }

    fn connected_server(&self) -> Result<&Server> {
        self.server
            .as_ref()
            .ok_or_else(|| anyhow!("сервер ещё не подключён"))
    }

    fn call(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
        session: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<String> {
        let server = self.connected_server()?;
        let url = request_url(&server.origin, path, query.iter().copied(), session);
        Self::send_http(&self.http.agent, server, &url, body, timeout, false)
    }

    fn send_http(
        agent: &ureq::Agent,
        server: &Server,
        url: &str,
        body: Option<Value>,
        timeout: Option<Duration>,
        inspector: bool,
    ) -> Result<String> {
        let authorization = format!("Bearer {}", server.token);
        let timeout = Some(timeout.unwrap_or(DEFAULT_TIMEOUT));
        // Only the encoded request is needed while Core handles the POST.
        // Release its owned JSON tree before waiting for the response.
        let mut response = match body.map(|value| value.to_string()) {
            Some(encoded) => agent
                .post(url)
                .config()
                .timeout_global(timeout)
                .build()
                .header("Authorization", &authorization)
                .header("Content-Type", "application/json")
                .send(encoded)?,
            None => {
                let req = agent
                    .get(url)
                    .config()
                    .timeout_global(timeout)
                    .build()
                    .header("Authorization", &authorization);
                let req = if inspector {
                    req.header("X-Proteus-Commit-View", "inspector-v1")
                } else {
                    req
                };
                req.call()?
            }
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
}

fn decode_json(text: String) -> Result<Value> {
    Ok(serde_json::from_str(&text)?)
}

fn request_url<'q>(
    origin: &str,
    path: &str,
    query: impl Iterator<Item = (&'q str, &'q str)>,
    session: Option<&'q str>,
) -> String {
    let mut url = origin.to_owned() + path;
    let pairs = query.chain(session.map(|session| ("session_dir", session)));
    for (index, (key, value)) in pairs.enumerate() {
        url.push(if index == 0 { '?' } else { '&' });
        push_encoded(&mut url, key);
        url.push('=');
        push_encoded(&mut url, value);
    }
    url
}

fn push_encoded(out: &mut String, text: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => {
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_query_values() {
        let mut url = String::from("/fixture?q=");
        push_encoded(&mut url, "/a b/ж+%&#=~-_.");
        assert_eq!(url, "/fixture?q=%2Fa%20b%2F%D0%B6%2B%25%26%23%3D~-_.");
    }

    #[test]
    fn prepared_get_keeps_encoded_query_order_and_captured_session() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut host = Host::default();
        host.server = Some(Server {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            token: "fixture".into(),
        });
        host.session = Some("/old chat".into());
        let query = String::from("слово &");
        let request = host
            .prepare_http(
                String::from("/fixture"),
                &[("q", &query), ("q", "two")],
                None,
                None,
                false,
            )
            .unwrap();
        drop(query);
        host.session = Some("/new".into());
        let thread = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(
                line,
                "GET /fixture?q=%D1%81%D0%BB%D0%BE%D0%B2%D0%BE%20%26&q=two&session_dir=%2Fold%20chat HTTP/1.1\r\n"
            );
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            )
            .unwrap();
        });
        assert_eq!(request().unwrap(), json!({}));
        thread.join().unwrap();
    }

    #[test]
    fn conversation_reader_addresses_the_selected_session_without_switching_it() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for (query, session) in [("%2Factive%20chat", "active"), ("%2Fother", "other")] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    assert_eq!(socket.read(&mut byte).unwrap(), 1);
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with(&format!("GET /conversation?session_dir={query} ")));
                assert!(
                    request
                        .to_lowercase()
                        .contains("authorization: bearer fixture\r\n")
                );
                let body = json!({"schema_version":1,"projection":"conversation",
                    "source":{"harness":"proteus","version":"test","session_id":session,"revision":3},
                    "conversation":{"revision":3,"messages":[],"model_context":[]}})
                .to_string();
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let mut host = Host::default();
        host.server = Some(Server {
            origin,
            token: "fixture".into(),
        });
        host.session = Some("/active chat".into());
        assert_eq!(
            host.conversation().unwrap().source()["session_id"],
            "active"
        );
        assert_eq!(
            host.conversation_for(Some("/other")).unwrap().source()["session_id"],
            "other"
        );
        assert_eq!(host.session.as_deref(), Some("/active chat"));
        server.join().unwrap();
    }

    #[test]
    fn compact_tool_state_encodes_exact_names_and_distinguishes_absence_from_not_ready() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let expected = json!({"call_id":"fixture", "name":"tools/план & x", "status":"done",
            "args":"{\"plan\":[]}", "effective_args":{"plan":[]}});
        let returned = expected.clone();
        let server = std::thread::spawn(move || {
            for (status, body) in [
                (200, json!({"revision":"r1","tool":returned})),
                (200, json!({"revision":"r1","tool":null})),
                (409, json!({"error":"tool-state cache not ready"})),
                (200, json!({"revision":"r1"})),
                (200, json!({"revision":"r1","tool":{"name":"different"}})),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    assert_eq!(socket.read(&mut byte).unwrap(), 1);
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with("GET /history/tool-state?name=tools%2F%D0%BF%D0%BB%D0%B0%D0%BD%20%26%20x&session_dir=%2Fchat%20%26%20%D0%B6 "));
                assert!(
                    request
                        .to_lowercase()
                        .contains("authorization: bearer fixture\r\n")
                );
                let body = body.to_string();
                write!(socket, "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let mut host = Host::default();
        host.features.insert("session.tool_state.v1".into());
        host.server = Some(Server {
            origin,
            token: "fixture".into(),
        });
        host.session = Some("/chat & ж".into());
        assert_eq!(
            host.latest_tool_state("tools/план & x").unwrap(),
            Some(expected)
        );
        assert_eq!(host.latest_tool_state("tools/план & x").unwrap(), None);
        let not_ready = host.latest_tool_state("tools/план & x").unwrap_err();
        assert_eq!(not_ready.downcast_ref::<ApiError>().unwrap().status, 409);
        assert_eq!(not_ready.to_string(), "tool-state cache not ready");
        assert!(
            host.latest_tool_state("tools/план & x")
                .unwrap_err()
                .to_string()
                .contains("отсутствует tool")
        );
        assert!(
            host.latest_tool_state("tools/план & x")
                .unwrap_err()
                .to_string()
                .contains("неверный ответ")
        );
        server.join().unwrap();
        host.features.clear();
        assert!(
            host.latest_tool_state("update_plan")
                .unwrap_err()
                .to_string()
                .contains("session.tool_state.v1")
        );
        host.features.insert("session.tool_state.v1".into());
        host.session = None;
        assert!(host.latest_tool_state("update_plan").is_err());
        host.session = Some("/chat".into());
        host.server = None;
        assert!(host.latest_tool_state("update_plan").is_err());
    }
}
