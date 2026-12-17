//! Real extension process against a loopback usage API; no model requests.
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Api {
    origin: String,
    requests: Arc<AtomicUsize>,
    fail: Arc<AtomicBool>,
}

fn serve() -> Api {
    serve_with_ledger(None)
}

fn serve_with_ledger(ledger: Option<mpsc::Sender<TcpStream>>) -> Api {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let fail = Arc::new(AtomicBool::new(false));
    let (count, failure) = (requests.clone(), fail.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = String::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            let path = request.split(' ').nth(1).unwrap_or("");
            let latest = path.starts_with("/usage/latest?");
            assert!(latest || path.starts_with("/usage?"));
            let query = path.split_once('?').unwrap().1;
            let has = |pair| query.split('&').any(|part| part == pair);
            assert!(has("source=cache"));
            assert!(
                request
                    .to_lowercase()
                    .contains("authorization: bearer fixture")
            );
            if !latest && let Some(ledger) = &ledger {
                if ledger.send(stream).is_err() {
                    break;
                }
                continue;
            }
            let (status, body) = if failure.load(Ordering::SeqCst) {
                (
                    "500 Internal Server Error",
                    json!({"error":"fixture failure"}),
                )
            } else if has("provider=fixture") && has("model=other") {
                ("200 OK", json!({"requests":[]}))
            } else {
                let mut sample = json!({"origin":"direct","status":"completed","model":{"provider":"fixture","model":"model"},
                    "started_at_ms":1000,"finished_at_ms":3000,"usage":{"output_tokens":120}});
                if has("session_dir=%2Fb") {
                    sample["usage"]["output_tokens"] = json!(60);
                }
                if has("session_dir=%2Fzero") {
                    sample["usage"]["output_tokens"] = json!(0);
                }
                if has("session_dir=%2Fmissing") {
                    sample["usage"] = Value::Null;
                }
                ("200 OK", json!({"requests":[sample]}))
            };
            if latest {
                count.fetch_add(1, Ordering::SeqCst);
            }
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Api {
        origin,
        requests,
        fail,
    }
}

fn reply_ledger(mut stream: TcpStream, model: &str, output: u64) {
    let body = json!({"requests":[{"origin":"direct","status":"completed",
        "model":{"provider":"fixture","model":model},
        "started_at_ms":1000,"finished_at_ms":2000,"usage":{"output_tokens":output}}]})
    .to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

struct Process {
    child: Child,
    input: ChildStdin,
    messages: Receiver<Value>,
}

impl Process {
    fn start(origin: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_tps"))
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
        let input = child.stdin.take().unwrap();
        let mut process = Self {
            child,
            input,
            messages,
        };
        process.send(
            json!({"type":"hello","protocol":1,"features":["session.state_only.v1"],
            "workspace":"/fixture","server":{"origin":origin,"token":"fixture"}}),
        );
        process
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").unwrap();
    }

    fn render(&mut self, view: &str, surface: &str, session: Option<&str>) {
        self.send(json!({"type":"render","context":"fixture","view":view,"surface":surface,"session_dir":session}));
    }

    fn read(&self, mut predicate: impl FnMut(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let message = self
                .messages
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("extension response");
            if predicate(&message) {
                return message;
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn exact_rate_popup_session_switch_missing_and_automatic_refresh_failure() {
    let api = serve();
    let mut process = Process::start(&api.origin);
    process.render("badge", "badge", None);
    let badge = process.read(|m| m["view"] == "badge");
    assert_eq!(badge["face"]["text"], "— TPS");
    assert_eq!(badge["hidden"], true);
    assert_eq!(api.requests.load(Ordering::SeqCst), 0);
    process.render("badge", "badge", Some("/a"));
    let badge = process.read(|m| m["face"]["text"] == "60 TPS");
    assert_eq!(badge["title"], "TPS последнего запроса");
    assert_eq!(badge["lines"], json!([]));
    process.render("popup", "popup", Some("/a"));
    let popup =
        process.read(|m| m["view"] == "popup" && m.to_string().contains("В среднем · 60 TPS"));
    assert!(
        popup["root"]["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|node| node["type"] == "text")
    );
    let body = popup.to_string();
    assert_eq!(popup["root"]["children"][1]["single_line"], true);
    for text in [
        "60 TPS",
        "fixture/model",
        "120 токенов · 2,0\u{a0}с",
        "В среднем · 60 TPS",
    ] {
        assert!(body.contains(text), "missing {text}");
    }
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
    process.render("badge", "badge", Some("/b"));
    let badge = process.read(|m| m["session_dir"] == "/b");
    assert_eq!(badge["face"]["text"], "30 TPS");
    process.render("badge", "badge", Some("/zero"));
    let badge = process.read(|m| m["session_dir"] == "/zero");
    assert_eq!(badge["face"]["text"], "0 TPS");
    assert_eq!(badge["hidden"], false);
    process.render("badge", "badge", Some("/missing"));
    let badge = process.read(|m| m["session_dir"] == "/missing");
    assert_eq!(badge["face"]["text"], "— TPS");
    assert_eq!(badge["hidden"], true);
    assert_eq!(badge["title"], "Нет данных TPS");
    assert_eq!(badge["lines"], json!([]));
    process.render("badge", "badge", Some("/a"));
    process.read(|m| m["face"]["text"] == "60 TPS");
    api.fail.store(true, Ordering::SeqCst);
    process
        .send(json!({"type":"event","context":"fixture","event":"run_settled","session_dir":"/a"}));
    let badge =
        process.read(|m| m["face"]["text"] == "— TPS" && m["title"] == "Не удалось получить TPS");
    assert_eq!(badge["lines"], json!([]));
    assert_eq!(badge["hidden"], false);
    process.render("failure", "popup", Some("/a"));
    let popup = process.read(|m| m["view"] == "failure");
    assert!(popup.to_string().contains("fixture failure"));
}

#[test]
fn session_reopen_during_settings_marks_the_next_live_view_due_without_reading() {
    let api = serve();
    let mut process = Process::start(&api.origin);
    process.render("slot", "popup", Some("/a"));
    process.read(|m| m["root"]["children"][0]["text"] == "Последний · 60 TPS");
    process.render("slot", "page", Some("/a"));
    process.read(|m| m["view"] == "slot" && m["root"]["children"][0]["type"] != "text");
    api.fail.store(true, Ordering::SeqCst);
    process.send(
        json!({"type":"event","context":"fixture","event":"session_opened","session_dir":"/a"}),
    );
    process.render("settings", "page", Some("/a"));
    process.read(|m| m["view"] == "settings");
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
    process.render("slot", "popup", Some("/a"));
    process.read(|m| m["view"] == "slot" && m.to_string().contains("fixture failure"));
    assert_eq!(api.requests.load(Ordering::SeqCst), 2);
    api.fail.store(false, Ordering::SeqCst);
    process
        .send(json!({"type":"event","context":"fixture","event":"run_settled","session_dir":"/a"}));
    process
        .read(|m| m["view"] == "slot" && m["root"]["children"][0]["text"] == "Последний · 60 TPS");
    assert_eq!(api.requests.load(Ordering::SeqCst), 3);
}

#[test]
fn state_updates_and_extra_surfaces_do_not_refetch_usage_but_settlement_does() {
    let api = serve();
    let mut process = Process::start(&api.origin);
    process.render("badge", "badge", Some("/a"));
    process.read(|m| m["face"]["text"] == "60 TPS");
    for _ in 0..8 {
        process.send(json!({"type":"session_update","context":"fixture","session_dir":"/a",
            "update":{"type":"state","state":{"execution":{"active":{"run_id":"r","status":"running"}}}}}));
    }
    process.render("popup", "popup", Some("/a"));
    process.read(|m| m["view"] == "popup");
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
    process
        .send(json!({"type":"event","context":"fixture","event":"run_settled","session_dir":"/a"}));
    // A new view acts as a response barrier even when unchanged badge trees are deduplicated.
    process.render("after", "popup", Some("/a"));
    process.read(|m| m["view"] == "after");
    assert_eq!(api.requests.load(Ordering::SeqCst), 2);
    process.send(json!({"type":"session_update","context":"fixture","session_dir":"/a",
        "update":{"type":"state","state":{"config":{"model":{"provider":"fixture","name":"other"}},"execution":{"active":null}}}}));
    let badge = process.read(|m| m["view"] == "badge" && m["face"]["text"] == "— TPS");
    assert_eq!(badge["title"], "Нет данных TPS");
    assert_eq!(badge["hidden"], true);
    assert_eq!(api.requests.load(Ordering::SeqCst), 3);
}

#[test]
fn interleaved_windows_and_unaddressed_popup_keep_their_own_samples() {
    let api = serve();
    let mut process = Process::start(&api.origin);
    for (window, session, view, label, reads) in [
        ("left", Some("/a"), "left-first", "60 TPS", 1),
        ("right", Some("/b"), "right-first", "30 TPS", 2),
        ("empty", None, "no-session", "— TPS", 2),
        ("left", Some("/a"), "left-again", "60 TPS", 2),
        ("shared", Some("/b"), "shared-right", "30 TPS", 2),
    ] {
        process.send(
            json!({"type":"render", "context":window, "session_dir":session,
            "view":view, "surface":"popup"}),
        );
        let reply = process.read(|m| m["view"] == view);
        assert_eq!(
            reply["root"]["children"][0]["text"],
            format!("Последний · {label}")
        );
        assert_eq!(api.requests.load(Ordering::SeqCst), reads);
    }
}

#[test]
fn slow_session_average_preserves_live_updates_and_discards_an_old_model_reply() {
    let (send, ledger) = mpsc::channel();
    let api = serve_with_ledger(Some(send));
    let mut process = Process::start(&api.origin);
    let state = |model: &str, rate: f64| {
        json!({"config":{"model":{"provider":"fixture","name":model}},
            "activity":{"running_runs":1},
            "generation_metrics":{"model":{"provider":"fixture","model":model},
                "live_tps":rate,"ttft_ms_sum":1200,"ttft_samples":2}})
    };
    let update = |model, rate| {
        json!({"type":"session_update","context":"fixture","session_dir":"/a",
            "update":{"type":"state","state":state(model,rate)}})
    };
    process.send(
        json!({"type":"session_snapshot","context":"fixture","session_dir":"/a",
        "entries":[],"state":state("model",42.)}),
    );
    process.render("badge", "badge", Some("/a"));
    process.render("popup", "popup", Some("/a"));
    let old = ledger.recv_timeout(Duration::from_secs(2)).unwrap();
    let first = process.read(|m| m["view"] == "popup");
    assert!(first.to_string().contains("Сейчас ≈42 TPS"), "{first}");
    assert!(first.to_string().contains("600\u{a0}мс"), "{first}");

    process.send(update("model", 43.));
    let (mut popup_updated, mut badge_updated) = (false, false);
    process.read(|m| {
        popup_updated |= m["view"] == "popup" && m.to_string().contains("Сейчас ≈43 TPS");
        badge_updated |= m["view"] == "badge" && m["face"]["text"] == "≈43 TPS";
        popup_updated && badge_updated
    });
    process.render("sibling", "popup", Some("/a"));
    process.read(|m| m["view"] == "sibling" && m.to_string().contains("Сейчас ≈43 TPS"));
    assert!(matches!(
        ledger.recv_timeout(Duration::from_millis(200)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    process.send(update("other", 17.));
    let current = ledger.recv_timeout(Duration::from_secs(2)).unwrap();
    process.read(|m| m["view"] == "popup" && m.to_string().contains("Сейчас ≈17 TPS"));
    // Include a row for the current model in the obsolete reply. Filtering
    // rows by model alone would display 310 TPS from the discarded request.
    reply_ledger(old, "other", 310);
    reply_ledger(current, "other", 90);
    let (mut popup_updated, mut sibling_updated) = (false, false);
    process.read(|m| {
        let text = m.to_string();
        assert!(!text.contains("В среднем · 310 TPS"), "{m}");
        if text.contains("В среднем · 90 TPS") {
            assert!(text.contains("Сейчас ≈17 TPS"), "{m}");
            popup_updated |= m["view"] == "popup";
            sibling_updated |= m["view"] == "sibling";
        }
        popup_updated && sibling_updated
    });
}

#[test]
fn releasing_popup_to_settings_does_not_publish_a_late_session_average() {
    let (send, ledger) = mpsc::channel();
    let api = serve_with_ledger(Some(send));
    let mut process = Process::start(&api.origin);
    process.render("slot", "popup", Some("/a"));
    let stale = ledger.recv_timeout(Duration::from_secs(2)).unwrap();
    process.read(|m| m["view"] == "slot" && m.to_string().contains("Последний · 60 TPS"));
    process.render("slot", "page", Some("/a"));
    process.read(|m| m["view"] == "slot" && m["root"]["children"][0]["type"] != "text");
    reply_ledger(stale, "model", 310);
    assert!(matches!(
        ledger.recv_timeout(Duration::from_millis(200)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert!(
        process
            .messages
            .try_iter()
            .all(|m| { !m.to_string().contains("В среднем") })
    );
    process
        .send(json!({"type":"event","context":"fixture","event":"run_settled","session_dir":"/a"}));
    process.render("slot", "popup", Some("/a"));
    reply_ledger(
        ledger.recv_timeout(Duration::from_secs(2)).unwrap(),
        "model",
        60,
    );
    process.read(|m| {
        let text = m.to_string();
        assert!(!text.contains("В среднем · 310 TPS"), "{m}");
        m["view"] == "slot" && text.contains("В среднем · 60 TPS")
    });
}
