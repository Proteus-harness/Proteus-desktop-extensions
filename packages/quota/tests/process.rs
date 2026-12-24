//! The real process against a loopback fixture of the public API.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Serves `/model/quota`; returns the origin and the count of answered requests.
fn serve() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let counter = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            let path = request.split(' ').nth(1).unwrap_or("");
            let (status, body) = if !path.starts_with("/model/quota?")
                || !request
                    .to_lowercase()
                    .contains("authorization: bearer fixture")
            {
                ("403 Forbidden", json!({"error": "forbidden"}))
            } else if path.ends_with("session_dir=%2Fempty") {
                ("200 OK", Value::Null)
            } else if path.ends_with("session_dir=%2Ffail") {
                (
                    "500 Internal Server Error",
                    json!({"error": "fixture failure"}),
                )
            } else if ["%2Fblocked", "%2Funavailable", "%2Finformational"]
                .iter()
                .any(|suffix| path.ends_with(suffix))
            {
                let informational = path.ends_with("%2Finformational");
                (
                    "200 OK",
                    json!({"observed_at":1700000000,"buckets":[
                    {"id":"shared","windows":[{"id":"rolling","used_percent":10}]},
                    {"id":"status","informational":informational,"allowed":false,
                     "limit_reached":!path.ends_with("%2Funavailable"),
                     "windows":[{"id":"rolling","used_percent":10}]}]}),
                )
            } else if path.ends_with("session_dir=%2Frich") {
                (
                    "200 OK",
                    json!({"observed_at":1700000000,"plan":"Quota fixture","notices":["Budgets Read required"],"buckets":[
                    {"id":"shared","name":"Общий лимит","windows":[
                        {"id":"rolling","duration_seconds":18000,"used_percent":96},
                        {"id":"weekly","duration_seconds":604800,"used_percent":21,"resets_at":4_000_000_000u64},
                        {"id":"monthly","used_percent":30,"resets_at":4_000_003_600u64}]},
                    {"id":"budget","informational":true,"windows":[{"id":"budget","used_percent":99,"amount":{"used":49.5,"limit":50,"unit":"USD"}}]}]}),
                )
            } else if path.ends_with("session_dir=%2Fflaky") && counter.load(Ordering::SeqCst) > 0 {
                (
                    "500 Internal Server Error",
                    json!({"error":"refresh failed"}),
                )
            } else if path.contains("session_dir=%2Fcodex-") {
                let index = counter.load(Ordering::SeqCst);
                if path.ends_with("%2Fcodex-flaky") && index > 0 {
                    (
                        "500 Internal Server Error",
                        json!({"error":"refresh failed"}),
                    )
                } else {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs();
                    (
                        "200 OK",
                        json!({"observed_at":now,"buckets":[
                            {"id":"codex","name":"Codex","windows":[
                                {"id":"weekly","used_percent":10 + 10 * index, "resets_at":now + 86_400}
                            ]}
                        ]}),
                    )
                }
            } else {
                (
                    "200 OK",
                    json!({"observed_at": 1_700_000_000, "plan": "test", "buckets": [{"id": "main", "windows": [
                    {"id": "weekly", "duration_seconds": 604_800, "used_percent": 92.5},
                    {"id": "other", "duration_seconds": 604_800, "used_percent": 80}]}]}),
                )
            };
            let body = body.to_string();
            counter.fetch_add(1, Ordering::SeqCst);
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (origin, served)
}

struct Process {
    child: Child,
    stdin: ChildStdin,
    messages: Receiver<Value>,
}

impl Process {
    fn start(origin: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_quota"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, messages) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take().unwrap();
        let mut process = Self {
            child,
            stdin,
            messages,
        };
        process.send(json!({"type": "hello", "protocol": 1, "features": ["session.settings.v1"], "workspace": "/tmp",
                            "server": {"origin": origin, "token": "fixture"}}));
        process
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
    }

    fn badge(&self, predicate: impl Fn(&Value) -> bool) -> Value {
        wait_for_badge(&self.messages, Duration::from_secs(5), predicate).expect("badge")
    }
}

fn wait_for_badge(
    messages: &Receiver<Value>,
    timeout: Duration,
    predicate: impl Fn(&Value) -> bool,
) -> Result<Value, mpsc::RecvTimeoutError> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(mpsc::RecvTimeoutError::Timeout);
        }
        let message = messages.recv_timeout(remaining)?;
        if predicate(&message) {
            return Ok(message);
        }
    }
}

