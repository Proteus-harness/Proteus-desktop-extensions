//! Mermaid remains a standalone process package. The host receives generic SVG.
mod cache;
mod worker;

use std::cell::RefCell;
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
        let root = Self::request_key(host, view, surface)
            .and_then(|key| pool.root(view, key))
            .inspect_err(|_| pool.closed(view))?;
        // Content falls back to source; Preview keeps its previous root on failure.
        host.show_transient_root(view, root);
        Ok(())
    }

    fn closed(&mut self, _host: &mut Host, view: &str) {
        self.shared.borrow_mut().closed(view);
    }
}

impl Mermaid {
    fn request_key(host: &Host, view: &str, surface: Surface) -> Result<String> {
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
        let key = render_request(source, theme)?;
        ensure!(key.len() <= 512 * 1024, "Mermaid request is too large");
        Ok(key)
    }
}

impl Pool {
    fn root(&mut self, view: &str, key: String) -> Result<Arc<Value>> {
        self.cache.resolve(key, view, |key| {
            // On error the local worker drops here. Only a successful
            // render starts its next idle period.
            let mut worker = match self.worker.take() {
                Some((worker, _)) => worker,
                None => worker::Worker::start(Path::new("worker.mjs"))?,
            };
            let (key, root) = worker.render(key)?;
            self.worker = Some((worker, Instant::now()));
            Ok((key, Arc::new(root)))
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
fn render_request(source: &str, theme: Option<&Value>) -> serde_json::Result<String> {
    #[derive(serde::Serialize)]
    struct Request<'a> {
        source: &'a str,
        theme: Option<&'a Value>,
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
