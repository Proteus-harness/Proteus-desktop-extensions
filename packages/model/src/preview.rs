//! Only the owning view can edit its demo. A live Host is never a write target here.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use crate::settings;
use proteus_extension::{Value, ValueExt, json};

/// Each view owns its navigation and demonstration state.
#[derive(Default)]
pub(super) struct ModelView {
    pub(super) models_open: bool,
    preview: Option<Box<Example>>,
}

struct Example {
    config: Rc<Value>,
    grouped: bool,
}

impl Example {
    fn source(&self) -> settings::Source<'_> {
        settings::Source::Example {
            config: &self.config,
            grouped: self.grouped,
        }
    }
}

thread_local! {
    static EXAMPLE_CATALOG: RefCell<Weak<Value>> = const { RefCell::new(Weak::new()) };
}

/// All untouched demos share their sample catalog. Editing one view detaches
/// only that view; the hint never retains a catalog after its last owner.
fn example_catalog() -> Rc<Value> {
    EXAMPLE_CATALOG.with_borrow_mut(|hint| {
        if let Some(catalog) = hint.upgrade() {
            return catalog;
        }
        let catalog = Rc::new(json!({
            "profile":"Пример", "model":{"provider":"openai_codex","name":"Модель A"},
            "model_options":[
                {"provider":"openai_codex","name":"Модель A","default_reasoning_effort":"high"},
                {"provider":"openai_codex","name":"Модель B","default_reasoning_effort":"low"},
                {"provider":"opencode","name":"Модель C","default_reasoning_effort":"low"},
                {"provider":"opencode","name":"Модель D","default_reasoning_effort":"high"}
            ],
            "controls":{
                "model":{"options":[{"value":"Модель A","name":"Модель A"},{"value":"Модель B","name":"Модель B"}]},
                "reasoning_effort":{"value":"_default","options":[{"value":"_default","name":"По профилю"},{"value":"effort:low","name":"Низкое"},{"value":"effort:high","name":"Высокое"}]}
            }
        }));
        *hint = Rc::downgrade(&catalog);
        catalog
    })
}

impl ModelView {
    pub(super) fn clear_navigation(&mut self) {
        self.models_open = false;
        self.preview = None;
    }

    pub(super) fn retained(&self) -> bool {
        self.models_open || self.preview.is_some()
    }
    fn example(grouped: bool) -> Example {
        Example {
            grouped,
            config: example_catalog(),
        }
    }

    #[cfg(test)]
    pub(super) fn is_preview(&self) -> bool {
        self.preview.is_some()
    }

    // A view can change surface without closing. Never carry a child page
    // across the live/demo boundary, even if the two menus look alike.
    pub(super) fn live(&mut self) -> &mut bool {
        if self.preview.take().is_some() {
            self.models_open = false;
        }
        &mut self.models_open
    }

    pub(super) fn preview(&mut self, grouped: bool) -> (settings::Source<'_>, &mut bool) {
        let sample = self.preview.get_or_insert_with(|| {
            self.models_open = false;
            Box::new(Self::example(grouped))
        });
        (sample.source(), &mut self.models_open)
    }