#[test]
fn unrelated_badges_do_not_extend_the_expected_badge_deadline() {
    let (send, messages) = mpsc::channel();
    for _ in 0..24 {
        send.send(json!({"view":"another"})).unwrap();
    }
    send.send(json!({"view":"wanted"})).unwrap();
    let result = wait_for_badge(&messages, Duration::from_millis(15), |message| {
        if message["view"] == "wanted" {
            return true;
        }
        // A finite series of unrelated frames models a busy fixture.
        std::thread::sleep(Duration::from_millis(2));
        false
    });
    assert_eq!(result, Err(mpsc::RecvTimeoutError::Timeout));
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn has_line(badge: &Value, text: &str) -> bool {
    badge["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line.as_str().unwrap().contains(text))
}

fn controlled_server() -> (String, Receiver<TcpStream>) {
    controlled_sessions(&["%2Fa"])
}

fn controlled_sessions(sessions: &'static [&'static str]) -> (String, Receiver<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (sender, requests) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let session = request
                .strip_prefix("GET /model/quota?session_dir=")
                .and_then(|uri| uri.split_once(' ').map(|(session, _)| session))
                .unwrap();
            assert!(sessions.contains(&session), "{request}");
            let mut line = String::new();
            loop {
                let count = reader.read_line(&mut line).unwrap();
                if count == 0 || line == "\r\n" {
                    break;
                }
                line.clear();
            }
            if sender.send(stream).is_err() {
                break;
            }
        }
    });
    (origin, requests)
}

fn reply(stream: TcpStream, used_percent: u8) {
    reply_json(
        stream,
        json!({"observed_at": 1_700_000_000, "buckets": [
            {"id":"fixture","windows":[{"id":"weekly","used_percent":used_percent}]}
        ]}),
    );
}

