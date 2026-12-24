//! The package interprets completed fenced sources; the host only mounts
//! its public native content surface and keeps the original source intact.

mod catalog;
#[path = "../../../support/encoded_byte_budget.rs"]
mod encoded_byte_budget;

use std::sync::{Arc, Weak};

use anyhow::anyhow;
use encoded_byte_budget::EncodedByteBudget;
use proteus_extension::{Content, Extension, Host, Result, Surface, Value, run};

#[derive(Default)]
struct Visualizations {
    // The SDK owns the displayed sample; the package doesn't pin it after close/rebind.
    preview: Weak<Value>,
    // A split view can alternate between two sources. Only mounted SDK
    // views own SVG bytes; these two hints are weak and most-recent first.
    last_svg: [Weak<Value>; 2],
    // A single small validated tree. It never owns a second source buffer.
    last_json: Option<JsonMemo>,
}

struct JsonMemo {
    owner: Pane,
    sibling: Option<Pane>,
    filterable: bool,
    root: Arc<Value>,
}

struct Pane {
    view: String,
    source: Weak<Content>,
}

impl Pane {
    fn mounted(view: &str, content: &Arc<Content>) -> Self {
        Self { view: view.to_owned(), source: Arc::downgrade(content) }
    }
}

impl JsonMemo {
    fn matches(&self, input: &Content, filters: bool) -> bool {
        self.filterable == filters
            && self.owner.source.upgrade()
                .or_else(|| self.sibling.as_ref()?.source.upgrade())
                .is_some_and(|source| source.source == input.source)
    }

    fn remember_pane(&mut self, view: &str, input: &Arc<Content>) {
        if self.owner.view == view {
            self.owner.source = Arc::downgrade(input);
        } else if let Some(sibling) = self.sibling.as_mut().filter(|pane| pane.view == view) {
            sibling.source = Arc::downgrade(input);
        } else if view.len() <= 256 {
            // One bounded backup is enough for the common two-pane case.
            // Neither pane owns the input, and there is still just one cached tree.
            self.sibling = Some(Pane::mounted(view, input));
        }
    }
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
    fn json_widgets(
        &mut self,
        view: &str,
        input: &Arc<Content>,
        filters: bool,
    ) -> Result<Arc<Value>> {
        if let Some(last) = self.last_json.as_mut().filter(|last| last.matches(input, filters)) {
            last.remember_pane(view, input);
            return Ok(Arc::clone(&last.root));
        }

        // Only a new successful, small output replaces the old entry.
        // Release it before parsing an unrelated or oversized document.
        self.last_json = None;
        let root = Arc::new(catalog::render_json(&input.source, filters)?);
        if input.source.len() <= 16 * 1024 {
            let mut budget = EncodedByteBudget::new(0, 32 * 1024, "JSON widget cache limit");
            if serde_json::to_writer(&mut budget, &*root).is_ok() {
                self.last_json = Some(JsonMemo {
                    owner: Pane::mounted(view, input),
                    sibling: None,
                    filterable: filters,
                    root: Arc::clone(&root),
                });
            }
        }
        Ok(root)
    }

    fn release_json(&mut self, view: &str) {
        let Some(cached) = &mut self.last_json else { return };
        if cached.owner.view == view {
            if let Some(sibling) = cached.sibling.take().filter(|pane| pane.source.strong_count() > 0) {
                cached.owner = sibling;
            } else {
                self.last_json = None;
            }
        } else if cached.sibling.as_ref().is_some_and(|pane| pane.view == view) {
            cached.sibling = None;
        }
    }

    fn svg(&mut self, source: &str) -> Result<Arc<Value>> {
        // Raw SVG depends on its exact source, not the window's features.
        for index in 0..self.last_svg.len() {
            if let Some(root) = self.last_svg[index].upgrade()
                && root.get("source").and_then(Value::as_str) == Some(source)
            {
                self.last_svg.swap(0, index);
                return Ok(root);
            }
        }
        let root = Arc::new(catalog::render_svg(source)?);
        let previous = std::mem::replace(&mut self.last_svg[0], Arc::downgrade(&root));
        if previous.strong_count() != 0 {
            self.last_svg[1] = previous;
        }
        Ok(root)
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
            self.release_json(view);
            host.show_shared_root(view, self.preview()?);
            return Ok(());
        }
        if surface != Surface::Content {
            self.release_json(view);
            return Err(anyhow!("visualizations require a content surface"));
        }
        let content = host.share_content(view).ok_or_else(|| {
            self.release_json(view);
            anyhow!("content source is missing")
        })?;
        let source = &content.source;
        match content.language.as_str() {
            "svg" => {
                self.release_json(view);
                let root = self.svg(source)?;
                host.show_shared_root(view, root);
            }
            "json-render" => {
                let root = self.json_widgets(
                    view,
                    &content,
                    host.has_feature("widgets.table.filterable.v1"),
                )?;
                host.show_transient_root(view, root);
            }
            language => {
                self.release_json(view);
                catalog::check_source(source)?;
                return Err(anyhow!("unsupported visualization language {language:?}"));
            }
        }
        Ok(())
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.release_json(view);
    }
}

