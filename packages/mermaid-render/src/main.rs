//! Mermaid remains a standalone process package. The host receives generic SVG.
mod cache;
mod worker;

use std::cell::RefCell;
use std::io;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

const WORKER_IDLE: Duration = Duration::from_secs(45);

use anyhow::{anyhow, ensure};
use proteus_extension::{Extension, Host, Result, Surface, Value, run};

struct Mermaid {
    shared: Rc<RefCell<Pool>>,
}

impl Default for Mermaid {
    fn default() -> Self {
        // All session instances run on the same SDK dispatch thread. The
        // worker's I/O thread handles only its pipes, never this view cache.
        thread_local! {
            static POOL: RefCell<Weak<RefCell<Pool>>> = const { RefCell::new(Weak::new()) };
        }
        let shared = POOL.with_borrow_mut(|weak| {
            weak.upgrade().unwrap_or_else(|| {
                let shared = Rc::new(RefCell::new(Pool::default()));
                *weak = Rc::downgrade(&shared);
                shared
            })
        });
        Self { shared }
    }
}

#[derive(Default)]
struct Pool {
    worker: Option<(worker::Worker, Instant)>,
    cache: cache::Cache,
}

impl Extension for Mermaid {
    fn project_session_state() -> Option<fn(&mut Value)> {
        // Diagram input and theme arrive together on the addressed view.
        // Nothing in a chat snapshot owns a diagram or its worker.
        Some(|state| *state = Value::Null)
    }

    fn session_state_render_key() -> Option<fn(&Value) -> &Value> {
        // Execution, quota and model updates do not change mounted SVGs.
        // Explicit renders still validate and use their exact input.
        Some(|_| &Value::Null)
    }

    fn poll(&self) -> Option<Duration> {
        // Only active Content sessions with a server participate in SDK polling.
        // Keep the SVG and its owners; a later cache miss starts a fresh child.
        let mut pool = self.shared.borrow_mut();
        let (_, last_job) = pool.worker.as_ref()?;
        let wait = WORKER_IDLE.saturating_sub(last_job.elapsed());
        if wait.is_zero() {
            pool.worker.take();
            return None;
        }
        Some(wait)
    }

    fn poll_ready(&self) -> bool {
        // Retiring idle compute doesn't invalidate any mounted widget.
        false
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        let mut pool = self.shared.borrow_mut();
        let root = pool.render_view(
            view,
            Self::request(host, view, surface),
            host.server.is_some(),
        )?;
        // Content falls back to source; Preview keeps its previous root on failure.
        host.show_transient_root(view, root);
        Ok(())
    }

    fn closed(&mut self, _host: &mut Host, view: &str) {
        self.shared.borrow_mut().closed(view);
    }
}

impl Mermaid {
    fn request<'a>(host: &'a Host, view: &str, surface: Surface) -> Result<Request<'a>> {
        ensure!(
            matches!(surface, Surface::Content | Surface::Preview),
            "Mermaid requires a content surface"
        );
        let content = host.content(view);
        let source = if surface == Surface::Preview {
            SAMPLE
        } else {
            let content = content.ok_or_else(|| anyhow!("content source is missing"))?;
            ensure!(
                content.language == "mermaid",
                "unsupported Mermaid language"
            );
            content.source.as_str()
        };
        ensure!(
            source.len() <= 50_000,
            "Mermaid source exceeds 50,000 bytes"
        );
        let theme = content.and_then(|content| content.context.get("theme"));
        Ok(Request { source, theme })
    }
}

impl Pool {
    fn render_view(
        &mut self,
        view: &str,
        request: Result<Request<'_>>,
        has_server: bool,
    ) -> Result<Arc<Value>> {
        let root = request
            .and_then(|request| self.root_for(view, request))
            .inspect_err(|_| self.closed(view));
        // The SDK never polls isolated previews or their nested Content.
        // Retire compute here, but keep the cached SVG for repeated renders.
        if !has_server {
            self.worker.take();
        }
        root
    }

