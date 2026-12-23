//! Actual protocol/child lifecycle; synthetic content only, no backend/API.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

// Observe exactly the Node processes started by this renderer. Linux's
// /proc/<pid>/task/<tid>/children listing is not available on every runner.
struct NodeTrace(PathBuf);

impl NodeTrace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let temp = std::path::absolute(std::env::temp_dir()).unwrap();
        loop {
            let dir = temp.join(format!(
                "proteus-mermaid-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Self(dir),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create Node trace directory: {error}"),
            }
        }
    }

    fn instrument(&self, command: &mut Command) {
        let wrapper = self.0.join("node");
        fs::write(
            &wrapper,
            r#"#!/bin/sh
printf '%s\n' "$$" >> "$MERMAID_TEST_TRACE" || exit 1
PATH="$MERMAID_TEST_REAL_PATH"
export PATH
exec node "$@"
"#,
        )
        .unwrap();
        fs::set_permissions(wrapper, fs::Permissions::from_mode(0o700)).unwrap();
        let real_path = std::env::var_os("PATH").expect("Node.js must be on PATH");
        let path = std::env::join_paths(
            std::iter::once(self.0.clone()).chain(std::env::split_paths(&real_path)),
        )
        .unwrap();
        command
            .env("PATH", path)
            .env("MERMAID_TEST_REAL_PATH", real_path)
            .env("MERMAID_TEST_TRACE", self.0.join("started"));
    }

    fn started(&self) -> Vec<u32> {
        match fs::read_to_string(self.0.join("started")) {
            Ok(text) => text.lines().map(|pid| pid.parse().unwrap()).collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("read Node trace: {error}"),
        }
    }
}

impl Drop for NodeTrace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

struct Harness {
    child: Child,
    input: Option<ChildStdin>,
    output: Receiver<Value>,
    trace: NodeTrace,
}

