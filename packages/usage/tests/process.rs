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

        let mut child = Command::new(env!("CARGO_BIN_EXE_usage"))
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
        fixture.send(json!({"type":"hello", "protocol":1, "workspace":"/fixture",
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

fn ledger(input: u32) -> String {
    json!({"requests":[{"usage":{"input_tokens":input}}]}).to_string()
}

#[test]
fn switching_sessions_cancels_the_previous_ledger_without_holding_the_input_loop() {
    let mut ext = Fixture::start();
    ext.render("slot", "popup", "/a");
    let old = ext.request("/usage?session_dir=%2Fa");
    ext.read(|frame| frame["view"] == "slot" && frame.to_string().contains("Вход —"));

    ext.render("slot", "page", "/b");
    ext.read(|frame| frame["view"] == "slot" && frame.to_string().contains("Длина чисел"));
    ext.no_request(Duration::from_millis(100));

    ext.render("slot", "popup", "/b");
    let current = ext.request("/usage?session_dir=%2Fb");
    reply(old, "200 OK", &ledger(71));
    reply(current, "200 OK", &ledger(92));
    ext.read(|frame| {
        assert!(!frame.to_string().contains("Вход 71"), "{frame}");
        frame["view"] == "slot" && frame.to_string().contains("Вход 92")
    });
}

#[test]
fn malformed_usage_keeps_confirmed_totals_and_limits_retries() {
    let mut ext = Fixture::start();
    ext.render("usage", "popup", "/a");
    reply(
        ext.request("/usage?session_dir=%2Fa"),
        "200 OK",
        &ledger(80),
    );
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 80"));

    let settled =
        json!({"type":"event", "context":"window", "event":"run_settled", "session_dir":"/a"});
    ext.send(settled.clone());
    reply(ext.request("/usage?session_dir=%2Fa"), "200 OK", "{");

    // A mounted sibling sees the last confirmed reading while the worker
    // processes the broken ledger. Repeated renders cannot bypass backoff.
    ext.render("sibling", "popup", "/a");
    ext.read(|frame| frame["view"] == "sibling" && frame.to_string().contains("Вход 80"));
    ext.no_request(Duration::from_millis(1200));
    ext.send(settled);
    ext.no_request(Duration::from_millis(250));

    let (_, next) = ext
        .requests
        .recv_timeout(Duration::from_secs(5))
        .expect("scheduled retry");
    reply(next, "200 OK", &ledger(93));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 93"));
}

#[test]
fn visible_totals_advance_without_waiting_for_run_settled() {
    let mut ext = Fixture::start();
    ext.render("usage", "popup", "/a");
    let path = "/usage?session_dir=%2Fa";
    reply(ext.request(path), "200 OK", &ledger(15));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 15"));
    let (url, next) = ext
        .requests
        .recv_timeout(Duration::from_secs(8))
        .expect("live refresh");
    assert_eq!(url, path);
    reply(next, "200 OK", &ledger(73));
    ext.read(|frame| frame["view"] == "usage" && frame.to_string().contains("Вход 73"));
}