    fn root_for(&mut self, view: &str, request: Request<'_>) -> Result<Arc<Value>> {
        // A cached key already passed the request limit and worker validation.
        // Compare the exact bytes, not hashes or a partial projection of theme.
        let source_len = request.source.len();
        if let Some(root) = self
            .cache
            .reuse_request(view, source_len, |key| request.matches(key))
        {
            return Ok(root);
        }
        let key = render_request(request.source, request.theme)?;
        ensure!(key.len() <= 512 * 1024, "Mermaid request is too large");
        self.root(view, key, Some(source_len))
    }

    fn root(&mut self, view: &str, key: String, source_len: Option<usize>) -> Result<Arc<Value>> {
        self.cache.resolve(key, view, source_len, |key| {
            // Drop the local worker on transport/protocol failure. A completed
            // negative reply keeps the process reusable, but never caches a view.
            let mut worker = match self.worker.take() {
                Some((worker, _)) => worker,
                None => worker::Worker::start(Path::new("worker.mjs"))?,
            };
            let rendered = worker.render(key)?;
            self.worker = Some((worker, Instant::now()));
            match rendered {
                worker::Rendered::Diagram(key, root) => Ok((key, Arc::new(root))),
                worker::Rendered::Rejected(message) => Err(anyhow!(message)),
            }
        })
    }

    fn closed(&mut self, view: &str) {
        self.cache.closed(view);
        if !self.cache.has_views() {
            self.worker.take(); // Drop kills and waits; no orphan renderer remains.
            self.cache = cache::Cache::default();
        }
    }
}

const SAMPLE: &str = "flowchart LR\n    A[Запрос] --> B{Проверка}\n    B -->|Готово| C[Результат]\n    B -->|Уточнить| A\n";

// Both the worker and the cache use the same compact JSON line. Serialize
// borrowed fields directly rather than first copying them into a JSON tree.
#[derive(Clone, Copy, serde::Serialize)]
struct Request<'a> {
    source: &'a str,
    theme: Option<&'a Value>,
}

impl Request<'_> {
    fn matches(self, key: &str) -> bool {
        let mut remaining = KeySuffix(key.as_bytes());
        serde_json::to_writer(&mut remaining, &self).is_ok() && remaining.0.is_empty()
    }
}

struct KeySuffix<'a>(&'a [u8]);

