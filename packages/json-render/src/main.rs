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
}

impl Visualizations {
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
