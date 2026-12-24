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
    serve_with_delays(ledger, None)
}

fn serve_with_delays(
    ledger: Option<mpsc::Sender<TcpStream>>,
    latest_replies: Option<mpsc::Sender<TcpStream>>,
) -> Api {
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
            if latest && let Some(replies) = &latest_replies {
                count.fetch_add(1, Ordering::SeqCst);
                if replies.send(stream).is_err() {
                    break;
                }
                continue;
            }
            let (status, body) = if has("session_dir=%2Fdenied") {
                ("401 Unauthorized", json!({"error":"fixture denied"}))
            } else if failure.load(Ordering::SeqCst) {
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

#[test]
fn only_changed_projected_state_republishes_mounted_tps_views() {
    // No API server keeps the frame count independent of timers and reads.
    let mut process = Process::start("");
    let state = |rate, running, draft: &str| {
        json!({
            "config":{"model":{"provider":"fixture","name":"model"}},
            "activity":{"running_runs":running},
            "generation_metrics":{
                "model":{"provider":"fixture","model":"model"},
                "live_tps":rate,"ttft_ms_sum":1200,"ttft_samples":2
            },
            "pending":{"queued_user_messages":[{"text":draft}]}
        })
    };
    let update = |state| {
        json!({"type":"session_update","context":"fixture","session_dir":"/a",
               "update":{"type":"state","state":state}})
    };
    process.send(
        json!({"type":"session_snapshot","context":"fixture","session_dir":"/a",
                       "entries":[],"state":state(42,1,"initial")}),
    );
    process.render("badge", "badge", Some("/a"));
    process.read(|m| m["view"] == "badge" && m["face"]["text"] == "≈42 TPS");
    process.render("details", "popup", Some("/a"));
    process.read(|m| m["view"] == "details" && m.to_string().contains("≈42 TPS"));

    for i in 0..128 {
        process.send(update(state(42, 1, &format!("queued draft {i}"))));
    }
    // A changed metric is an ordered real-output fence for the ignored inputs.
    process.send(update(state(43, 1, "changed")));
    let (mut unchanged, mut badge, mut popup) = (0, false, false);
    process.read(|m| {
        let widget = m.to_string();
        unchanged += usize::from(widget.contains("≈42 TPS"));
        badge |= m["view"] == "badge" && m["face"]["text"] == "≈43 TPS";
        popup |= m["view"] == "details" && widget.contains("≈43 TPS");
        badge && popup
    });
    assert_eq!(
        unchanged, 0,
        "unrelated updates republished identical TPS views"
    );

    process.send(update(state(43, 0, "idle")));
    let idle = process.read(|m| m["view"] == "badge");
    assert_eq!(idle["face"]["text"], "— TPS");
    assert_eq!(idle["hidden"], true);
}

#[test]
fn live_tps_jitter_within_both_display_precisions_does_not_republish_widgets() {
    let mut process = Process::start_with("", &["session.state_only.v1", "preferences.visual.v1"]);
    process.send(json!({"type":"context","context":"decimal","session_dir":"/a",
        "window_visual":{"revision":1,"preferences":{"precision":"decimal"}}}));
    let state = |rate| json!({
        "config":{"model":{"provider":"fixture","name":"model"}},
        "activity":{"running_runs":1},
        "generation_metrics":{"model":{"provider":"fixture","model":"model"},
            "live_tps":rate,"ttft_ms_sum":1200,"ttft_samples":2}
    });
    let update = |state| json!({"type":"session_update","context":"fixture","session_dir":"/a",
        "update":{"type":"state","state":state}});
    process.send(json!({"type":"session_snapshot","context":"fixture","session_dir":"/a",
        "entries":[],"state":state(42.21)}));
    process.render("whole", "badge", Some("/a"));
    process.read(|f| f["view"] == "whole" && f["face"]["text"] == "≈42 TPS");
    process.send(json!({"type":"render","context":"decimal","view":"precise",
                       "surface":"popup","session_dir":"/a"}));
    process.read(|f| f["view"] == "precise" && f.to_string().contains("≈42,2 TPS"));

    for i in 0..64 {
        process.send(update(state(if i % 2 == 0 { 42.22 } else { 42.23 })));
    }
    // The decimal window crosses a label boundary before the whole one.
    process.send(update(state(42.26)));
    let mut duplicate = 0;
    process.read(|f| {
        let text = f.to_string();
        if f["view"] == "precise" && text.contains("≈42,2 TPS") {
            duplicate += 1;
        }
        f["view"] == "precise" && text.contains("≈42,3 TPS")
    });
    assert_eq!(duplicate, 0, "unchanged visible TPS was republished");

    process.send(update(state(42.51)));
    process.read(|f| f["view"] == "whole" && f["face"]["text"] == "≈43 TPS");
}

impl Process {
    fn start(origin: &str) -> Self {
        Self::start_with(origin, &["session.state_only.v1"])
    }

    fn start_with(origin: &str, features: &[&str]) -> Self {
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
            json!({"type":"hello","protocol":1,"features":features,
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
fn tps_tracks_activity_signals_not_active_run_details_or_positive_counts() {
    let mut process = Process::start("");
    let state = |rate, running, active| {
        json!({
            "config":{"model":{"provider":"fixture","name":"model"}},
            "execution":{"active":active},
            "activity":{"running_runs":running},
            "generation_metrics":{
                "model":{"provider":"fixture","model":"model"},
                "live_tps":rate,"ttft_ms_sum":1200,"ttft_samples":2
            }
        })
    };
    let update = |state| {
        json!({"type":"session_update","context":"fixture","session_dir":"/a",
               "update":{"type":"state","state":state}})
    };
    let active = |status| {
        json!({
            "run_id":"run", "options":{"operation":"fixture"}, "status":status, "error":null
        })
    };
    process.send(
        json!({"type":"session_snapshot","context":"fixture","session_dir":"/a",
                       "entries":[],"state":state(42,1,active("running"))}),
    );
    process.render("badge", "badge", Some("/a"));
    process.read(|m| m["view"] == "badge" && m["face"]["text"] == "≈42 TPS");
    process.render("popup", "popup", Some("/a"));
    process.read(|m| m["view"] == "popup" && m.to_string().contains("≈42 TPS"));

    // Cancellation metadata can change while the run is still active. Other
    // concurrent requests change the count without changing whether work exists.
    for i in 0..32 {
        let status = if i % 2 == 0 {
            "cancel_requested"
        } else {
            "running"
        };
        if i < 16 {
            process.send(update(state(42, 1, active(status))));
        } else {
            process.send(update(state(
                42,
                if i % 2 == 0 { 2 } else { 1 },
                active("running"),
            )));
        }
    }
    process.send(update(state(43, 1, active("running"))));
    let (mut repeated, mut badge, mut popup) = (0, false, false);
    process.read(|m| {
        let frame = m.to_string();
        repeated += usize::from(frame.contains("≈42 TPS"));
        badge |= m["view"] == "badge" && m["face"]["text"] == "≈43 TPS";
        popup |= m["view"] == "popup" && frame.contains("≈43 TPS");
        badge && popup
    });
    assert_eq!(
        repeated, 0,
        "metadata emitted {repeated} duplicate live frames"
    );

    process.send(update(state(43, 0, Value::Null)));
    let idle = process.read(|m| m["view"] == "badge");
    assert_eq!(idle["face"]["text"], "— TPS");
    assert_eq!(idle["hidden"], true);
    process.send(update(state(44, 4, Value::Null)));
    process.read(|m| m["view"] == "badge" && m["face"]["text"] == "≈44 TPS");
    process.send(update(state(45, 0, active("running"))));
    process.read(|m| m["view"] == "badge" && m["face"]["text"] == "≈45 TPS");
}

#[test]
fn held_latest_request_does_not_block_settings_or_duplicate_the_read() {
    let (ready, pending) = mpsc::channel();
    let api = serve_with_delays(None, Some(ready));
    let mut process = Process::start(&api.origin);
    process.render("badge", "badge", Some("/a"));
    let held = pending.recv_timeout(Duration::from_secs(2)).unwrap();
    process.render("settings", "page", Some("/a"));
    process.read(|m| m["view"] == "settings");
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
    reply_ledger(held, "model", 120);
    process.read(|m| m["view"] == "badge" && m["face"]["text"] == "120 TPS");
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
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
    let popup = process.read(|m| m["view"] == "popup" && m.to_string().contains("AVG · 60 TPS"));
    assert!(
        popup["root"]["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|node| node["type"] == "text")
    );
    let body = popup.to_string();
    assert!(!body.contains("fixture/model") && !body.contains("токенов"));
    for text in ["60 TPS", "AVG · 60 TPS"] {
        assert!(body.contains(text), "missing {text}");
    }
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
    process.render("badge", "badge", Some("/b"));
    let badge = process.read(|m| m["session_dir"] == "/b" && m["face"]["text"] == "30 TPS");
    assert_eq!(badge["face"]["text"], "30 TPS");
    process.render("badge", "badge", Some("/zero"));
    let badge = process.read(|m| m["session_dir"] == "/zero" && m["face"]["text"] == "0 TPS");
    assert_eq!(badge["face"]["text"], "0 TPS");
    assert_eq!(badge["hidden"], false);
    process.render("badge", "badge", Some("/missing"));
    let badge = process.read(|m| m["session_dir"] == "/missing" && m["title"] == "Нет данных TPS");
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
fn idle_tps_recovers_from_transient_http_failure_without_a_run_event() {
    let api = serve();
    api.fail.store(true, Ordering::SeqCst);
    let mut process = Process::start(&api.origin);
    process.render("badge", "badge", Some("/a"));
    process.read(|m| m["view"] == "badge" && m["title"] == "Не удалось получить TPS");
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
    api.fail.store(false, Ordering::SeqCst);

    let recovered = process.read(|m| m["view"] == "badge" && m["face"]["text"] == "60 TPS");
    assert_eq!(recovered["title"], "TPS последнего запроса");
    assert_eq!(api.requests.load(Ordering::SeqCst), 2);
}

#[test]
fn idle_tps_does_not_retry_an_http_client_refusal() {
    let api = serve();
    let mut process = Process::start(&api.origin);
    process.render("badge", "badge", Some("/denied"));
    process.read(|m| m["view"] == "badge" && m["title"] == "Не удалось получить TPS");
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);

    std::thread::sleep(Duration::from_millis(2250));
    process.render("popup", "popup", Some("/denied"));
    process.read(|m| m["view"] == "popup" && m.to_string().contains("fixture denied"));
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
}

#[test]
fn session_reopen_during_settings_marks_the_next_live_view_due_without_reading() {
    let api = serve();
    let mut process = Process::start(&api.origin);
    process.render("slot", "popup", Some("/a"));
    process.read(|m| m["root"]["children"][0]["text"] == "60 TPS");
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
    process.read(|m| m["view"] == "slot" && m["root"]["children"][0]["text"] == "60 TPS");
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
    // A new view may show the previous sample while the refresh is in flight.
    // Observe the actual second GET rather than assuming the first frame was settled.
    process.render("after", "popup", Some("/a"));
    process.read(|m| m["view"] == "after");
    let deadline = Instant::now() + Duration::from_secs(2);
    while api.requests.load(Ordering::SeqCst) < 2 {
        assert!(
            Instant::now() < deadline,
            "settlement did not refresh latest TPS"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(api.requests.load(Ordering::SeqCst), 2);
    process.send(json!({"type":"session_update","context":"fixture","session_dir":"/a",
        "update":{"type":"state","state":{"config":{"model":{"provider":"fixture","name":"other"}},"execution":{"active":null}}}}));
    let badge = process.read(|m| m["view"] == "badge" && m["title"] == "Нет данных TPS");
    assert_eq!(badge["face"]["text"], "— TPS");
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
        let reply =
            process.read(|m| m["view"] == view && m["root"]["children"][0]["text"] == label);
        assert_eq!(reply["root"]["children"][0]["text"], format!("{label}"));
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
    assert!(first.to_string().contains("≈42 TPS"), "{first}");
    assert!(first.to_string().contains("600\u{a0}мс"), "{first}");

    process.send(update("model", 43.));
    let (mut popup_updated, mut badge_updated) = (false, false);
    process.read(|m| {
        popup_updated |= m["view"] == "popup" && m.to_string().contains("≈43 TPS");
        badge_updated |= m["view"] == "badge" && m["face"]["text"] == "≈43 TPS";
        popup_updated && badge_updated
    });
    process.render("sibling", "popup", Some("/a"));
    process.read(|m| m["view"] == "sibling" && m.to_string().contains("≈43 TPS"));
    assert!(matches!(
        ledger.recv_timeout(Duration::from_millis(200)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    process.send(update("other", 17.));
    let current = ledger.recv_timeout(Duration::from_secs(2)).unwrap();
    process.read(|m| m["view"] == "popup" && m.to_string().contains("≈17 TPS"));
    // Include a row for the current model in the obsolete reply. Filtering
    // rows by model alone would display 310 TPS from the discarded request.
    reply_ledger(old, "other", 310);
    reply_ledger(current, "other", 90);
    let (mut popup_updated, mut sibling_updated) = (false, false);
    process.read(|m| {
        let text = m.to_string();
        assert!(!text.contains("AVG · 310 TPS"), "{m}");
        if text.contains("AVG · 90 TPS") {
            assert!(text.contains("≈17 TPS"), "{m}");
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
    process.read(|m| m["view"] == "slot" && m.to_string().contains("60 TPS"));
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
            .all(|m| { !m.to_string().contains("AVG") })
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
        assert!(!text.contains("AVG · 310 TPS"), "{m}");
        m["view"] == "slot" && text.contains("AVG · 60 TPS")
    });
}

#[test]
fn unmeasured_latest_does_not_hide_the_average_of_earlier_measured_requests() {
    let (send, ledger) = mpsc::channel();
    let api = serve_with_ledger(Some(send));
    let mut process = Process::start(&api.origin);
    process.send(json!({
        "type":"session_snapshot","context":"fixture","session_dir":"/missing",
        "entries":[],"state":{"config":{"model":{"provider":"fixture","name":"model"}}}
    }));
    process.render("badge", "badge", Some("/missing"));
    let badge = process.read(|m| m["view"] == "badge" && m["title"] == "Нет данных TPS");
    assert_eq!(badge["face"]["text"], "— TPS");
    assert!(matches!(ledger.try_recv(), Err(mpsc::TryRecvError::Empty)));

    let reason = "Провайдер не сообщил число выходных токенов.";
    process.render("popup", "popup", Some("/missing"));
    process.read(|m| m["view"] == "popup" && m.to_string().contains(reason));
    let mut stream = ledger
        .recv_timeout(Duration::from_secs(2))
        .expect("a missing latest measurement must not suppress the historical ledger");
    process.render("sibling", "popup", Some("/missing"));
    process.read(|m| m["view"] == "sibling" && m.to_string().contains(reason));
    assert!(matches!(ledger.try_recv(), Err(mpsc::TryRecvError::Empty)));

    let request = |model: &str, done, tokens: Value| {
        json!({"origin":"direct","status":"completed","model":{"provider":"fixture","model":model},
            "started_at_ms":1000,"finished_at_ms":done,"usage":{"output_tokens":tokens}})
    };
    let body = json!({"requests":[request("model", 2000, json!(90)),
        request("other", 2900, json!(1200)), request("model", 3000, Value::Null)]})
    .to_string();
    write!(stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()).unwrap();
    let (mut popup, mut sibling) = (false, false);
    process.read(|m| {
        let body = m.to_string();
        if body.contains("AVG · 90 TPS") {
            assert!(body.contains(reason));
            assert_eq!(m["root"]["children"][0]["text"], "— TPS");
            popup |= m["view"] == "popup";
            sibling |= m["view"] == "sibling";
        }
        popup && sibling
    });
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
    assert!(matches!(
        ledger.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
}

#[test]
fn idle_popup_retries_a_transient_average_failure_once_without_new_session_events() {
    let (send, ledger) = mpsc::channel();
    let api = serve_with_ledger(Some(send));
    let mut process = Process::start(&api.origin);
    process.render("popup", "popup", Some("/a"));
    let mut first = ledger.recv_timeout(Duration::from_secs(2)).unwrap();
    let body = r#"{"error":"temporary ledger read failure"}"#;
    write!(
        first,
        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    drop(first);
    process.read(|m| m["view"] == "popup" && m.to_string().contains("60 TPS"));
    assert!(matches!(
        ledger.recv_timeout(Duration::from_millis(250)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    let retry = ledger
        .recv_timeout(Duration::from_secs(3))
        .expect("idle popup should retry its average once");
    reply_ledger(retry, "model", 75);
    process.read(|m| m["view"] == "popup" && m.to_string().contains("AVG · 75 TPS"));
    assert!(matches!(
        ledger.recv_timeout(Duration::from_millis(200)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(api.requests.load(Ordering::SeqCst), 1);
}

#[test]
fn idle_popup_rechecks_a_ledger_cache_that_is_not_ready_yet() {
    fn reply_cache_miss(mut stream: TcpStream) {
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnull"
        ).unwrap();
    }

    for publishes_average in [true, false] {
        let (send, ledger) = mpsc::channel();
        let api = serve_with_ledger(Some(send));
        let mut process = Process::start(&api.origin);
        process.render("popup", "popup", Some("/a"));
        reply_cache_miss(ledger.recv_timeout(Duration::from_secs(2)).unwrap());
        process.read(|message| message["view"] == "popup" && message.to_string().contains("60 TPS"));
        let retry = ledger
            .recv_timeout(Duration::from_secs(3))
            .expect("the mounted idle popup needs a wake after a cache miss");
        if publishes_average {
            reply_ledger(retry, "model", 75);
            process.read(|message| message["view"] == "popup"
                && message.to_string().contains("AVG · 75 TPS"));
        } else {
            reply_cache_miss(retry);
        }
        assert!(matches!(
            ledger.recv_timeout(Duration::from_millis(2250)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ), "the second response must settle the background retry");
        assert_eq!(api.requests.load(Ordering::SeqCst), 1, "no extra latest read");
    }
}
