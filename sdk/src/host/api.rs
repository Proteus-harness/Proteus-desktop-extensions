//! Optional HTTP client for extensions that query the Core API.
use std::time::Duration;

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
        self.request(path, query, None, self.session.as_deref(), None)
    }

    /// Captures a GET for this session so blocking HTTP can run off the input loop.
    /// The caller owns admission and decides whether its response is still current.
    pub fn prepare_get(
        &self,
        path: &'static str,
    ) -> Result<impl FnOnce() -> Result<Value> + Send + 'static> {
        let (agent, server, session) = self.http_snapshot()?;
        Ok(move || {
            let url = request_url(&server.origin, path, std::iter::empty(), session.as_deref());
            let text = Self::send_http(&agent, &server, &url, None, None, false)?;
            Ok(serde_json::from_str(&text)?)
        })
    }

    pub(super) fn prepare_http(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
        timeout: Option<Duration>,
        inspector: bool,
    ) -> Result<impl FnOnce() -> Result<Value> + Send + 'static> {
        let (agent, server, session) = self.http_snapshot()?;
        let path = path.to_owned();
        let query = query
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<Vec<_>>();
        Ok(move || {
            let url = request_url(
                &server.origin,
                &path,
                query
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str())),
                session.as_deref(),
            );
            let text = Self::send_http(&agent, &server, &url, body, timeout, inspector)?;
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

    fn connected_server(&self) -> Result<&Server> {
        self.server
            .as_ref()
            .ok_or_else(|| anyhow!("сервер ещё не подключён"))
    }

    fn http_snapshot(&self) -> Result<(ureq::Agent, Server, Option<String>)> {
        let server = self.connected_server()?.clone();
        Ok((self.http.agent.clone(), server, self.session.clone()))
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