impl io::Write for KeySuffix<'_> {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .strip_prefix(chunk)
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    static OWNED_REQUEST_ENCODINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn render_request(source: &str, theme: Option<&Value>) -> serde_json::Result<String> {
    #[cfg(test)]
    OWNED_REQUEST_ENCODINGS.with(|count| count.set(count.get() + 1));
    serde_json::to_string(&Request { source, theme })
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    use serde_json::json;

    #[cfg(target_os = "linux")]
    #[test]
    fn rejected_diagram_leaves_live_worker_available_for_other_views() {
        let theme = json!({
            "foreground":"#e8e8ed", "background":"#11131a", "muted":"#8b8d98",
            "border":"#424454", "accent":"#8aabff", "danger":"#ff7e88",
            "surface":"#242633", "surface_alt":"#303344"
        });
        let mut pool = Pool::default();
        let first = render_request(SAMPLE, Some(&theme)).unwrap();
        let old = pool.root("visible", first.clone(), None).unwrap();
        let pid = |pool: &Pool| pool.worker.as_ref().map(|(worker, _)| worker.process_id());
        let initial_pid = pid(&pool);
        let bad = render_request("not a Mermaid diagram", Some(&theme)).unwrap();
        assert!(pool.root("rejected", bad, None).is_err());
        pool.closed("rejected");
        assert_eq!(pid(&pool), initial_pid);
        assert!(Arc::ptr_eq(&old, &pool.root("visible", first, None).unwrap()));
        let next = render_request("flowchart LR\n X-->Y", Some(&theme)).unwrap();
        pool.root("next", next, None).unwrap();
        assert_eq!(pid(&pool), initial_pid);
        pool.closed("visible");
        pool.closed("next");
        assert_eq!(pid(&pool), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_tick_reaps_compute_but_preserves_the_mounted_svg() {
        let extension = Mermaid::default();
        let root = Arc::new(serde_json::json!({"type":"svg","source":"<svg/>"}));
        {
            let mut pool = extension.shared.borrow_mut();
            pool.cache
                .insert("request".into(), "visible", Arc::clone(&root));
            pool.worker = Some((
                worker::Worker::start(Path::new("worker.mjs")).unwrap(),
                Instant::now(),
            ));
        }
        assert!(extension.poll().is_some());
        assert!(!extension.poll_ready());
        extension.shared.borrow_mut().worker.as_mut().unwrap().1 = Instant::now() - WORKER_IDLE;
        assert!(extension.poll().is_none());
        let mut pool = extension.shared.borrow_mut();
        assert!(pool.worker.is_none() && pool.cache.has_views());
        assert!(Arc::ptr_eq(
            &pool.cache.get("request", "visible").unwrap(),
            &root
        ));
    }

    #[test]
    fn serverless_preview_releases_compute_but_keeps_its_svg() {
        let theme = json!({
            "foreground": "#eeeeee", "background": "#121212", "muted": "#979797",
            "border": "#555555", "accent": "#8888ff", "danger": "#ff4444",
            "surface": "#222222", "surface_alt": "#333333",
        });
        let request = Request {
            source: SAMPLE,
            theme: Some(&theme),
        };
        let mut pool = Pool::default();
        let first = pool.render_view("preview", Ok(request), false).unwrap();
        assert!(
            pool.worker.is_none(),
            "a serverless preview has no idle poll"
        );
        assert!(pool.cache.has_views());
        let again = pool.render_view("preview", Ok(request), false).unwrap();
        assert!(
            pool.worker.is_none(),
            "an unchanged preview needs no worker"
        );
        assert!(Arc::ptr_eq(&first, &again));
    }

    #[test]
    fn pele_preview_passes_host_theme_through_the_production_request_builder() {
        let theme = json!({"foreground":"#abcdef","background":"#112233","radius_lg":16});
        let request: Value =
            serde_json::from_str(&render_request(SAMPLE, Some(&theme)).unwrap()).unwrap();
        assert_eq!(request["theme"], theme);
        assert_eq!(request["source"], SAMPLE);
    }

    #[test]
    fn exact_mounted_request_reuses_svg_without_reallocating_json() {
        let source = format!("{SAMPLE}%% {}\n", "Заметка 🦀 ".repeat(2_000));
        let theme = json!({
            "foreground":"#eeeeee","background":"#111111","muted":"#999999",
            "border":"#555555","accent":"#99aaff","danger":"#ff9999",
            "surface":"#222222","surface_alt":"#333333"
        });
        let request = Request {
            source: &source,
            theme: Some(&theme),
        };
        let root = Arc::new(json!({"type":"svg","source":"<svg/>"}));
        let key = render_request(request.source, request.theme).unwrap();
        assert!(key.len() > 32 * 1024);
        let mut pool = Pool::default();
        pool.cache.insert(key, "diagram", Arc::clone(&root));

        OWNED_REQUEST_ENCODINGS.with(|count| count.set(0));
        for _ in 0..32 {
            assert!(Arc::ptr_eq(
                &pool.root_for("diagram", request).unwrap(),
                &root
            ));
        }
        let encodings = OWNED_REQUEST_ENCODINGS.with(std::cell::Cell::get);
        assert_eq!(
            encodings, 0,
            "already mounted input serialized to {encodings} owned JSON strings"
        );
        assert!(pool.worker.is_none());

        // Siblings displaying the same diagram also avoid a fresh request
        // allocation while this is the sole reusable cached entry.
        for index in 0..32 {
            let view = format!("sibling-{index}");
            assert!(Arc::ptr_eq(&pool.root_for(&view, request).unwrap(), &root));
        }
        let encodings = OWNED_REQUEST_ENCODINGS.with(std::cell::Cell::get);
        assert_eq!(encodings, 0, "sibling mounts rebuilt the owned request");
        pool.closed("diagram");
        assert!(Arc::ptr_eq(&pool.root_for("sibling-0", request).unwrap(), &root));
        // Exact source/theme changes cannot inherit an earlier mount's SVG.
        for (source, theme) in [("# changed", theme.clone()), (&source, json!({"different":true}))] {
            let request = Request { source, theme: Some(&theme) };
            let other = Arc::new(json!({"type":"svg","source":"<svg><!-- new --></svg>"}));
            pool.cache.insert(
                render_request(source, Some(&theme)).unwrap(),
                "other",
                Arc::clone(&other),
            );
            assert!(Arc::ptr_eq(
                &pool.root_for("diagram", request).unwrap(),
                &other
            ));
        }
    }

    #[test]
    fn sibling_with_several_mounted_diagrams_does_not_encode_an_owned_request() {
        let long = format!("{SAMPLE}%% {}\n", "large note ".repeat(3000));
        let other = "flowchart LR\n C --> D";
        let theme = json!({
            "foreground":"#eeeeee","background":"#111111","muted":"#999999",
            "border":"#555555","accent":"#99aaff","danger":"#ff9999",
            "surface":"#222222","surface_alt":"#333333"
        });
        let request = |source| Request { source, theme: Some(&theme) };
        let mut pool = Pool::default();
        let original = pool.render_view("first", Ok(request(&long)), true).unwrap();
        let additional = pool.render_view("other", Ok(request(other)), true).unwrap();
        assert!(!Arc::ptr_eq(&original, &additional));

        OWNED_REQUEST_ENCODINGS.set(0);
        for i in 0..32 {
            let sibling = pool
                .render_view(&format!("sibling-{i}"), Ok(request(&long)), true)
                .unwrap();
            assert!(Arc::ptr_eq(&original, &sibling));
        }
        let encodings = OWNED_REQUEST_ENCODINGS.get();
        eprintln!("32 sibling mounts with another live diagram: {encodings} owned encodings");
        assert_eq!(encodings, 0);
        pool.closed("first");
        assert!(Arc::ptr_eq(
            &pool.render_view("sibling-0", Ok(request(&long)), true).unwrap(),
            &original,
        ));
        // A new same-length source must not match the borrowed key.
        let changed = long.replacen("large note", "other note", 1);
        assert_eq!(changed.len(), long.len());
        let replaced = pool.render_view("sibling-0", Ok(request(&changed)), true).unwrap();
        assert!(!Arc::ptr_eq(&original, &replaced));
        assert!(Arc::ptr_eq(
            &pool.render_view("sibling-1", Ok(request(&long)), true).unwrap(),
            &original,
        ));

        // With two same-size candidates, choose by one exact owned key
        // rather than guessing or re-encoding into each candidate separately.
        OWNED_REQUEST_ENCODINGS.set(0);
        let exact = pool.render_view("new sibling", Ok(request(&changed)), true).unwrap();
        assert!(Arc::ptr_eq(&replaced, &exact));
        assert_eq!(OWNED_REQUEST_ENCODINGS.get(), 1);
    }

    #[test]
    fn borrowed_request_preserves_exact_json_order_escapes_and_null() {
        let themes = [
            Value::Null,
            json!("not an object"),
            json!({"z":"Кириллица 😀 \"\r\n\t", "a":[null, false, {"right": 0.125, "left":"<&>"}]}),
        ];
        for source in ["", SAMPLE, "flowchart TD\r\n A[\u{0000}雪🦀\"\\] --> B"] {
            for theme in std::iter::once(None).chain(themes.iter().map(Some)) {
                let old = json!({"source": source, "theme": theme}).to_string();
                assert_eq!(render_request(source, theme).unwrap(), old);
                let request = Request { source, theme };
                assert!(request.matches(&old));
                assert!(!request.matches(&format!("{old} ")));
                assert!(!request.matches(&old[..old.len() - 1]));
            }
        }
    }
}

fn main() {
    run(Mermaid::default());
}