    // Late edits cannot create a demo or become session commands.
    pub(super) fn edit_preview(&mut self, action: &str, value: &Value) {
        let Some(sample) = self.preview.as_mut() else {
            return;
        };
        match action {
            "model" => {
                let (name, provider) = if let Some(name) = value.as_str() {
                    (name, None)
                } else if let (Some(name), Some(provider)) =
                    (value.opt_str("model"), value.opt_str("provider"))
                {
                    (name, Some(provider))
                } else {
                    return;
                };
                let current = sample.config.at("model");
                let selected_provider = provider.unwrap_or_else(|| current.str("provider"));
                // Grouped rows name both parts of a route. A bare legacy row
                // belongs to the current provider, not another example group.
                if !sample.config.list("model_options").iter().any(|offered| {
                    offered.str("provider") == selected_provider && offered.str("name") == name
                }) {
                    return;
                }
                self.models_open = false;
                if current.str("name") == name && current.str("provider") == selected_provider {
                    return; // A repeat must not detach the shared example.
                }
                if let Some(model) = Rc::make_mut(&mut sample.config).get_mut("model") {
                    model["name"] = json!(name);
                    if let Some(provider) = provider {
                        model["provider"] = json!(provider);
                    }
                }
            }
            "effort" => {
                // Null resets the demo; an invalid step is not a reset.
                let Some(chosen) = value
                    .is_null()
                    .then_some(value)
                    .or_else(|| settings::effort_choice(sample.source(), value))
                    .cloned()
                else {
                    return;
                };
                Rc::make_mut(&mut sample.config)["controls"]["reasoning_effort"]["value"] = chosen;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[test]
fn independent_previews_share_the_unedited_catalog_and_detach_on_edit() {
    let mut views = (0..64).map(|_| ModelView::default()).collect::<Vec<_>>();
    let mut catalogs = std::collections::HashSet::new();
    for (index, view) in views.iter_mut().enumerate() {
        let (source, open) = view.preview(index % 2 == 0);
        assert!(!*open);
        assert_eq!(source.config()["model"]["name"], "Модель A");
        catalogs.insert(source.config() as *const Value);
    }
    views[0].edit_preview("model", &json!({"provider":"opencode","model":"Модель C"}));
    views[1].edit_preview("effort", &Value::Null);
    let selected = views[0].preview(true).0.config();
    assert_eq!(selected["model"]["name"], "Модель C");
    assert_eq!(
        selected["controls"]["reasoning_effort"]["value"],
        "_default"
    );
    let second = views[1].preview(false).0.config();
    assert_eq!(second["model"]["name"], "Модель A");
    assert!(second["controls"]["reasoning_effort"]["value"].is_null());
    for view in &mut views[2..] {
        let unchanged = view.preview(true).0.config();
        assert_eq!(unchanged["model"]["name"], "Модель A");
        assert_eq!(
            unchanged["controls"]["reasoning_effort"]["value"],
            "_default"
        );
    }
    eprintln!(
        "64 unedited model previews: {} distinct catalogs",
        catalogs.len()
    );
    assert_eq!(catalogs.len(), 1);
    drop(views);
    assert!(EXAMPLE_CATALOG.with_borrow(|hint| hint.upgrade().is_none()));
}

#[cfg(test)]
#[test]
fn model_demo_rejects_stale_routes_and_keeps_its_catalog_on_noop() {
    let mut first = ModelView::default();
    let mut sibling = ModelView::default();
    let catalog = sibling.preview(true).0.config() as *const Value;
    let (source, open) = first.preview(true);
    assert_eq!(source.config() as *const Value, catalog);
    *open = true;

    first.edit_preview("model", &json!({"provider":"opencode","model":"Модель A"}));
    let (source, open) = first.preview(true);
    assert_eq!(source.config()["model"]["provider"], "openai_codex");
    assert!(*open, "a stale click should not close the picker");
    assert_eq!(source.config() as *const Value, catalog);

    first.edit_preview("model", &json!({"provider":"openai_codex","model":"Модель A"}));
    let (source, open) = first.preview(true);
    assert!(!*open, "choosing the visible model still closes the picker");
    assert_eq!(source.config() as *const Value, catalog);

    first.edit_preview("model", &json!({"provider":"opencode","model":"Модель C"}));
    first.edit_preview("model", &json!("Модель B"));
    let (source, _) = first.preview(true);
    assert_eq!(
        source.config()["model"],
        json!({"provider":"opencode","name":"Модель C"})
    );
    assert_ne!(source.config() as *const Value, catalog);
    assert_eq!(sibling.preview(true).0.config()["model"]["name"], "Модель A");

    sibling.edit_preview("model", &json!("Модель B"));
    assert_eq!(
        sibling.preview(false).0.config()["model"],
        json!({"provider":"openai_codex","name":"Модель B"})
    );
}
