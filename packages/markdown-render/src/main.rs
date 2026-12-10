//! Markdown policy and parsing live in this process; the client only renders
//! generic native HTML text and child content surfaces.
mod fences;
mod inlines;
mod plain;
mod references;
mod render;

use anyhow::anyhow;
use proteus_extension::{Extension, Host, Result, Surface, run};
use std::collections::HashMap;

/// Renderer policy is fixed for one document update and shared by both parsers.
struct RenderLanguages<'a> {
    enabled: &'a [&'a str],
    math: Option<&'static str>,
}

impl<'a> RenderLanguages<'a> {
    fn new(enabled: &'a [&'a str]) -> Self {
        let math = ["latex", "tex"]
            .into_iter()
            .find(|name| enabled.contains(name));
        Self { enabled, math }
    }

    fn can_embed(&self, language: &str) -> bool {
        // Authored Markdown fences are examples, not nested Markdown views.
        !matches!(language, "md" | "markdown") && self.enabled.contains(&language)
    }
}

#[derive(Default)]
struct Markdown {
    views: HashMap<String, render::Document>,
}

impl Markdown {
    fn document_root<'a>(
        &mut self,
        view: &str,
        source: &str,
        languages: impl Iterator<Item = &'a str> + Clone,
    ) -> Result<proteus_extension::ui::SharedColumn> {
        // A streamed update normally targets an existing view. Only a new
        // document needs an owned ID; keep the existing render/cache state.
        match self.views.get_mut(view) {
            Some(document) => document.render_shared(source, languages),
            None => self
                .views
                .entry(view.to_owned())
                .or_default()
                .render_shared(source, languages),
        }
    }
}

impl Extension for Markdown {
    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        if surface == Surface::Preview {
            // Render this package's own sample directly: competing language
            // registrations must never choose another renderer for the demo.
            let root = self.document_root(view, SAMPLE, std::iter::empty())?;
            host.show_shared_column(view, root);
            return Ok(());
        }
        if surface != Surface::Content {
            return Err(anyhow!("Markdown requires a content surface"));
        }
        let content = host
            .content(view)
            .ok_or_else(|| anyhow!("content source is missing"))?;
        if content.language == "text/plain" {
            // Plain text never reuses Markdown segments. Drop this view's
            // parser cache before allocating its replacement HTML.
            self.views.remove(view);
            let root = plain::render(view, &content.source)?;
            host.show(view, root);
            return Ok(());
        }
        let languages = content
            .context
            .get("languages")
            .and_then(|value| value.as_array())
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str());
        let root = self.document_root(view, &content.source, languages)?;
        host.show_shared_column(view, root);
        Ok(())
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.views.remove(view);
    }
}

const SAMPLE: &str = "### Форматированный ответ\n\n**Жирный текст**, *курсив* и `код` в строке.\n\n- [x] Проверка готова\n- [ ] Выпустить обновление\n\n| Этап | Результат |\n| --- | --- |\n| Сборка | Готово |\n| Проверка | 24 теста |\n\n```rust\nfn main() {\n    println!(\"Proteus\");\n}\n```\n";

#[cfg(test)]
mod preview_tests {
    use super::*;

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
