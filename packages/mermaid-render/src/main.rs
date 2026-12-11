//! Mermaid remains a standalone process package. The host receives generic SVG.
mod cache;
mod worker;

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

const WORKER_IDLE: Duration = Duration::from_secs(45);

use anyhow::{anyhow, ensure};
use proteus_extension::{Extension, Host, Result, Surface, Value, run};
use serde::ser::{Serialize, SerializeStruct, Serializer};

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
    views: HashSet<String>,
    cache: cache::Cache,
}

impl Extension for Mermaid {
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
        self.shared.borrow_mut().render(host, view, surface)
    }

    fn closed(&mut self, _host: &mut Host, view: &str) {
        self.shared.borrow_mut().closed(view);
    }
}

impl Pool {
    fn render(&mut self, host: &mut Host, view: &str, surface: Surface) -> Result {
        let root = match self.root(host, view, surface) {
            Ok(root) => root,
            Err(error) => {
                // The host falls back to the source; this view has no diagram to retain.
                self.closed(view);
                return Err(error);
            }
        };
        if !self.views.contains(view) {
            self.views.insert(view.to_owned());
        }
        host.show_shared_root(view, root);
        Ok(())
    }

    fn root(&mut self, host: &Host, view: &str, surface: Surface) -> Result<Arc<Value>> {
        ensure!(
            matches!(surface, Surface::Content | Surface::Preview),
            "Mermaid requires a content surface"
        );
        let (source, theme) = if surface == Surface::Preview {
            (
                SAMPLE,
                host.content(view)
                    .and_then(|content| content.context.get("theme")),
            )
        } else {
            let content = host
                .content(view)
                .ok_or_else(|| anyhow!("content source is missing"))?;
            ensure!(
                content.language == "mermaid",
                "unsupported Mermaid language"
            );
            (content.source.as_str(), content.context.get("theme"))
        };
        ensure!(
            source.len() <= 50_000,
            "Mermaid source exceeds 50,000 bytes"
        );
        let key = render_request(source, theme)?;
        ensure!(key.len() <= 512 * 1024, "Mermaid request is too large");
        if let Some(root) = self.cache.get(&key, view) {
            return Ok(root);
        }
        if self.worker.is_none() {
            // The public extension launcher sets cwd to the package directory.
            self.worker = Some((
                worker::Worker::start(Path::new("worker.mjs"))?,
                Instant::now(),
            ));
        }
        let (worker, last_job) = self.worker.as_mut().unwrap();
        let (key, root) = match worker.render(key) {
            Ok(rendered) => {
                *last_job = Instant::now();
                rendered
            }
            Err(error) => {
                self.worker.take();
                return Err(error);
            }
        };
        let root = Arc::new(root);
        self.cache.insert(key, view, Arc::clone(&root));
        Ok(root)
    }

    fn closed(&mut self, view: &str) {
        self.views.remove(view);
        self.cache.closed(view);
        if self.views.is_empty() {
            self.worker.take(); // Drop kills and waits; no orphan renderer remains.
            self.cache = cache::Cache::default();
        }
    }
}

const SAMPLE: &str = "flowchart LR\n    A[Запрос] --> B{Проверка}\n    B -->|Готово| C[Результат]\n    B -->|Уточнить| A\n";

// Both the worker and the cache use the same compact JSON line. Serialize
// borrowed fields directly rather than first copying them into a JSON tree.
fn render_request(source: &str, theme: Option<&Value>) -> serde_json::Result<String> {
    struct Request<'a> {
        source: &'a str,
        theme: Option<&'a Value>,
    }

    impl Serialize for Request<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
            let mut request = serializer.serialize_struct("Request", 2)?;
            request.serialize_field("source", self.source)?;
            request.serialize_field("theme", &self.theme)?;
            request.end()
        }
    }

    serde_json::to_string(&Request { source, theme })
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    use serde_json::json;

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_tick_reaps_compute_but_preserves_the_mounted_svg() {
        let extension = Mermaid::default();
        let root = Arc::new(serde_json::json!({"type":"svg","source":"<svg/>"}));
        {
            let mut pool = extension.shared.borrow_mut();
            pool.views.insert("visible".into());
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
        assert!(pool.worker.is_none() && pool.views.contains("visible"));
        assert!(Arc::ptr_eq(
            &pool.cache.get("request", "visible").unwrap(),
            &root
        ));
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
            }
        }
    }
}

fn main() {
    run(Mermaid::default());
}
