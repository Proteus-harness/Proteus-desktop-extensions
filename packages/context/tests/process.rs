//! Exercises the real protocol loop with an explicitly gated local API.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use proteus_extension::{Value, json};

const WAIT: Duration = Duration::from_secs(4);

type Request = (String, TcpStream);

struct Fixture {
    child: Child,
    input: ChildStdin,
    frames: Receiver<Value>,
    requests: Receiver<Request>,
}

impl Fixture {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (arrived, requests) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                stream.set_read_timeout(Some(WAIT)).unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap().to_owned();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                if arrived.send((path, reader.into_inner())).is_err() {
                    break;
                }
            }
        });

        let mut child = Command::new(env!("CARGO_BIN_EXE_context"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        let (sender, frames) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if sender.send(line.parse().unwrap()).is_err() {
                    break;
                }
            }
        });

        let input = child.stdin.take().unwrap();
        let mut fixture = Self {
            child,
            input,
            frames,
            requests,
        };
        fixture.send(json!({"type":"hello", "protocol":4, "workspace":"/fixture",
            "server":{"origin":origin, "token":"fixture"}}));
        fixture
    }

    fn send(&mut self, frame: Value) {
        writeln!(self.input, "{frame}").unwrap();
    }

    fn render(&mut self, view: &str, surface: &str, session: &str) {
        self.send(json!({"type":"render", "context":"window", "view":view,
            "surface":surface, "session_dir":session}));
    }

    fn request(&self, expected: &str) -> TcpStream {
        let (path, stream) = self.requests.recv_timeout(WAIT).expect("API request");
        assert_eq!(path, expected);
        stream
    }

    fn read(&self, mut matches: impl FnMut(&Value) -> bool) -> Value {
        let end = Instant::now() + WAIT;
        loop {
            let frame = self
                .frames
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .expect("extension frame");
            if matches(&frame) {
                return frame;
            }
        }
    }

    fn no_request(&self, wait: Duration) {
        assert!(matches!(
            self.requests.recv_timeout(wait),
            Err(RecvTimeoutError::Timeout)
        ));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn reply(mut stream: TcpStream, status: &str, body: &str) {
    write!(stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()).unwrap();
}

impl Fixture {
    fn hint(&mut self, used: u32, initial: bool) {
        let state = json!({"context":{"used":used, "max":100}});
        if initial {
            self.send(
                json!({"type":"session_snapshot", "context":"window", "session_dir":"/a",
                "entries":[], "state":state}),
            );
        } else {
            self.send(
                json!({"type":"session_update", "context":"window", "session_dir":"/a",
                "update":{"type":"state", "state":state}}),
            );
        }
    }
}

const COMPACT: &str = "/context?view=usage&session_dir=%2Fa";
const FULL: &str = "/context?session_dir=%2Fa";

fn reading(used: u32) -> String {
    json!({"latest_usage":{"actual":{"input_tokens":used},"max_input_tokens":100}}).to_string()
}

#[test]
fn new_usage_replaces_inflight_reads_and_rebinding_stops_the_popup() {
    let mut ext = Fixture::start();
    ext.hint(10, true);
    ext.render("slot", "popup", "/a");
    let first = ext.request(COMPACT);
    ext.read(|frame| frame["view"] == "slot" && frame["root"]["type"] == "loading");

    ext.hint(20, false);
    let second = ext.request(COMPACT);
    ext.hint(30, false);
    let current = ext.request(COMPACT);
    reply(first, "200 OK", &reading(10));
    reply(second, "200 OK", &reading(20));
    reply(current, "200 OK", &reading(30));
    ext.read(|frame| {
        let text = frame.to_string();
        assert!(
            !text.contains("Занято 10 /") && !text.contains("Занято 20 /"),
            "{frame}"
        );
        frame["view"] == "slot" && text.contains("Занято 30 /")
    });

    ext.hint(40, false);
    let closed = ext.request(COMPACT);
    ext.render("slot", "page", "/a");
    ext.read(|frame| frame["view"] == "slot" && frame["root"]["type"] != "loading");
    reply(closed, "200 OK", &reading(40));
    ext.no_request(Duration::from_millis(200));
    assert!(
        ext.frames
            .try_iter()
            .all(|frame| !frame.to_string().contains("Занято 40 /"))
    );
}

#[test]
fn slow_full_report_does_not_restart_the_expired_compact_probe() {
    let mut ext = Fixture::start();
    ext.hint(10, true);
    ext.render("popup", "popup", "/a");
    reply(ext.request(COMPACT), "404 Not Found", "{}");
    let full = ext.request(FULL);
    ext.no_request(Duration::from_millis(1150));
    ext.render("second", "popup", "/a");
    ext.read(|frame| frame["view"] == "second" && frame["root"]["type"] == "loading");
    ext.no_request(Duration::from_millis(150));
    reply(full, "200 OK", r#"{"history":{"estimated_tokens":44}}"#);
    ext.read(|frame| {
        frame["view"] == "popup" && frame.to_string().contains("Оценка истории чата: 44")
    });
}

#[test]
fn context_error_backs_off_and_retry_button_starts_a_fresh_read() {
    let mut ext = Fixture::start();
    ext.hint(10, true);
    ext.render("popup", "popup", "/a");
    reply(
        ext.request(COMPACT),
        "500 Internal Server Error",
        r#"{"error":"fixture failure"}"#,
    );
    ext.read(|frame| frame["view"] == "popup" && frame.to_string().contains("Повторить"));
    ext.hint(20, false);
    ext.no_request(Duration::from_millis(1200));

    ext.send(json!({"type":"action", "context":"window", "view":"popup", "action":"refresh"}));
    reply(ext.request(COMPACT), "200 OK", &reading(20));
    ext.read(|frame| frame["view"] == "popup" && frame.to_string().contains("Занято 20 /"));
}