impl Harness {
    fn new() -> Self {
        let trace = NodeTrace::new();
        let mut command = Command::new(env!("CARGO_BIN_EXE_mermaid-render"));
        trace.instrument(&mut command);
        let mut child = command
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (send, output) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(value) = serde_json::from_str(&line) else {
                    break;
                };
                if send.send(value).is_err() {
                    break;
                }
            }
        });
        let mut harness = Self {
            child,
            input,
            output,
            trace,
        };
        harness.send(json!({"type":"hello", "protocol":1,
            "features":["surfaces.content.v1","widgets.svg.v1"],
            "server":{"origin":"http://127.0.0.1:1","token":"synthetic-unused"}}));
        harness
    }

    fn send(&mut self, value: Value) {
        let stdin = self.input.as_mut().unwrap();
        writeln!(stdin, "{value}").unwrap();
        stdin.flush().unwrap();
    }

    fn receive(&self) -> Value {
        self.output
            .recv_timeout(Duration::from_secs(8))
            .expect("extension response")
    }

    fn context(&mut self, context: &str, session: &str) {
        self.send(json!({"type":"context", "context":context,
            "workspace":"/synthetic/workspace", "session_dir":session}));
    }

    fn render(&mut self, context: &str, session: &str, view: &str, source: &str) -> Value {
        self.send(
            json!({"type":"render", "context":context, "session_dir":session,
            "view":view, "surface":"content", "content":{
                "language":"mermaid", "source":source, "source_revision":1,
                "context":{"theme":{
                    "foreground":"#eeeeee", "background":"#111111", "muted":"#999999",
                    "border":"#555555", "accent":"#99aaff", "danger":"#ff9999",
                    "surface":"#222222", "surface_alt":"#333333",
                    "font_family":"sans-serif", "font_family_mono":"monospace"
                }}
            }}),
        );
        self.receive()
    }

    fn finish(&mut self) {
        self.input.take();
        wait_until(|| self.child.try_wait().unwrap().is_some());
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.input.take();
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        // Only a failed test reaches the forced path. Terminate only the
        // Child we own; closing its worker pipe also delivers EOF to Node.
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if condition() {
            return;
        }
        assert!(Instant::now() < deadline, "lifecycle condition timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn different_sessions_share_one_worker_and_last_close_and_eof_reap_it() {
    let mut harness = Harness::new();
    harness.context("left", "/synthetic/session-one");
    let rejected = harness.render(
        "left",
        "/synthetic/session-one",
        "too-large",
        &"x".repeat(50_001),
    );
    assert_eq!(rejected["type"], "content_error");
    assert!(harness.trace.started().is_empty(), "worker must be lazy");
    let first = harness.render(
        "left",
        "/synthetic/session-one",
        "first",
        "flowchart LR\n A[Привет]-->B[Мир]",
    );
    assert_eq!(first["type"], "view", "{first}");
    assert_eq!(first["root"]["type"], "svg");
    assert!(first["root"]["source"].as_str().unwrap().contains("Привет"));
    let worker = harness.trace.started();
    assert_eq!(worker.len(), 1);
    assert!(exists(worker[0]));
    harness.context("right", "/synthetic/session-two");
    let second = harness.render(
        "right",
        "/synthetic/session-two",
        "second",
        "sequenceDiagram\n A->>B: Готово",
    );
    assert_eq!(second["type"], "view", "{second}");
    assert_eq!(
        harness.trace.started(),
        worker,
        "one child across session instances"
    );
    harness.send(json!({"type":"close", "view":"first"}));
    let cached = harness.render(
        "right",
        "/synthetic/session-two",
        "second",
        "sequenceDiagram\n A->>B: Готово",
    );
    assert_eq!(cached["root"], second["root"]);
    assert_eq!(
        harness.trace.started(),
        worker,
        "closing one view keeps the shared child"
    );
    assert!(exists(worker[0]));
    harness.send(json!({"type":"close", "view":"second"}));
    wait_until(|| !exists(worker[0]));
    let reopened = harness.render(
        "right",
        "/synthetic/session-two",
        "third",
        "flowchart TB\n A-->B",
    );
    assert_eq!(reopened["type"], "view", "{reopened}");
    let starts = harness.trace.started();
    assert_eq!(starts.len(), 2);
    assert_eq!(&starts[..1], worker.as_slice());
    assert!(exists(starts[1]));
    harness.finish();
    wait_until(|| !exists(starts[1]));
}

#[test]
fn unsupported_mermaid_is_an_addressed_content_error() {
    let mut harness = Harness::new();
    harness.context("left", "/synthetic/session");
    let result = harness.render("left", "/synthetic/session", "bad", "unsupported Привет");
    assert_eq!(result["type"], "content_error", "{result}");
    assert_eq!(result["view"], "bad");
    assert!(
        result["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty())
    );
    let starts = harness.trace.started();
    assert_eq!(starts.len(), 1);
    wait_until(|| !exists(starts[0]));

    // Reuse the same mount after the failed worker has gone. The new worker
    // must answer this request, not replay the failed diagram.
    let recovered = harness.render(
        "left",
        "/synthetic/session",
        "bad",
        "flowchart LR\n A[Fresh]-->B",
    );
    assert_eq!(recovered["type"], "view", "{recovered}");
    assert!(
        recovered["root"]["source"]
            .as_str()
            .unwrap()
            .contains("Fresh")
    );
    let starts = harness.trace.started();
    assert_eq!(starts.len(), 2);
    harness.finish();
    wait_until(|| !exists(starts[1]));
}

#[test]
fn raw_fallback_does_not_hold_the_worker_open_for_a_sibling_view() {
    let mut harness = Harness::new();
    harness.context("left", "/synthetic/session");
    let draw = |h: &mut Harness, view, source| h.render("left", "/synthetic/session", view, source);
    assert_eq!(
        draw(&mut harness, "bad", "unsupported")["type"],
        "content_error"
    );
    for view in ["changing", "good"] {
        assert_eq!(
            draw(&mut harness, view, "flowchart LR\n A-->B")["type"],
            "view"
        );
    }
    let starts = harness.trace.started();
    assert_eq!(starts.len(), 2);
    let worker = starts[1];
    // A valid result can also become a raw fallback before the view closes.
    let rejected = draw(&mut harness, "changing", &"x".repeat(50_001));
    assert_eq!(rejected["type"], "content_error");
    assert_eq!(rejected["view"], "changing");
    assert!(exists(worker), "good still has an open diagram");
    harness.send(json!({"type":"close", "view":"good"}));
    wait_until(|| !exists(worker));
    assert_eq!(harness.trace.started(), starts);
}

#[test]
fn eviction_keeps_mounts_alive_until_their_last_close() {
    let mut h = Harness::new();
    let session = "/synthetic/session";
    h.context("ctx", session);
    let draw = |h: &mut Harness, view: &str, label: usize| {
        let value = h.render(
            "ctx",
            session,
            view,
            &format!("flowchart LR\n A[Item {label}]-->B"),
        );
        assert_eq!(value["type"], "view", "{value}");
    };
    draw(&mut h, "left", 0);
    draw(&mut h, "right", 0);
    for i in 1..=8 {
        draw(&mut h, &format!("v{i}"), i);
    }
    let pids = h.trace.started();
    assert_eq!(pids.len(), 1);
    for i in 1..=8 {
        h.send(json!({"type":"close","view":format!("v{i}")}));
    }
    // Only mounts of the evicted root are left. Rebind one, then close it.
    draw(&mut h, "left", 9);
    h.send(json!({"type":"close","view":"left"}));
    draw(&mut h, "right", 10);
    assert_eq!(h.trace.started(), pids);
    h.send(json!({"type":"close","view":"right"}));
    wait_until(|| !exists(pids[0]));
    h.finish();
}

#[test]
fn chat_state_ticks_do_not_resend_mounted_mermaid_diagrams() {
    let mut h = Harness::new();
    let session = "/synthetic/session";
    h.context("ctx", session);
    let old_source = format!(
        "flowchart LR\n{}",
        (0..24)
            .map(|i| format!(" A{i}[Этап {i:02}]-->A{}\n", i + 1))
            .collect::<String>()
    );
    for view in ["history-left", "history-right"] {
        let frame = h.render("ctx", session, view, &old_source);
        assert_eq!(frame["root"]["type"], "svg");
        assert_eq!(frame["source_revision"], 1);
    }
    let starts = h.trace.started();
    assert_eq!(starts.len(), 1);
    for turn in 1..=32 {
        h.send(
            json!({"type":"session_update", "context":"ctx", "session_dir":session,
            "update":{"type":"state", "state":{
                "execution":{"active":{"tick":turn}},
                "context":{"used":turn * 10,"max":5000},
                "config":{"model":"synthetic"}
            }}}),
        );
    }
    // This explicit revision is a FIFO barrier after the ordinary state ticks.
    h.send(
        json!({"type":"render", "context":"ctx", "session_dir":session,
        "view":"history-left", "surface":"content", "content":{
            "language":"mermaid", "source":"flowchart LR\n A[Обновление]-->B", "source_revision":2,
            "context":{"theme":{
                "foreground":"#a1b2c3", "background":"#112233", "muted":"#999999",
                "border":"#555555", "accent":"#99aaff", "danger":"#ff9999",
                "surface":"#222222", "surface_alt":"#333333",
                "font_family":"sans-serif", "font_family_mono":"monospace"
            }}
        }}),
    );
    let (mut frames, mut bytes) = (0, 0);
    let current = loop {
        let frame = h.receive();
        assert_eq!(frame["type"], "view", "{frame}");
        if frame["source_revision"] == 2 {
            break frame;
        }
        assert_eq!(frame["source_revision"], 1);
        frames += 1;
        bytes += serde_json::to_vec(&frame).unwrap().len() + 1;
        assert!(frames <= 64, "ordinary state updates produced extra frames");
    };
    eprintln!(
        "32 state updates across two mounts: {frames} redundant frames, {bytes} compact JSON bytes"
    );
    assert_eq!(frames, 0);
    assert_eq!(current["view"], "history-left");
    let svg = current["root"]["source"].as_str().unwrap();
    assert!(svg.contains("Обновление"));
    assert!(svg.contains("#a1b2c3"));

    // A complete snapshot and an explicitly requested revision keep their
    // ordinary lifecycle even though incremental state isn't renderer input.
    h.send(
        json!({"type":"session_snapshot", "context":"ctx", "session_dir":session,
        "entries":[], "state":{"config":{"model":"new"}}}),
    );
    let mut revisions = [h.receive(), h.receive()].map(|frame| {
        assert_eq!(frame["root"]["type"], "svg");
        frame["source_revision"].as_u64().unwrap()
    });
    revisions.sort_unstable();
    assert_eq!(revisions, [1, 2]);
    assert_eq!(h.trace.started(), starts);
    h.finish();
    wait_until(|| !exists(starts[0]));
}
