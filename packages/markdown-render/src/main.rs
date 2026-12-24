//! Markdown policy and parsing live in this process; the client only renders
//! generic native HTML text and child content surfaces.
mod escape;
mod fences;
mod inlines;
mod plain;
mod references;
mod render;

use anyhow::anyhow;
use proteus_extension::{Content, Extension, Host, Result, Surface, Value, run};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

/// Renderer policy is fixed for one document update and shared by both parsers.
struct RenderLanguages<'a> {
    enabled: &'a [&'a str],
    math: Option<&'static str>,
}

impl<'a> RenderLanguages<'a> {
    fn new(enabled: &'a [&'a str]) -> Self {
        let math = Self::math_renderer(enabled.iter().copied());
        Self { enabled, math }
    }

    // Inline slots only depend on this choice, not on other registered languages.
    fn math_renderer(names: impl Iterator<Item = &'a str>) -> Option<&'static str> {
        let mut fallback = None;
        for name in names {
            match name {
                "latex" => return Some("latex"),
                "tex" => fallback = Some("tex"),
                _ => {}
            }
        }
        fallback
    }

    fn can_embed(&self, language: &str) -> bool {
        // Authored Markdown fences are examples, not nested Markdown views.
        !matches!(language, "md" | "markdown" | "text/markdown")
            && self.enabled.contains(&language)
    }
}

#[derive(Default)]
struct Markdown {
    views: HashMap<String, render::Document>,
    preview: Weak<Value>,
}

impl Markdown {
    fn release_document(&mut self, view: &str) {
        if self.views.remove(view).is_none() {
            return;
        }
        let remaining = self.views.len();
        if remaining == 0 {
            // Keep a small allocation for ordinary close-and-reopen churn.
            self.views.shrink_to(16);
        } else if self.views.capacity() >= 128 && remaining <= self.views.capacity() / 4 {
            // A history window can mount a large wave of Markdown documents.
            // Retire unused inline Document buckets geometrically, but leave
            // room for adjacent views and don't churn ordinary small windows.
            self.views.shrink_to(remaining * 2);
        }
    }

    fn preview_root(&mut self) -> Result<Arc<Value>> {
        if let Some(root) = self.preview.upgrade() {
            return Ok(root);
        }
        // A fixed sample has no edit history or renderer policy of its own.
        // The SDK owns the result only while a preview is mounted.
        let sample = Arc::new(Content {
            language: "text/markdown".into(),
            source: SAMPLE.into(),
            context: Value::Null,
            source_revision: None,
        });
        let column = render::Document::default().render_shared(&sample)?;
        let root = Arc::new(serde_json::to_value(column)?);
        self.preview = Arc::downgrade(&root);
        Ok(root)
    }
}

impl Extension for Markdown {
    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        if surface == Surface::Preview {
            // Render this package's own sample directly: competing language
            // registrations must never choose another renderer for the demo.
            self.release_document(view);
            host.show_shared_root(view, self.preview_root()?);
            return Ok(());
        }
        if surface != Surface::Content {
            self.release_document(view);
            return Err(anyhow!("Markdown requires a content surface"));
        }
        let content = host
            .share_content(view)
            .ok_or_else(|| anyhow!("content source is missing"))?;
        if content.language == "text/plain" {
            // Plain text never reuses Markdown segments. Drop this view's
            // parser cache before allocating its replacement HTML.
            self.release_document(view);
            let root = plain::render(view, &content.source)?;
            host.show(view, root);
            return Ok(());
        }
        // Keep streamed edits on the mounted document; only a new view owns a new ID.
        let document = match self.views.get_mut(view) {
            Some(document) => document,
            None => self.views.entry(view.to_owned()).or_default(),
        };
        let root = document.render_shared(&content)?;
        // The document already owns the reusable segments of this content view.
        host.show_transient_column(view, root);
        Ok(())
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.release_document(view);
    }
}

const SAMPLE: &str = "### Форматированный ответ\n\n**Жирный текст**, *курсив* и `код` в строке.\n\n- [x] Проверка готова\n- [ ] Выпустить обновление\n\n| Этап | Результат |\n| --- | --- |\n| Сборка | Готово |\n| Проверка | 24 теста |\n\n```rust\nfn main() {\n    println!(\"Proteus\");\n}\n```\n";

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn preview_is_shared_only_while_mounted() {
        let mut markdown = Markdown::default();
        let first = markdown.preview_root().unwrap();
        let sibling = markdown.preview_root().unwrap();
        assert!(Arc::ptr_eq(&first, &sibling));
        assert!(markdown.views.is_empty());
        drop((first, sibling));
        assert!(markdown.preview.upgrade().is_none());
        assert!(markdown.preview_root().is_ok());
    }

    #[test]
    fn demo_uses_own_renderer_without_language_dispatch() {
        let root = render::Document::default().render(SAMPLE, &[]).unwrap();
        let encoded = root.to_string();
        assert!(encoded.contains("rich_text"));
        assert!(encoded.contains("println!"));
        assert!(!encoded.contains("\"type\":\"content\""));
    }
}

fn main() {
    run(Markdown::default());
}

#[cfg(test)]
#[test]
fn closing_a_content_wave_releases_markdown_cache_slots_without_losing_the_survivor() {
    let mut extension = Markdown::default();
    let mut host = Host::default();
    let source = Arc::new(Content {
        language: "text/markdown".into(),
        source: "# Resident content\n\n```rust\nlet x = 2;\n```\n".into(),
        context: Value::Null,
        source_revision: Some(1),
    });
    for i in 0..2048 {
        extension
            .views
            .insert(format!("row-{i}"), render::Document::default());
    }
    let resident = extension.views.get_mut("row-0").unwrap();
    let original = serde_json::to_value(resident.render_shared(&source).unwrap()).unwrap();
    let peak = extension.views.capacity();
    for i in 1..2048 {
        extension.closed(&mut host, &format!("row-{i}"));
    }
    let idle = extension.views.capacity();
    eprintln!("Markdown view cache capacity {peak} -> {idle}");
    assert!(peak >= 2048 && idle <= 128, "stale Markdown cache capacity");
    assert_eq!(extension.views.len(), 1);
    let survivor = extension.views.get_mut("row-0").unwrap();
    assert_eq!(
        serde_json::to_value(survivor.render_shared(&source).unwrap()).unwrap(),
        original
    );
    extension.closed(&mut host, "row-0");
    assert!(extension.views.capacity() <= 28);
}
