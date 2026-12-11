use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use proteus_extension::ui;
use serde_json::Value;

const MAX_REPLY: usize = 2 * 1024 * 1024 + 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

type Reply = Result<(String, Value)>;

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
                    let value =
                        bounded_line(&mut stdout, |line| Ok(serde_json::from_slice(line)?))?;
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

    pub fn render(&mut self, line: String) -> Reply {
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
        Ok((line, svg_root(result)?))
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

fn bounded_line<T>(
    reader: &mut impl BufRead,
    decode: impl FnOnce(&[u8]) -> Result<T>,
) -> Result<T> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            bail!("Mermaid worker closed its output");
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let take = end.map_or(available.len(), |index| index + 1);
        ensure!(
            line.len() + take <= MAX_REPLY,
            "Mermaid worker response is too large"
        );
        if end.is_some() && line.is_empty() {
            let result = decode(&available[..take]);
            reader.consume(take);
            return result;
        }
        line.extend_from_slice(&available[..take]);
        reader.consume(take);
        if end.is_some() {
            return decode(&line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unterminated_or_oversized_worker_output_is_rejected() {
        let collect = |line: &[u8]| Ok(line.to_vec());
        assert!(bounded_line(&mut &b"partial"[..], collect).is_err());
        assert!(bounded_line(&mut vec![b'x'; MAX_REPLY + 1].as_slice(), collect).is_err());
        assert_eq!(
            bounded_line(&mut &b"{}\nremaining"[..], collect).unwrap(),
            b"{}\n"
        );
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
