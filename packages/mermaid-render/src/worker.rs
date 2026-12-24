use std::io::{self, BufRead, BufReader, IoSlice, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use proteus_extension::ui;
use proteus_extension_line_frame as line_frame;
use serde_json::Value;

const MAX_REPLY: usize = 2 * 1024 * 1024 + 64 * 1024;
// A warm worker often emits several diagrams larger than its pipe reader.
// Keep only ordinary assembly space, not the high-water mark of a large SVG.
const KEEP_REPLY_CAPACITY: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

type Reply = Result<(String, Value)>;

pub(super) enum Rendered {
    Diagram(String, Value),
    Rejected(String),
}

pub(super) struct Worker {
    child: Child,
    requests: Option<SyncSender<String>>,
    replies: Receiver<Reply>,
    io_thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn start(script: &Path) -> Result<Self> {
        ensure!(
            script.is_file(),
            "Mermaid worker.mjs is missing from the package"
        );
        let mut child = Command::new("node")
            .args(["--max-old-space-size=96", "--no-addons"])
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Mermaid requires Node.js >= 20 on PATH")?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (requests, receiver) = mpsc::sync_channel::<String>(1);
        let (reply, replies) = mpsc::sync_channel::<Reply>(1);
        let io_thread = thread::spawn(move || {
            let mut assembly = Vec::new();
            while let Ok(line) = receiver.recv() {
                let result = (|| {
                    write_request(&mut stdin, &line)?;
                    // Return the request allocation with the decoded reply:
                    // the renderer keeps that same line as its exact cache key.
                    let value = read_worker_reply(&mut stdout, &mut assembly)?;
                    Ok((line, value))
                })();
                let failed = result.is_err();
                if reply.send(result).is_err() || failed {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            requests: Some(requests),
            replies,
            io_thread: Some(io_thread),
        })
    }

    pub fn render(&mut self, line: String) -> Result<Rendered> {
        // &mut self permits one in-flight request. Its reply queue belongs to
        // this worker, not to every individual diagram.
        self.requests
            .as_ref()
            .ok_or_else(|| anyhow!("Mermaid worker stopped"))?
            .send(line)
            .map_err(|_| anyhow!("Mermaid worker stopped"))?;
        let (line, result) = match self.replies.recv_timeout(TIMEOUT) {
            Ok(reply) => reply?,
            Err(error) => {
                // Retire this lane: a late answer must never serve a new request.
                self.requests.take();
                return Err(error).context("Mermaid worker timed out or stopped");
            }
        };
        render_reply(line, result)
    }

    #[cfg(test)]
    pub(super) fn process_id(&self) -> u32 {
        self.child.id()
    }
}

fn render_reply(line: String, mut result: Value) -> Result<Rendered> {
    // A complete negative reply is a failed diagram, not a failed worker.
    // Leave malformed replies and invalid success payloads on the fatal path.
    if result.get("ok").and_then(Value::as_bool) == Some(false)
        && let Some(Value::String(error)) = result.get_mut("error").map(Value::take)
    {
        return Ok(Rendered::Rejected(error));
    }
    Ok(Rendered::Diagram(line, svg_root(result)?))
}

fn svg_root(mut result: Value) -> Result<Value> {
    ensure!(
        result["ok"].as_bool() == Some(true),
        "{}",
        result["error"]
            .as_str()
            .unwrap_or("Mermaid rendering failed")
    );
    let Some(Value::String(svg)) = result.get_mut("svg").map(Value::take) else {
        bail!("Mermaid SVG is missing");
    };
    ensure!(
        svg.len() <= 1024 * 1024 && svg.starts_with("<svg"),
        "invalid Mermaid SVG output"
    );
    let width = result["width"]
        .as_f64()
        .ok_or_else(|| anyhow!("Mermaid width is missing"))?;
    let height = result["height"]
        .as_f64()
        .ok_or_else(|| anyhow!("Mermaid height is missing"))?;
    ensure!(
        [width, height]
            .iter()
            .all(|value| value.is_finite() && (1.0..=4096.0).contains(value)),
        "invalid Mermaid dimensions"
    );
    Ok(ui::svg(svg, width, height))
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.requests.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(thread) = self.io_thread.take() {
            let _ = thread.join();
        }
    }
}

fn write_request(writer: &mut impl Write, line: &str) -> io::Result<()> {
    // Send the frame and separator together without copying the cache key.
    let mut parts = [IoSlice::new(line.as_bytes()), IoSlice::new(b"\n")];
    let mut remaining = &mut parts[..];
    while !remaining.is_empty() {
        match writer.write_vectored(remaining) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => IoSlice::advance_slices(&mut remaining, written),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    writer.flush()
}

// Decode a short frame in place; only a fragmented frame needs scratch.
fn read_worker_reply(reader: &mut impl BufRead, assembly: &mut Vec<u8>) -> Result<Value> {
    let frame = line_frame::read_with_buffer(
        reader,
        assembly,
        KEEP_REPLY_CAPACITY,
        MAX_REPLY,
        true,
        "Mermaid worker response is too large",
        |bytes| serde_json::from_slice(bytes),
    )?;
    Ok(frame.ok_or_else(|| anyhow!("Mermaid worker closed its output"))??)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_reply(reader: &mut impl BufRead) -> Result<Value> {
        read_worker_reply(reader, &mut Vec::new())
    }

    #[test]
    fn request_write_uses_one_vector_and_preserves_fragmented_utf8_bytes() {
        #[derive(Default)]
        struct Pipe {
            bytes: Vec<u8>,
            calls: usize,
            step: usize,
            flushes: usize,
        }

        impl Write for Pipe {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.write_vectored(&[IoSlice::new(bytes)])
            }

            fn write_vectored(&mut self, parts: &[IoSlice<'_>]) -> io::Result<usize> {
                self.calls += 1;
                if self.step == 1 && self.calls == 1 {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                let mut written = 0;
                let limit = match self.step {
                    0 => usize::MAX,
                    1 => 3,
                    _ => 0,
                };
                for part in parts {
                    let count = part.len().min(limit - written);
                    self.bytes.extend_from_slice(&part[..count]);
                    written += count;
                    if written == limit {
                        break;
                    }
                }
                Ok(written)
            }

            fn flush(&mut self) -> io::Result<()> {
                self.flushes += 1;
                Ok(())
            }
        }

        let payload = r#"{"source":"A → Б 🧪"}"#;
        let expected = format!("{payload}\n");
        let mut ready = Pipe::default();
        write_request(&mut ready, payload).unwrap();
        assert_eq!(ready.bytes, expected.as_bytes());
        assert_eq!((ready.calls, ready.flushes), (1, 1));

        let mut partial = Pipe { step: 1, ..Pipe::default() };
        write_request(&mut partial, payload).unwrap();
        assert_eq!(partial.bytes, expected.as_bytes());
        assert_eq!(partial.flushes, 1);

        let mut closed = Pipe { step: 2, ..Pipe::default() };
        assert_eq!(write_request(&mut closed, payload).unwrap_err().kind(), io::ErrorKind::WriteZero);
        assert_eq!(closed.flushes, 0);
    }

    #[test]
    fn interrupted_pipe_read_preserves_a_partial_reply_and_its_successor() {
        use std::io::{self, Read};

        struct Pipe<'a> {
            bytes: &'a [u8],
            reads: usize,
        }
        impl Read for Pipe<'_> {
            fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                if self.reads == 2 {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                self.bytes.read(target)
            }
        }

        let pipe = Pipe {
            bytes: b"{\"ok\":true,\"svg\":\"first\"}\n{\"ok\":false,\"error\":\"next\"}\n",
            reads: 0,
        };
        let mut input = BufReader::with_capacity(4, pipe);
        let mut assembly = Vec::new();
        let first = read_worker_reply(&mut input, &mut assembly).unwrap();
        assert_eq!(first["svg"], "first");
        let next = read_worker_reply(&mut input, &mut assembly).unwrap();
        assert_eq!(next["error"], "next");
    }

    #[test]
    fn worker_reuses_medium_reply_assembly_but_drops_a_spike() {
        let medium = format!("{{\"svg\":\"{}\"}}\n", "a".repeat(24 * 1024));
        let large = format!("{{\"svg\":\"{}\"}}\n", "b".repeat(96 * 1024));
        let input = format!("{}{large}{{\"ok\":true}}\n", medium.repeat(24));
        let mut reader = BufReader::with_capacity(8 * 1024, input.as_bytes());
        let mut assembly = Vec::new();
        let mut warm = 0;
        let mut address = std::ptr::null();
        for _ in 0..24 {
            assert_eq!(
                read_worker_reply(&mut reader, &mut assembly).unwrap()["svg"]
                    .as_str()
                    .unwrap()
                    .len(),
                24 * 1024
            );
            if assembly.capacity() != 0 && assembly.as_ptr() == address {
                warm += 1;
            }
            address = assembly.as_ptr();
        }
        assert_eq!(
            read_worker_reply(&mut reader, &mut assembly).unwrap()["svg"]
                .as_str()
                .unwrap()
                .len(),
            96 * 1024
        );
        assert_eq!(assembly.capacity(), 0);
        assert_eq!(
            read_worker_reply(&mut reader, &mut assembly).unwrap()["ok"],
            true
        );
        assert_eq!(assembly.capacity(), 0);
        eprintln!("medium reply backing reuse: {warm}/23");
        assert_eq!(warm, 23);
    }

    #[test]
    fn reply_decoder_consumes_one_frame_even_when_json_is_invalid() {
        let reply = "{\"name\":\"Привет 🦀\\r\\n\"}\r\n[\nnull\n";
        for capacity in [1, 2, 3, 7, 8, 31, 32, 128] {
            let mut reader = BufReader::with_capacity(capacity, reply.as_bytes());
            assert_eq!(read_reply(&mut reader).unwrap()["name"], "Привет 🦀\r\n");
            let bad = read_reply(&mut reader).unwrap_err();
            let bad = bad.downcast_ref::<serde_json::Error>().unwrap();
            assert!(bad.is_eof());
            let expected = serde_json::from_slice::<Value>(b"[\n").unwrap_err();
            assert_eq!(bad.to_string(), expected.to_string());
            assert_eq!(read_reply(&mut reader).unwrap(), Value::Null);
            assert_eq!(
                read_reply(&mut reader).unwrap_err().to_string(),
                "Mermaid worker closed its output"
            );
        }
        assert_eq!(
            read_reply(&mut &b"{}"[..]).unwrap_err().to_string(),
            "Mermaid worker closed its output"
        );
    }

    #[test]
    fn exact_reply_byte_limit_includes_the_newline_on_both_buffer_paths() {
        let mut bytes = vec![b' '; MAX_REPLY + 1];
        bytes[..2].copy_from_slice(b"{}");
        for fragmented in [false, true] {
            bytes[MAX_REPLY - 1] = b'\n';
            bytes[MAX_REPLY] = b' ';
            if fragmented {
                let mut reader = BufReader::with_capacity(8192, bytes.as_slice());
                assert_eq!(read_reply(&mut reader).unwrap(), serde_json::json!({}));
            } else {
                assert_eq!(
                    read_reply(&mut bytes.as_slice()).unwrap(),
                    serde_json::json!({})
                );
            }
            bytes[MAX_REPLY - 1] = b' ';
            bytes[MAX_REPLY] = b'\n';
            let error = if fragmented {
                read_reply(&mut BufReader::with_capacity(8192, bytes.as_slice())).unwrap_err()
            } else {
                read_reply(&mut bytes.as_slice()).unwrap_err()
            };
            assert_eq!(error.to_string(), "Mermaid worker response is too large");
        }
    }

    #[test]
    fn rejected_diagram_moves_the_decoded_diagnostic_without_copying_it() {
        let diagnostic = "Диагностика 🧪\r\n".repeat(16_384);
        let frame = format!("{}\n", serde_json::json!({"ok":false,"error":diagnostic}));
        let mut reader = BufReader::with_capacity(8192, frame.as_bytes());
        let decoded = read_worker_reply(&mut reader, &mut Vec::new()).unwrap();
        let original = decoded["error"].as_str().unwrap().as_ptr() as usize;
        let Rendered::Rejected(message) = render_reply("request".into(), decoded).unwrap() else {
            panic!("diagnostic should reject just this diagram");
        };
        assert_eq!(message, diagnostic);
        eprintln!(
            "decoded diagnostic bytes: {}; reused allocation: {}",
            message.len(),
            message.as_ptr() as usize == original,
        );
        assert_eq!(message.as_ptr() as usize, original);
        for error in [serde_json::Value::Null, serde_json::json!(17)] {
            let result = render_reply(
                "request".into(),
                serde_json::json!({"ok":false,"error":error}),
            );
            assert_eq!(result.err().unwrap().to_string(), "Mermaid rendering failed");
        }
    }

    #[test]
    fn validated_svg_root_keeps_exact_wire_and_adopts_the_decoded_string() {
        let reply =
            br#"{"ok":true,"svg":"<svg><!--\u0416\r\n\t\"\\ --> </svg>","width":1,"height":4096}"#;
        let result: Value = serde_json::from_slice(reply).unwrap();
        let svg = result["svg"].as_str().unwrap();
        let ptr = svg.as_ptr();
        let expected = ui::svg(svg, 1.0, 4096.0).to_string();
        let root = svg_root(result).unwrap();
        assert_eq!(root["source"].as_str().unwrap().as_ptr(), ptr);
        assert_eq!(root.to_string(), expected);
    }

    #[test]
    fn svg_root_preserves_validation_order_and_exact_svg_limit() {
        use serde_json::json;

        let cases = [
            (
                json!({"ok":false,"error":"render error","svg":42}),
                "render error",
            ),
            (json!({"ok":true,"svg":42}), "Mermaid SVG is missing"),
            (
                json!({"ok":true,"svg":"wrong","width":"bad"}),
                "invalid Mermaid SVG output",
            ),
            (
                json!({"ok":true,"svg":"<svg/>","width":"bad","height":"bad"}),
                "Mermaid width is missing",
            ),
            (
                json!({"ok":true,"svg":"<svg/>","width":1,"height":"bad"}),
                "Mermaid height is missing",
            ),
            (
                json!({"ok":true,"svg":"<svg/>","width":0,"height":4097}),
                "invalid Mermaid dimensions",
            ),
        ];
        for (value, reason) in cases {
            assert_eq!(svg_root(value).unwrap_err().to_string(), reason);
        }
        let limit = 1024 * 1024;
        let svg = format!(
            "<svg><!--{}--></svg>",
            "x".repeat(limit - "<svg><!----></svg>".len())
        );
        assert_eq!(svg.len(), limit);
        let root = svg_root(json!({"ok":true,"svg":svg,"width":1,"height":4096})).unwrap();
        assert_eq!(root["source"].as_str().unwrap().len(), limit);
        assert_eq!(
            svg_root(json!({"ok":true,"svg":svg+"x"}))
                .unwrap_err()
                .to_string(),
            "invalid Mermaid SVG output"
        );
    }
}
