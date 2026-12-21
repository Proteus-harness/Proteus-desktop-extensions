use std::io::{BufRead, BufReader, Write};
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
            while let Ok(line) = receiver.recv() {
                let result = (|| {
                    writeln!(stdin, "{line}")?;
                    stdin.flush()?;
                    // Return the request allocation with the decoded reply:
                    // the renderer keeps that same line as its exact cache key.
                    let value = read_reply(&mut stdout)?;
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
        // A complete negative reply is a failed diagram, not a failed worker.
        // Leave malformed replies and invalid success payloads on the fatal path.
        if result.get("ok").and_then(Value::as_bool) == Some(false) {
            if let Some(error) = result.get("error").and_then(Value::as_str) {
                return Ok(Rendered::Rejected(error.to_owned()));
            }
        }
        Ok(Rendered::Diagram(line, svg_root(result)?))
    }

    #[cfg(test)]
    pub(super) fn process_id(&self) -> u32 {
        self.child.id()
    }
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

// Decode a short frame in place; only a fragmented frame needs scratch.
fn read_reply(reader: &mut impl BufRead) -> Result<Value> {
    let frame = line_frame::read(
        reader,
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
