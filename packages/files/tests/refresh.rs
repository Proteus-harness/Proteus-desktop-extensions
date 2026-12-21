//! An app-server event must invalidate both layers of the document cache.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[test]
fn settled_run_does_not_republish_cached_file_bytes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let updated = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let server = {
        let (updated, reads) = (Arc::clone(&updated), Arc::clone(&reads));
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let mut socket = connection.unwrap();
                let mut req = BufReader::new(&mut socket);
                let mut first = String::new();
                req.read_line(&mut first).unwrap();
                let mut line = String::new();
                while req.read_line(&mut line).unwrap() != 0 && !line.trim().is_empty() {
                    line.clear();
                }
                let body = if first.starts_with("GET /workspace/file?") {
                    assert!(first.contains("path=notes.rs"), "{first}");
                    reads.fetch_add(1, Ordering::SeqCst);
                    let text = if updated.load(Ordering::SeqCst) {
                        "fresh bytes"
                    } else {
                        "before the run"
                    };
                    json!({"text":text})
                } else if first.starts_with("GET /workspace/changes") {
                    json!({"repository":false,"entries":[]})
                } else {
                    panic!("unexpected read: {first}");
                };
                let body = body.to_string();
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                if reads.load(Ordering::SeqCst) >= 2 {
                    break;
                }
            }
        })
    };

    let mut process = Command::new(env!("CARGO_BIN_EXE_files"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = process.stdin.take().unwrap();
    let output = process.stdout.take().unwrap();
    let (send, frames) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if send
                .send(serde_json::from_str::<Value>(&line).unwrap())
                .is_err()
            {
                break;
            }
        }
    });

    let mut write = |frame: Value| writeln!(input, "{frame}").unwrap();
    write(json!({"type":"hello","protocol":1,"server":{"origin":origin,"token":"fixture"}}));
    write(
        json!({"type":"render","context":"window","session_dir":"/fixture",
                 "view":"doc","surface":"document","argument":"notes.rs"}),
    );
    let read_source = || {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let frame = frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            assert_eq!(frame["view"], "doc");
            if let Some(children) = frame["root"]["children"].as_array()
                && let Some(code) = children.iter().find(|node| node["type"] == "code")
            {
                return code["text"].as_str().unwrap().to_owned();
            }
        }
    };
    assert_eq!(read_source(), "before the run");
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    updated.store(true, Ordering::SeqCst);
    write(
        json!({"type":"event","context":"window","session_dir":"/fixture",
                 "event":"run_settled","document":"notes.rs"}),
    );
    assert_eq!(read_source(), "fresh bytes");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    drop(input);
    assert!(process.wait().unwrap().success());
    server.join().unwrap();
}