fn reply_json(mut stream: TcpStream, value: Value) {
    let body = value.to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn an_open_popup_updates_its_reset_clock_without_a_provider_read() {
    let (origin, requests) = controlled_server();
    let mut process = Process::start(&origin);
    process.send(json!({"type":"render","context":"fixture","view":"details",
        "surface":"popup","session_dir":"/a"}));
    let request = requests.recv_timeout(Duration::from_secs(4)).unwrap();
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 2;
    reply_json(
        request,
        json!({"observed_at":reset - 2,"buckets":[
            {"id":"quota","windows":[{"id":"rolling","used_percent":25,"resets_at":reset}]}
        ]}),
    );
    process.badge(|m| m["view"] == "details" && m.to_string().contains("сброс менее"));
    process.badge(|m| m["view"] == "details" && m.to_string().contains("Время сброса прошло"));
    assert!(matches!(
        requests.recv_timeout(Duration::from_millis(150)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
}

#[test]
fn api_session_switch_and_refresh() {
    let (origin, served) = serve();
    let mut process = Process::start(&origin);
    process
        .send(json!({"type": "render", "context":"fixture", "view": "badge", "surface": "badge", "session_dir": null}));
    let badge = process.badge(|_| true);
    assert_eq!(
        (badge["title"].as_str(), badge["lines"].clone()),
        (Some("Лимиты модели"), json!(["Нет активной сессии."]))
    );

    process.send(json!({"type": "event", "context":"fixture", "event": "session_opened", "session_dir": "/a"}));
    let badge = process.badge(|badge| badge["face"]["type"] == "ring");
    assert_eq!(badge["title"], "Лимиты: осталось 7,5%");
    assert_eq!(
        badge["face"],
        json!({"type": "ring", "percent": 7.5, "tone": "danger"})
    );
    assert!(has_line(&badge, "7 дн."));

    process.send(json!({"type": "event", "context":"fixture", "event": "session_opened", "session_dir": "/empty"}));
    let badge = process.badge(|badge| {
        badge["session_dir"] == "/empty" && has_line(badge, "Провайдер не сообщает лимиты.")
    });
    assert_eq!(badge["face"]["type"], "icon");
    process.send(json!({"type":"render","context":"fixture","view":"empty","surface":"popup","session_dir":"/empty"}));
    let unavailable = process.badge(|frame| frame["view"] == "empty");
    assert!(
        unavailable
            .to_string()
            .contains("Провайдер не сообщает лимиты.")
    );
    assert!(!unavailable.to_string().contains("refresh"));
    assert_eq!(unavailable["root"]["children"][1]["tone"], "muted");

    let before = served.load(Ordering::SeqCst);
    process.send(json!({"type": "event", "context":"fixture", "event": "run_settled", "session_dir": "/empty"}));
    process.badge(|_| served.load(Ordering::SeqCst) > before);
    assert_eq!(served.load(Ordering::SeqCst), before + 1);

    process.send(json!({"type": "event", "context":"fixture", "event": "session_opened", "session_dir": "/fail"}));
    let badge =
        process.badge(|badge| badge["view"] == "badge" && has_line(badge, "Не удалось получить"));
    assert_eq!(
        badge["lines"],
        json!(["Не удалось получить: fixture failure"])
    );
}

#[test]
fn popup_shows_windows_budget_and_permission_notice() {
    let (origin, _) = serve();
    let mut process = Process::start(&origin);
    process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/rich"}));
    let badge = process.badge(|value| value["face"]["type"] == "ring");
    assert_eq!(badge["title"], "Лимиты: осталось 4%");
    assert_eq!(badge["face"]["percent"].as_f64(), Some(4.));
    process.send(json!({"type":"session_update","context":"fixture","session_dir":"/rich",
        "update":{"type":"state","state":{"config":{"model":{"provider":"fixture","name":"Demo model"}}}}}));
    process.badge(|value| value["face"]["type"] == "ring");
    process.send(json!({"type":"render","context":"fixture","view":"details","surface":"popup","session_dir":"/rich"}));
    let popup = process.badge(|value| value["view"] == "details");
    let children = popup["root"]["children"].as_array().unwrap();
    let header = &children[0]["children"][0];
    assert_eq!(header["direction"], "row");
    assert_eq!(header["children"][0]["text"], "Общий лимит");
    assert_eq!(
        header["children"][1]["text"],
        format!(
            "· Quota fixture · {}",
            proteus_extension::local_time(1_700_000_000.)
        )
    );
    assert_eq!(header["children"].as_array().unwrap().len(), 2);
    assert_eq!(header["children"][1]["tone"], "muted");
    let serialized = popup.to_string();
    assert!(!serialized.contains("Demo model"));
    assert_eq!(serialized.matches("Quota fixture").count(), 1);
    assert!(!serialized.contains("refresh"));
    assert!(!serialized.contains("Обновить"));
    assert!(children.iter().any(|node| node["tone"] == "warning"));
    for expected in [
        "5 ч",
        "7 дн.",
        "Месяц",
        "49,50 USD",
        "0,50 USD",
        "Budgets Read required",
        "Время сброса не указано",
    ] {
        assert!(
            serialized.contains(expected),
            "missing {expected}: {serialized}"
        );
    }
    for reset in [4_000_000_000., 4_000_003_600.] {
        let reset = format!("Сброс {}", proteus_extension::local_time(reset));
        assert!(has_line(&badge, &reset));
        assert!(!serialized.contains(&reset));
    }
    assert_eq!(serialized.matches("79%").count(), 1);
    assert_eq!(serialized.matches("сброс через ").count(), 2);
}

#[test]
fn refresh_failure_removes_old_successful_ring() {
    let (origin, served) = serve();
    let mut process = Process::start(&origin);
    process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/flaky"}));
    process.badge(|value| value["face"]["type"] == "ring");
    process.send(
        json!({"type":"event","context":"fixture","session_dir":"/flaky","event":"run_settled"}),
    );
    let badge = process.badge(|value| has_line(value, "Не удалось получить"));
    assert_eq!(badge["title"], "Лимиты модели");
    assert_ne!(badge["face"]["type"], "ring");
    assert_eq!(served.load(Ordering::SeqCst), 2);
}

#[test]
fn switching_model_refreshes_same_session_quota() {
    let (origin, served) = serve();
    let mut process = Process::start(&origin);
    process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/a"}));
    process.badge(|value| value["face"]["type"] == "ring");
    for name in ["first", "second"] {
        process.send(json!({"type":"session_update","context":"fixture","session_dir":"/a",
            "update":{"type":"state","state":{"config":{"model":{"provider":"fixture","name":name}}}}}));
        process.badge(|value| value["face"]["type"] == "ring");
    }
    assert_eq!(served.load(Ordering::SeqCst), 3);
}

fn open_codex(process: &mut Process, session: &str, profile: &str) {
    open_codex_in(process, "fixture", "badge", session, profile);
}

fn open_codex_in(process: &mut Process, context: &str, view: &str, session: &str, profile: &str) {
    // Desktop sends the new snapshot before session_opened and render.
    process.send(
        json!({"type":"session_snapshot","context":context,"session_dir":session,
        "state":{"config":{"profile":profile, "config_path":"/config.toml","module_epoch":1,
            "model":{"provider":"openai_codex", "name":"demo", "label":"Codex/demo"}}},
        "entries":[]}),
    );
    process.send(
        json!({"type":"event","context":context,"session_dir":session,
        "event":"session_opened"}),
    );
    process.send(
        json!({"type":"render","context":context,"session_dir":session,
        "view":view,"surface":"badge"}),
    );
}

#[test]
fn reopening_live_codex_chat_keeps_its_own_quota_after_shared_eviction() {
    let (origin, requests) =
        controlled_sessions(&["%2Fcodex-work", "%2Fcodex-personal", "%2Fcodex-lab"]);
    let mut process = Process::start(&origin);
    let reply = |used_percent| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        reply_json(
            requests.recv_timeout(Duration::from_secs(2)).unwrap(),
            json!({"observed_at":now,"buckets":[{"id":"codex",
                "windows":[{"used_percent":used_percent,"resets_at":now+3600}]}]}),
        );
    };
    open_codex_in(&mut process, "work", "work", "/codex-work", "work");
    reply(10);
    process.badge(|v| v["view"] == "work" && v["face"]["percent"].as_f64() == Some(90.));
    open_codex_in(
        &mut process,
        "personal",
        "personal",
        "/codex-personal",
        "personal",
    );
    reply(35);
    process.badge(|v| v["view"] == "personal" && v["face"]["percent"].as_f64() == Some(65.));
    open_codex_in(&mut process, "lab", "lab", "/codex-lab", "lab");
    reply(50);
    process.badge(|v| v["view"] == "lab" && v["face"]["percent"].as_f64() == Some(50.));
    open_codex_in(&mut process, "work", "work", "/codex-work", "work");
    process.send(
        json!({"type":"render","context":"work","session_dir":"/codex-work",
        "view":"work-popup","surface":"popup"}),
    );
    let popup = process.badge(|v| v["view"] == "work-popup");
    assert!(popup.to_string().contains("осталось 90%"), "{popup}");
    assert!(matches!(
        requests.recv_timeout(Duration::from_millis(300)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert!(!popup.to_string().contains("refresh"));
    process.send(
        json!({"type":"event","context":"work","session_dir":"/codex-work","event":"run_settled"}),
    );
    reply(30);
    process.badge(|v| v["view"] == "work" && v["face"]["percent"].as_f64() == Some(70.));
    process.send(
        json!({"type":"event","context":"work","session_dir":"/codex-work",
        "event":"run_settled"}),
    );
    reply(40);
    process.badge(|v| v["view"] == "work" && v["face"]["percent"].as_f64() == Some(60.));
}

#[test]
fn switching_codex_chats_reuses_a_fresh_ring_from_the_same_profile_without_flicker() {
    let (origin, served) = serve();
    let mut process = Process::start(&origin);
    open_codex(&mut process, "/codex-a", "work");
    process.badge(|v| v["face"]["percent"].as_f64() == Some(90.));
    for session in ["/codex-b", "/codex-a"] {
        open_codex(&mut process, session, "work");
        let first = process.badge(|v| v["session_dir"] == session);
        assert_eq!(first["face"]["percent"].as_f64(), Some(90.), "{first}");
    }
    process.send(
        json!({"type":"render","context":"fixture","session_dir":"/codex-a",
        "view":"popup","surface":"popup"}),
    );
    let popup = process.badge(|v| v["view"] == "popup");
    assert!(popup.to_string().contains("осталось 90%"));
    assert_eq!(served.load(Ordering::SeqCst), 1);
    assert!(!popup.to_string().contains("refresh"));
    process.send(
        json!({"type":"event","context":"fixture","session_dir":"/codex-a","event":"run_settled"}),
    );
    process.badge(|v| v["face"]["percent"].as_f64() == Some(80.));
    assert_eq!(served.load(Ordering::SeqCst), 2);
    process.send(
        json!({"type":"event","context":"fixture","session_dir":"/codex-a",
        "event":"run_settled"}),
    );
    process.badge(|v| v["face"]["percent"].as_f64() == Some(70.));
    assert_eq!(served.load(Ordering::SeqCst), 3);
    open_codex(&mut process, "/codex-c", "personal");
    let first = process.badge(|v| v["view"] == "badge" && v["session_dir"] == "/codex-c");
    assert!(has_line(&first, "Загрузка"));
    process.badge(|v| v["face"]["percent"].as_f64() == Some(60.));
    assert_eq!(served.load(Ordering::SeqCst), 4);
    // Only one SDK context exists, so rebinding it can discard its previous
    // session instance even if Desktop still retains the tab.
    open_codex(&mut process, "/codex-a", "work");
    let first = process.badge(|v| v["view"] == "badge" && v["session_dir"] == "/codex-a");
    assert_eq!(first["face"]["percent"].as_f64(), Some(70.), "{first}");
    assert_eq!(served.load(Ordering::SeqCst), 4);
}

#[test]
fn a_failed_codex_refresh_cannot_resurrect_a_previous_ring_in_another_chat() {
    let (origin, served) = serve();
    let mut process = Process::start(&origin);
    open_codex(&mut process, "/codex-flaky", "work");
    process.badge(|v| v["face"]["percent"].as_f64() == Some(90.));
    process.send(json!({"type":"event","context":"fixture","session_dir":"/codex-flaky","event":"run_settled"}));
    process.badge(|v| has_line(v, "refresh failed"));
    open_codex(&mut process, "/codex-b", "work");
    let first = process.badge(|v| v["session_dir"] == "/codex-b");
    assert!(has_line(&first, "Загрузка"));
    process.badge(|v| v["face"]["percent"].as_f64() == Some(70.));
    assert_eq!(served.load(Ordering::SeqCst), 3);
}

#[test]
fn newer_model_renders_and_fetches_while_previous_quota_is_blocked() {
    let (origin, requests) = controlled_server();
    let mut process = Process::start(&origin);
    let state = |name| {
        json!({"type":"session_update","context":"fixture","session_dir":"/a",
        "update":{"type":"state","state":{"config":{"model":{"provider":"fixture","name":name}}}}})
    };
    process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/a"}));
    let first = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    reply(first, 5);
    process.badge(|v| v["face"]["percent"].as_f64() == Some(95.));
    process.send(state("slow"));
    let slow = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    process.badge(|v| has_line(v, "Загрузка"));
    process.send(state("fast"));
    let fast = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("new model must start its own GET while the previous GET is blocked");
    reply(fast, 20);
    process.badge(|v| v["face"]["percent"].as_f64() == Some(80.));
    reply(slow, 63);

    // The old request completed after the new model had already rendered.
    // Force a redraw and allow more than one result poll to observe it.
    std::thread::sleep(Duration::from_millis(120));
    process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/a"}));
    let current = process.badge(|v| v["face"]["type"] == "ring");
    assert_eq!(current["face"]["percent"].as_f64(), Some(80.));
    assert!(
        process
            .messages
            .try_iter()
            .all(|v| v["face"]["percent"].as_f64() != Some(37.))
    );
}

#[test]
fn quota_replies_publish_while_session_updates_keep_arriving() {
    let (origin, requests) = controlled_server();
    let mut process = Process::start(&origin);
    process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/a"}));
    let pending = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    process.badge(|value| value["type"] == "badge" && has_line(value, "Загрузка"));
    process.send(json!({"type":"render","context":"fixture","view":"popup","surface":"popup","session_dir":"/a"}));
    process.badge(|value| value["view"] == "popup");

    let deadline = Instant::now() + Duration::from_secs(1);
    let mut pending = Some(pending);
    let (mut badge, mut popup) = (false, false);
    let mut used = 0;
    while Instant::now() < deadline && !(badge && popup) {
        process.send(
            json!({"type":"session_update","context":"fixture","session_dir":"/a",
            "update":{"type":"state","state":{"context":{"used":used,"max":5000}}}}),
        );
        if let Some(stream) = pending.take() {
            reply(stream, 20);
        }
        for message in process.messages.try_iter() {
            badge |= message["view"] == "badge" && message["face"]["percent"].as_f64() == Some(80.);
            popup |= message["view"] == "popup" && message.to_string().contains("осталось 80%");
        }
        used += 1;
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(badge && popup, "quota update must not wait for quiet input");
    assert!(matches!(
        requests.recv_timeout(Duration::from_millis(120)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
}

#[test]
fn reuses_equal_model_snapshot_and_refreshes_for_opaque_changes() {
    let (origin, served) = serve();
    let mut process = Process::start(&origin);
    process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/a"}));
    process.badge(|value| value["face"]["type"] == "ring");
    let first = json!({"provider":"fixture","name":"same","policy":{"tier":"base","retries":2}});
    let reordered =
        json!({"policy":{"retries":2,"tier":"base"},"name":"same","provider":"fixture"});
    let changed = json!({"provider":"fixture","name":"same","policy":{"tier":"other","retries":2}});
    for (update, requests, changed_model) in [
        (json!({"model": null}), 1, false),
        (json!({"model": first}), 2, true),
        (json!({"model": reordered, "unrelated": true}), 2, false),
        (json!({"model": changed}), 3, true),
        (json!({}), 4, true),
        (json!({"model": null}), 4, false),
    ] {
        process.send(
            json!({"type":"session_update","context":"fixture","session_dir":"/a",
            "update":{"type":"state","state":{"config":update}}}),
        );
        if !changed_model {
            process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/a"}));
        }
        process.badge(|value| value["face"]["type"] == "ring");
        assert_eq!(served.load(Ordering::SeqCst), requests);
    }
}

#[test]
fn provider_blocked_status_overrides_positive_remaining_percent() {
    let (origin, _) = serve();
    let mut process = Process::start(&origin);
    for (session, title, tone) in [
        ("/blocked", "Лимит исчерпан", "danger"),
        ("/unavailable", "Использование недоступно", "warning"),
    ] {
        process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":session}));
        let badge =
            process.badge(|value| value["session_dir"] == session && value["title"] == title);
        assert_eq!(badge["face"], json!({"type":"icon","tone":tone}));
        assert!(has_line(&badge, "осталось 90%"));
    }
    process.send(json!({"type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/informational"}));
    let badge = process.badge(|value| value["face"]["type"] == "ring");
    assert_eq!(badge["title"], "Лимиты: осталось 90%");
    assert_eq!(badge["face"]["tone"], "muted");
}

#[test]
fn unrelated_chat_state_does_not_republish_loading_quota_views() {
    let (origin, requests) = controlled_server();
    let mut process = Process::start(&origin);
    for (view, surface) in [("badge", "badge"), ("popup", "popup")] {
        process.send(json!({"type":"render","context":"fixture","view":view,"surface":surface,"session_dir":"/a"}));
    }
    let pending = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    process.badge(|value| value["view"] == "popup");
    for used in 0..32 {
        process.send(
            json!({"type":"session_update","context":"fixture","session_dir":"/a",
            "update":{"type":"state","state":{"context":{"used":used,"max":5000}}}}),
        );
    }
    // The explicit render is a FIFO fence; its view ID did not exist during the burst.
    process.send(json!({"type":"render","context":"fixture","view":"fence","surface":"popup","session_dir":"/a"}));
    let mut unchanged = 0;
    loop {
        let frame = process
            .messages
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        if frame["view"] == "fence" {
            break;
        }
        if frame["view"] == "badge" || frame["view"] == "popup" {
            unchanged += 1;
        }
    }
    assert_eq!(
        unchanged, 0,
        "the loading views have no state change to publish"
    );
    process.send(json!({"type":"close","view":"fence"}));
    reply(pending, 20);
    let mut badge = false;
    let mut popup = false;
    let until = Instant::now() + Duration::from_secs(2);
    while !(badge && popup) {
        let frame = process
            .messages
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .unwrap();
        badge |= frame["view"] == "badge" && frame["face"]["percent"].as_f64() == Some(80.);
        popup |= frame["view"] == "popup" && frame.to_string().contains("осталось 80%");
    }
    assert!(matches!(
        requests.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
}

#[test]
fn a_finished_local_quota_read_is_not_held_by_settings_after_the_last_live_view() {
    let (origin, requests) = controlled_server();
    let mut process = Process::start(&origin);
    let render = |view: &str, surface: &str| {
        json!({"type":"render","context":"fixture","view":view,
            "surface":surface,"session_dir":"/a"})
    };
    process.send(render("badge", "badge"));
    reply(requests.recv_timeout(Duration::from_secs(2)).unwrap(), 20);
    process.badge(|f| f["view"] == "badge" && f["face"]["percent"].as_f64() == Some(80.));

    process.send(render("popup", "popup"));
    process.badge(|f| f["view"] == "popup" && f.to_string().contains("осталось 80%"));
    process.send(json!({"type":"close","view":"badge"}));
    process.send(render("popup", "popup"));
    process.badge(|f| f["view"] == "popup" && f.to_string().contains("осталось 80%"));
    assert!(
        requests.try_recv().is_err(),
        "the sibling still owns its reading"
    );

    process.send(render("popup", "page"));
    process.badge(|f| f["view"] == "popup" && f.to_string().contains("Скрывать нулевой"));
    process.send(render("popup", "popup"));
    let fresh = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("reopening the last live view needs a new local reading");
    reply(fresh, 40);
    process.badge(|f| f["view"] == "popup" && f.to_string().contains("осталось 60%"));
}

#[test]
fn quota_completion_does_not_poll_a_settings_only_view() {
    let (origin, requests) = controlled_server();
    let mut process = Process::start(&origin);
    let render = |surface| {
        json!({"type":"render", "context":"fixture", "view":"slot",
                                  "surface":surface, "session_dir":"/a"})
    };
    process.send(render("popup"));
    let pending = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    process.badge(|frame| frame["view"] == "slot");
    process.send(render("page"));
    process.badge(|frame| frame["view"] == "slot");
    reply(pending, 20);
    assert!(matches!(
        process.messages.recv_timeout(Duration::from_millis(200)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    // Returning to a real consumer publishes that same request, not a second GET.
    process.send(render("popup"));
    process.badge(|frame| frame["view"] == "slot" && frame.to_string().contains("осталось 80%"));
    assert!(requests.try_recv().is_err());
}

#[test]
fn only_a_failed_popup_can_retry_and_late_clicks_cannot_invalidate_new_quota() {
    let (origin, requests) = controlled_server();
    let mut process = Process::start(&origin);
    let render = |view: &str, surface: &str| json!({"type":"render","context":"fixture","session_dir":"/a","view":view,"surface":surface});
    let refresh = |view: &str| {
        json!({"type":"action","context":"fixture","view":view,
        "action":"refresh","value":null,"sequence":1})
    };

    process.send(render("badge", "badge"));
    let mut stream = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    process.send(render("slot", "popup"));
    let loading = process.badge(|v| v["view"] == "slot");
    assert!(loading.to_string().contains("Загрузка"));
    assert!(!loading.to_string().contains("refresh"));
    write!(stream, "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
    drop(stream);
    let failed = process.badge(|v| v["view"] == "slot" && v.to_string().contains("Повторить"));
    let rows = &failed["root"]["children"];
    assert_eq!(rows[0]["direction"], "row");
    assert_eq!(rows[0]["children"][1]["label"], "Повторить");
    assert_eq!(rows[0]["children"][1]["action"], "refresh");
    assert_eq!(rows[1]["tone"], "danger");
    process.send(render("slot", "preview"));
    process.send(refresh("slot"));
    // The new popup is a FIFO fence and a live consumer of any stale flag.
    process.send(render("fence", "popup"));
    process.badge(|v| v["view"] == "fence");
    assert!(
        matches!(
            requests.recv_timeout(Duration::from_millis(300)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ),
        "a preview action triggered a live quota request"
    );

    process.send(refresh("fence"));
    let retry = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    let loading = process.badge(|v| v["view"] == "fence" && v.to_string().contains("Загрузка"));
    assert!(!loading.to_string().contains("refresh"));
    process.send(refresh("fence"));
    reply(retry, 30);
    let success = process.badge(|v| v["view"] == "fence" && v.to_string().contains("осталось 70%"));
    assert!(!success.to_string().contains("refresh"));
    process.send(refresh("fence"));
    process.send(render("done", "popup"));
    let done = process.badge(|v| v["view"] == "done");
    assert!(done.to_string().contains("осталось 70%"));
    assert!(matches!(
        requests.recv_timeout(Duration::from_millis(300)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
}

#[test]
fn active_quota_model_belongs_to_its_sdk_instance_not_the_last_window() {
    let (origin, served) = serve();
    let mut process = Process::start(&origin);
    let model = json!({"provider":"fixture","name":"same model","opaque":{"tier":"shared"}});
    for (context, session) in [("a", Some("/a")), ("b", Some("/empty")), ("home", None)] {
        process.send(
            json!({"type":"session_snapshot", "context":context, "session_dir":session,
            "state":{"config":{"model":model}}, "entries":[]}),
        );
    }
    for (idx, context, session) in [
        (1, "a", "/a"),
        (2, "b", "/empty"),
        (3, "a", "/a"),
        (4, "b", "/empty"),
    ] {
        let view = format!("quota-{idx}");
        process.send(json!({"type":"render","context":context,"view":view,
            "surface":"badge","session_dir":session}));
        let badge = process.badge(|m| {
            m["view"] == view
                && if context == "a" {
                    m["face"]["percent"].as_f64() == Some(7.5)
                } else {
                    has_line(m, "Провайдер не сообщает лимиты.")
                }
        });
        assert_eq!(badge["session_dir"], session);
        assert_eq!(served.load(Ordering::SeqCst), idx.min(2));
    }
    // No active session: report that state without a redundant model label.
    process.send(json!({"type":"render","context":"home","view":"home","surface":"popup","session_dir":null}));
    let popup = process.badge(|m| m["view"] == "home");
    let body = popup["root"].to_string();
    assert!(
        body.contains("Нет активной сессии.")
            && !body.contains("same model")
            && !body.contains("refresh"),
        "{body}"
    );
    assert_eq!(served.load(Ordering::SeqCst), 2);
}

#[test]
fn obsolete_quota_workers_stay_bounded_until_their_requests_finish() {
    let (origin, requests) = controlled_server();
    let mut process = Process::start(&origin);
    process.send(json!({
        "type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/a"
    }));
    let mut old = vec![requests.recv_timeout(Duration::from_secs(2)).unwrap()];
    let select = |name| {
        json!({"type":"session_update","context":"fixture","session_dir":"/a",
            "update":{"type":"state","state":{"config":{"model":{"provider":"fixture","name":name}}}}})
    };
    for name in ["one", "two", "three"] {
        process.send(select(name));
        old.push(requests.recv_timeout(Duration::from_secs(2)).unwrap());
    }
    process.send(select("current"));
    // Use ordered input to confirm the worker has consumed this latest model
    // before verifying that it cannot exceed the four live HTTP requests.
    process.send(json!({
        "type":"render","context":"fixture","view":"barrier","surface":"page","session_dir":"/a"
    }));
    process.badge(|frame| frame["type"] == "view" && frame["view"] == "barrier");
    assert!(matches!(
        requests.recv_timeout(Duration::from_millis(180)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    reply(old.pop().unwrap(), 63);
    let current = requests
        .recv_timeout(Duration::from_secs(2))
        .expect("a free slot wakes the latest model");
    reply(current, 20);
    process.badge(|frame| frame["face"]["percent"].as_f64() == Some(80.));
    for request in old {
        reply(request, 63);
    }
    std::thread::sleep(Duration::from_millis(120));
    process.send(json!({
        "type":"render","context":"fixture","view":"badge","surface":"badge","session_dir":"/a"
    }));
    let shown = process.badge(|frame| frame["face"]["type"] == "ring");
    assert_eq!(shown["face"]["percent"].as_f64(), Some(80.));
    assert!(
        process
            .messages
            .try_iter()
            .all(|frame| { frame["face"]["percent"].as_f64() != Some(37.) })
    );
}

#[test]
fn overlapping_profiles_can_each_reuse_their_own_fresh_confirmed_quota() {
    let (origin, requests) =
        controlled_sessions(&["%2Fwork", "%2Fpersonal", "%2Fwork-copy", "%2Fpersonal-copy"]);
    let mut process = Process::start(&origin);
    let current = |used| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        json!({"observed_at":now,"buckets":[{"id":"codex",
            "windows":[{"used_percent":used,"resets_at":now+3600}]}]})
    };
    open_codex_in(&mut process, "work", "work", "/work", "work");
    let work = requests.recv_timeout(Duration::from_secs(2)).unwrap();
    open_codex_in(
        &mut process,
        "personal",
        "personal",
        "/personal",
        "personal",
    );
    let personal = requests.recv_timeout(Duration::from_secs(2)).unwrap();

    reply_json(work, current(20));
    process.badge(|v| v["view"] == "work" && v["face"]["percent"] == 80.);
    open_codex_in(&mut process, "work-copy", "work-copy", "/work-copy", "work");
    let first = process.badge(|v| v["view"] == "work-copy");
    if first["face"]["percent"] != 80. {
        // In the stock path, the flicker also costs a new network request.
        assert!(requests.recv_timeout(Duration::from_secs(2)).is_ok());
    }
    assert_eq!(
        first["face"]["percent"], 80.,
        "independent request discarded a confirmed result: {first}"
    );

    reply_json(personal, current(43));
    process.badge(|v| v["view"] == "personal" && v["face"]["percent"] == 57.);
    open_codex_in(
        &mut process,
        "personal-copy",
        "personal-copy",
        "/personal-copy",
        "personal",
    );
    assert_eq!(
        process.badge(|v| v["view"] == "personal-copy")["face"]["percent"],
        57.
    );
    assert!(matches!(
        requests.recv_timeout(Duration::from_millis(150)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
}
