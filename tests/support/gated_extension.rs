//! Test-only transport for Context and Usage processes.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use proteus_extension::{Value, json};

const WAIT: Duration = Duration::from_secs(4);

pub type Request = (String, TcpStream);

pub struct Fixture {
    child: Child,
    input: ChildStdin,
    pub frames: Receiver<Value>,
    pub requests: Receiver<Request>,
}

impl Fixture {
    pub fn start(binary: &str) -> Self {
        Self::with_features(binary, &[])
    }

    pub fn with_features(binary: &str, features: &[&str]) -> Self {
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

        let mut child = Command::new(binary)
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
        fixture.send(
            json!({"type":"hello", "protocol":1, "features":features, "workspace":"/fixture",
            "server":{"origin":origin, "token":"fixture"}}),
        );
        fixture
    }

    pub fn send(&mut self, frame: Value) {
        writeln!(self.input, "{frame}").unwrap();
    }

    pub fn render(&mut self, view: &str, surface: &str, session: &str) {
        self.send(json!({"type":"render", "context":"window", "view":view,
            "surface":surface, "session_dir":session}));
    }

    pub fn request(&self, expected: &str) -> TcpStream {
        let (path, stream) = self.requests.recv_timeout(WAIT).expect("API request");
        assert_eq!(path, expected);
        stream
    }

    pub fn read(&self, mut matches: impl FnMut(&Value) -> bool) -> Value {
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

    pub fn no_request(&self, wait: Duration) {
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

pub fn reply(mut stream: TcpStream, status: &str, body: &str) {
    write!(stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()).unwrap();
}
