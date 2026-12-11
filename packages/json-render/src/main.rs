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

impl Visualizations {
    fn svg(&mut self, source: &str) -> Result<Arc<Value>> {
        if let Some(root) = self.last_svg.upgrade()
            && root.get("source").and_then(Value::as_str) == Some(source)
        {
            return Ok(root);
        }
        // Raw SVG's viewport and bytes depend only on its exact source,
        // unlike json-render tables whose shape can depend on host features.
        let root = Arc::new(catalog::render("svg", source, false)?);
        self.last_svg = Arc::downgrade(&root);
        Ok(root)
    }

    fn preview(&mut self) -> Result<Arc<Value>> {
        if let Some(root) = self.preview.upgrade() {
            return Ok(root);
        }
        // The static demo has no filter controls or addressable document state.
        let root = Arc::new(catalog::render("json-render", SAMPLE, false)?);
        self.preview = Arc::downgrade(&root);
        Ok(root)
    }
}

impl Extension for Visualizations {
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
        if content.language == "svg" {
            let root = self.svg(&content.source)?;
            host.show_shared_root(view, root);
            return Ok(());
        }
        let root = catalog::render(
            &content.language,
            &content.source,
            host.has_feature("widgets.table.filterable.v1"),
        )?;
        host.show(view, root);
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
                catalog::render("svg", &bad, true).unwrap_err().to_string()
            );
        }
        assert!(Arc::ptr_eq(&a, &ext.svg(first).unwrap()));
        let b = ext.svg(next).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(*b, catalog::render("svg", next, true).unwrap());
        assert_eq!(*a, catalog::render("svg", first, false).unwrap());
        drop(b);
        assert!(ext.last_svg.upgrade().is_none());
        let again = ext.svg(next).unwrap();
        assert_eq!(*again, catalog::render("svg", next, false).unwrap());
    }

    #[test]
    fn visible_demos_share_only_the_catalog_output_and_release_it_afterwards() {
        let mut displays = Visualizations::default();
        let root = displays.preview().unwrap();
        assert!(Arc::ptr_eq(&root, &displays.preview().unwrap()));
        // If the fixture starts using an optional filter, revisit its presentation key.
        assert_eq!(*root, catalog::render("json-render", SAMPLE, true).unwrap());
        assert_eq!(root["children"][1]["type"], "bar_chart");
        assert_eq!(root["children"][2]["rows"][0][1], "Готово");
        drop(root);
        assert!(displays.preview.upgrade().is_none());
    }
}

fn main() {
    run(Visualizations::default());
}