const SAMPLE: &str = r#"{"type":"stack","gap":"medium","children":[{"type":"metric","label":"Выполнено","value":"24","detail":"Синтетический пример"},{"type":"bar_chart","unit":"задач","bars":[{"label":"Пн","value":6},{"label":"Вт","value":10},{"label":"Ср","value":8}]},{"type":"table","columns":["Этап","Состояние"],"rows":[["Проверка","Готово"],["Выпуск","Ожидает"]]}]}"#;

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn repeated_json_panes_share_the_validated_tree_without_owning_the_input() {
        let mut displays = Visualizations::default();
        let source = format!(
            r#"{{"type":"table","columns":["Name"],"rows":[{}]}}"#,
            (0..400)
                .map(|n| format!(r#"["file {n:04}"]"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        let input = |revision| {
            Arc::new(Content {
                language: "json-render".into(),
                source: source.clone(),
                context: Value::Null,
                source_revision: Some(revision),
            })
        };
        let first_input = input(1);
        let first = displays.json_widgets("first", &first_input, false).unwrap();
        let before = Arc::strong_count(&first_input);
        let mut reused = 0;
        for n in 2..34 {
            let next = displays
                .json_widgets(&format!("pane-{n}"), &input(n), false)
                .unwrap();
            assert_eq!(*next, *first);
            reused += usize::from(Arc::ptr_eq(&first, &next));
        }
        assert_eq!(reused, 32, "identical mounted table was decoded again");
        assert_eq!(Arc::strong_count(&first_input), before);
        let other = displays
            .json_widgets("feature", &first_input, true)
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &other));
        let other_after_closing_sibling = {
            displays.release_json("pane-9");
            displays
                .json_widgets("feature", &first_input, true)
                .unwrap()
        };
        assert!(Arc::ptr_eq(&other, &other_after_closing_sibling));
        displays.release_json("feature");
        assert!(displays.last_json.is_none());

        let oversized = Arc::new(Content {
            source: proteus_extension::json!({
                "type":"text", "text":"ordinary text".repeat(4096)
            })
            .to_string(),
            ..(*first_input).clone()
        });
        assert!(displays.json_widgets("huge", &oversized, false).is_ok());
        assert!(
            displays.last_json.is_none(),
            "large content must remain transient"
        );
    }

    #[test]
    fn closing_the_first_json_owner_keeps_its_still_mounted_sibling() {
        let source = format!(r#"{{"type":"table","columns":["Name"],"rows":[{}]}}"#,
            (0..700).map(|n| format!(r#"["result row {n:04}"]"#)).collect::<Vec<_>>().join(","));
        let input = |n| Arc::new(Content {
            language: "json-render".into(), source: source.clone(),
            context: Value::Null, source_revision: Some(n),
        });
        let first = input(1);
        let sibling = input(2);
        let mut ext = Visualizations::default();
        let expected = ext.json_widgets("original", &first, false).unwrap();
        let shared = ext.json_widgets("sibling", &sibling, false).unwrap();
        assert!(Arc::ptr_eq(&expected, &shared));
        assert_eq!(Arc::strong_count(&first), 1);
        assert_eq!(Arc::strong_count(&sibling), 1);
        ext.release_json("original");
        drop(first);
        let refreshed = ext.json_widgets("sibling", &sibling, false).unwrap();
        assert_eq!(refreshed, expected);
        assert!(Arc::ptr_eq(&expected, &refreshed), "closing a sibling caused a new JSON parse");
        let filtered = ext.json_widgets("sibling", &sibling, true).unwrap();
        assert!(!Arc::ptr_eq(&expected, &filtered));
        let weak = Arc::downgrade(&filtered);
        drop(filtered);
        ext.release_json("sibling");
        assert!(weak.upgrade().is_none(), "no pane should retain the memo");
    }

    #[test]
    fn interleaved_mounted_svgs_reuse_both_exact_roots_without_keeping_them_alive() {
        let paths = r#"<path d="M0 0 L10 10"/>"#.repeat(1024);
        let sources = [
            format!(r#"<svg viewBox="0 0 90 30"><!--left-->{paths}</svg>"#),
            format!(r#"<svg viewBox="0 0 30 90"><!--right-->{paths}</svg>"#),
        ];
        let mut ext = Visualizations::default();
        let mounted = sources.each_ref().map(|source| ext.svg(source).unwrap());
        let mut hits = 0;
        for _ in 0..16 {
            for (source, expected) in sources.iter().zip(&mounted) {
                let rendered = ext.svg(source).unwrap();
                assert_eq!(rendered["source"], source.as_str());
                hits += usize::from(Arc::ptr_eq(&rendered, expected));
            }
        }
        assert_eq!(hits, 32, "redraw rebuilt one of two mounted diagrams");
        let [left, right] = mounted;
        let right_hint = Arc::downgrade(&right);
        drop(right);
        assert!(right_hint.upgrade().is_none());
        // A new pane can use the expired slot without evicting the survivor.
        let replacement = ext.svg(r#"<svg width="5" height="10"/>"#).unwrap();
        assert!(Arc::ptr_eq(&left, &ext.svg(&sources[0]).unwrap()));
        let released = [Arc::downgrade(&left), Arc::downgrade(&replacement)];
        drop((left, replacement));
        assert!(released.iter().all(|root| root.upgrade().is_none()));
    }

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
        assert!(ext.last_svg[0].upgrade().is_none());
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
