//! The package interprets completed fenced sources; the host only mounts
//! its public native content surface and keeps the original source intact.

mod catalog;

use std::sync::{Arc, Weak};

use anyhow::anyhow;
use proteus_extension::{Extension, Host, Result, Surface, Value, run};

#[derive(Default)]
struct Visualizations {
    // The SDK owns the displayed sample; the package doesn't pin it after close/rebind.
    preview: Weak<Value>,
    // At most one hint per session. Only mounted SDK views own SVG bytes.
    last_svg: Weak<Value>,
}

// Retain a hint only after a successful build. A live SDK view owns
// the root; matching and cache separation belong to each surface.
fn render_held(
    hint: &mut Weak<Value>,
    matches: impl FnOnce(&Value) -> bool,
    render: impl FnOnce() -> Result<Value>,
) -> Result<Arc<Value>> {
    if let Some(root) = hint.upgrade().filter(|root| matches(root)) {
        return Ok(root);
    }
    let root = Arc::new(render()?);
    *hint = Arc::downgrade(&root);
    Ok(root)
}

impl Visualizations {
    fn svg(&mut self, source: &str) -> Result<Arc<Value>> {
        // Raw SVG depends on its exact source, not the window's features.
        render_held(
            &mut self.last_svg,
            |root| root.get("source").and_then(Value::as_str) == Some(source),
            || catalog::render_svg(source),
        )
    }

    fn preview(&mut self) -> Result<Arc<Value>> {
        // The fixed sample has no filter controls or addressable state.
        render_held(
            &mut self.preview,
            |_| true,
            || catalog::render_json(SAMPLE, false),
        )
    }
}

impl Extension for Visualizations {
    fn project_session_state() -> Option<fn(&mut Value)> {
        Some(|state| *state = Value::Null)
    }

    fn session_state_render_key() -> Option<fn(&Value) -> &Value> {
        // Explicit content and the negotiated feature set are the only inputs.
        // Session-state ticks must not parse and resend every mounted chart.
        Some(|_| &Value::Null)
    }

    fn render(&mut self, host: &mut Host, view: &str, surface: Surface, _: Option<&str>) -> Result {
        if surface == Surface::Preview {
            host.show_shared_root(view, self.preview()?);
            return Ok(());
        }
        if surface != Surface::Content {
            return Err(anyhow!("visualizations require a content surface"));
        }
        let content = host
            .content(view)
            .ok_or_else(|| anyhow!("content source is missing"))?;
        let source = &content.source;
        match content.language.as_str() {
            "svg" => {
                let root = self.svg(source)?;
                host.show_shared_root(view, root);
            }
            "json-render" => {
                let root =
                    catalog::render_json(source, host.has_feature("widgets.table.filterable.v1"))?;
                host.show(view, root);
            }
            language => {
                catalog::check_source(source)?;
                return Err(anyhow!("unsupported visualization language {language:?}"));
            }
        }
        Ok(())
    }
}

const SAMPLE: &str = r#"{"type":"stack","gap":"medium","children":[{"type":"metric","label":"Выполнено","value":"24","detail":"Синтетический пример"},{"type":"bar_chart","unit":"задач","bars":[{"label":"Пн","value":6},{"label":"Вт","value":10},{"label":"Ср","value":8}]},{"type":"table","columns":["Этап","Состояние"],"rows":[["Проверка","Готово"],["Выпуск","Ожидает"]]}]}"#;

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn svg_reuses_only_a_live_exact_source_without_caching_errors() {
        let mut ext = Visualizations::default();
        let first = r#"<svg width="24" height="8"><!--α--></svg>"#;
        let next = r#"<svg width="24" height="8"><!--β--></svg>"#;
        let a = ext.svg(first).unwrap();
        let a2 = ext.svg(first).unwrap();
        assert!(Arc::ptr_eq(&a, &a2));
        for bad in ["  ".to_owned(), "x".repeat(256 * 1024 + 1)] {
            assert_eq!(
                ext.svg(&bad).unwrap_err().to_string(),
                catalog::render_svg(&bad).unwrap_err().to_string()
            );
        }
        assert!(Arc::ptr_eq(&a, &ext.svg(first).unwrap()));
        let b = ext.svg(next).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(*b, catalog::render_svg(next).unwrap());
        assert_eq!(*a, catalog::render_svg(first).unwrap());
        drop(b);
        assert!(ext.last_svg.upgrade().is_none());
        let again = ext.svg(next).unwrap();
        assert_eq!(*again, catalog::render_svg(next).unwrap());
    }

    #[test]
    fn visible_demos_share_only_the_catalog_output_and_release_it_afterwards() {
        let mut displays = Visualizations::default();
        let root = displays.preview().unwrap();
        assert!(Arc::ptr_eq(&root, &displays.preview().unwrap()));
        // If the fixture starts using an optional filter, revisit its presentation key.
        assert_eq!(*root, catalog::render_json(SAMPLE, true).unwrap());
        assert_eq!(root["children"][1]["type"], "bar_chart");
        assert_eq!(root["children"][2]["rows"][0][1], "Готово");
        drop(root);
        assert!(displays.preview.upgrade().is_none());
    }
}

fn main() {
    run(Visualizations::default());
}
