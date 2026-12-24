//! Borrowed wire envelopes for owned roots and immutable shared widget trees.
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

use super::{Host, ViewRoute};
use crate::Extension;
use crate::widget_primitives::{Node as _, SharedColumn, button, row, text};

// Content errors fall back to source; only a renderer relying on a
// shared publication needs the SDK to keep that root alive after delivery.
pub(super) enum OnContent {
    Retain,
    Release,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Shown {
    Owned(Value),
    Shared(Arc<Value>),
    Column(SharedColumn),
    Fill(Fill<Vec<Arc<Value>>>),
}

/// Only a retained root owns an allocation. Most Content views record
/// delivery without pinning the renderer's widgets, and updates to a
/// retained root reuse its slot.
#[derive(Default)]
pub(super) enum Publication {
    #[default]
    Unpublished,
    Released,
    Retained(Box<Shown>),
}

impl Publication {
    pub(super) fn was_shown(&self) -> bool {
        !matches!(self, Self::Unpublished)
    }

    fn root(&self) -> Option<&Shown> {
        match self {
            Self::Retained(root) => Some(root),
            _ => None,
        }
    }

    fn replace(&mut self, root: Option<Shown>) {
        match (self, root) {
            (Self::Retained(previous), Some(next)) => **previous = next,
            (slot, Some(next)) => *slot = Self::Retained(Box::new(next)),
            (slot, None) => *slot = Self::Released,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "view")]
struct View<'a> {
    session_dir: Option<&'a str>,
    view: &'a str,
    root: &'a Shown,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    sequence: u64,
    source_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_render: Option<super::content_requests::ContentRender<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keys: Option<Value>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "view")]
struct Failure<'a> {
    session_dir: Option<&'a str>,
    view: &'a str,
    sequence: u64,
    keys: Value,
    root: Fill<&'a [&'a Shown]>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "fill")]
pub(super) struct Fill<T> {
    pub(super) children: T,
}

impl Host {
    pub(super) fn render_matching_views(
        &mut self,
        extension: &mut dyn Extension,
        first: Option<&str>,
        matches: impl Fn(&Self, &super::ViewRoute) -> bool,
    ) {
        // Callbacks can change the active scope. Freeze only membership and
        // order here; render_view still resolves the live view and context.
        // The caller already owns the preferred ID. Keep it only if it
        // belongs to this snapshot, without cloning or rotating the list.
        let mut preferred = None;
        let mut others = Vec::new();
        for (view, _) in self
            .routes
            .iter()
            .filter(|(_, route)| !route.hidden && matches(self, route))
        {
            if first == Some(view.as_ref()) {
                preferred = first;
            } else {
                others.push(view.clone());
            }
        }
        if let Some(view) = preferred {
            self.render_view(extension, view);
        }
        for view in others {
            self.render_view(extension, &view);
        }
    }

    /// Publish a panel normally, except when its exact plain root is already
    /// displayed and an idle timer or HTTP completion just rechecked it.
    /// Does not suppress explicit requests, action replies, or error recovery.
    pub fn show_panel_on_change(&mut self, view: &str, root: Value) {
        if self.is_background_render()
            && self.routes.get(view).is_some_and(|route| {
                route.surface == Some(crate::Surface::Panel)
                    && route.background_panel_root.get()
                    && matches!(route.publication.root(), Some(Shown::Owned(previous))
                        if Self::same_render_key(previous, &root))
            })
        {
            return;
        }
        self.show(view, root);
        if let Some(route) = self.routes.get(view)
            && route.surface == Some(crate::Surface::Panel)
        {
            route.background_panel_root.set(true);
        }
    }

    pub(super) fn show_root(
        &mut self,
        view: &str,
        root: Shown,
        on_content: OnContent,
        title: Option<&str>,
        keys: Option<Value>,
    ) {
        // Typed roots always count as delivered; only Content gets ACK metadata.
        let delivery = self.record_content_output(view, false);
        let route = self.routes.get(view);
        let content_render = (self.content_requests.enabled
            && route.is_some_and(|route| route.surface == Some(crate::Surface::Content)))
        .then_some(delivery);
        self.send_ref(&View {
            session_dir: self.session.as_deref(),
            view,
            root: &root,
            title,
            sequence: route.map_or(0, |route| route.sequence),
            source_revision: route.and_then(ViewRoute::source_revision),
            content_render,
            keys,
        });
        if let Some(route) = self.routes.get_mut(view) {
            route.background_panel_root.set(false);
            let keep = matches!(on_content, OnContent::Retain)
                || route.surface != Some(crate::Surface::Content);
            route.publication.replace(keep.then_some(root));
        } else if let Some(previous) = self.unbound_roots.get_mut(view) {
            *previous = root;
        } else {
            self.unbound_roots.insert(view.to_owned(), root);
        }
    }

    #[cfg(test)]
    pub(super) fn last_root(&self, view: &str) -> Option<&Shown> {
        self.routes.get(view).map_or_else(
            || self.unbound_roots.get(view),
            |route| route.publication.root(),
        )
    }

    pub(super) fn failed(&self, view: &str, error: &str) {
        let route = self.routes.get(view);
        if let Some(route) = route {
            // The error is drawn over the saved root, not replaced in it.
            route.background_panel_root.set(false);
        }
        if let Some(route) = route.filter(|route| route.surface == Some(crate::Surface::Content)) {
            self.send_content_error(view, route, error);
            return;
        }
        // Прежний вид остаётся под ошибкой, его элементы работают дальше.
        let notice = Shown::Owned(row(vec![
            text(error).with("tone", "danger"),
            button("Повторить", "refresh").with("icon", "refresh-cw"),
        ]));
        let children: &[&Shown] = match route.map_or_else(
            || self.unbound_roots.get(view),
            |route| route.publication.root(),
        ) {
            Some(previous) => &[&notice, previous],
            None => &[&notice],
        };
        self.send_ref(&Failure {
            session_dir: self.session.as_deref(),
            view,
            sequence: route.map_or(0, |route| route.sequence),
            keys: serde_json::json!({}),
            root: Fill { children },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Surface, json, ui};
    use std::sync::Arc;

    #[test]
    fn owned_content_remembers_delivery_without_retaining_its_tree() {
        let mut host = Host::default();
        host.fixture_view("v", Surface::Content);
        host.show("v", ui::text("rendered content"));
        assert!(host.is_shown("v"));
        assert!(host.last_root("v").is_none());
        host.failed("v", "replacement failed");
        assert_eq!(host.sent.borrow().last().unwrap()["type"], "content_error");

        // Shared publications may be the strong owner for a package's weak cache.
        let root = Arc::new(ui::text("shared content"));
        let weak = Arc::downgrade(&root);
        host.show_shared_root("v", root);
        assert!(weak.upgrade().is_some());
        host.show("v", ui::text("owned content again"));
        assert!(weak.upgrade().is_none());

        host.fixture_view("page", Surface::Page);
        host.show("page", ui::text("keep me"));
        host.failed("page", "failed");
        assert_eq!(
            host.sent.borrow().last().unwrap()["root"]["children"][1],
            ui::text("keep me")
        );
    }

    #[test]
    fn transient_root_releases_only_on_content_after_delivery() {
        for surface in [Surface::Content, Surface::Preview] {
            let mut host = Host::default();
            host.fixture_view("v", surface);
            let root = Arc::new(ui::svg("<svg/>", 12.0, 12.0));
            let weak = Arc::downgrade(&root);
            host.show_shared_root("v", root.clone());
            host.show_transient_root("v", root);
            assert!(host.is_shown("v"));
            assert_eq!(weak.upgrade().is_none(), surface == Surface::Content);
            host.failed("v", "failed");
            let sent = host.sent.borrow();
            assert_eq!(sent[0], sent[1]);
            if surface == Surface::Content {
                assert_eq!(sent[2]["type"], "content_error");
            } else {
                assert_eq!(sent[2]["root"]["children"][1], sent[0]["root"]);
            }
        }
    }

    #[test]
    fn shared_root_preserves_wire_and_lives_until_replaced() {
        let mut host = Host::default();
        let root = Arc::new(ui::svg("<svg><!-- shared 🧪 --></svg>", 100.0, 200.0));
        let retained = Arc::downgrade(&root);
        host.fixture_view("figure", Surface::Page);
        host.show("figure", root.as_ref().clone());
        host.show_shared_root("figure", root);
        let frames = host.sent.borrow();
        assert_eq!(frames[0].to_string(), frames[1].to_string());
        drop(frames);

        host.failed("figure", "fallback");
        let frames = host.sent.borrow();
        assert_eq!(frames[2]["root"]["children"][1], frames[0]["root"]);
        drop(frames);
        assert_eq!(retained.strong_count(), 1);

        host.show("figure", ui::text("replacement"));
        assert!(retained.upgrade().is_none());
    }

    #[test]
    fn shared_fill_is_the_same_view_and_error_fallback() {
        let mut host = Host::default();
        let content = Arc::new(ui::code("content", "shared 🧪", "text"));
        let header = Arc::new(ui::text("header"));
        let expected = ui::fill(vec![(*header).clone(), (*content).clone()]);
        host.fixture_view("file", Surface::Document);
        host.show_shared_fill("file", vec![header, Arc::clone(&content)]);
        assert_eq!(
            host.sent.borrow().last().unwrap()["root"].to_string(),
            expected.to_string()
        );
        assert_eq!(Arc::strong_count(&content), 2);
        for _ in 0..2 {
            host.failed("file", "failure");
            assert_eq!(
                host.sent.borrow().last().unwrap()["root"]["children"][1],
                expected
            );
            assert_eq!(Arc::strong_count(&content), 2);
        }
        host.show("file", expected);
        assert_eq!(Arc::strong_count(&content), 1);
    }

    #[test]
    fn shared_content_column_keeps_weak_cache_until_replaced() {
        let mut host = Host::default();
        host.fixture_view("v", Surface::Content);
        let segment = Arc::new(ui::text("first"));
        let weak = Arc::downgrade(&segment);
        host.show_shared_column("v", ui::SharedColumn::new("medium", vec![segment]));
        assert!(weak.upgrade().is_some());
        host.failed("v", "bad revision");
        assert!(weak.upgrade().is_some());
        host.show("v", ui::text("replacement"));
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn transient_column_keeps_non_content_fallback() {
        let mut host = Host::default();
        host.fixture_view("page", Surface::Page);
        let column = ui::SharedColumn::new("medium", vec![Arc::new(ui::text("first"))]);
        host.show_transient_column("page", column);
        host.failed("page", "retry");
        let sent = host.sent.borrow();
        assert_eq!(sent[1]["root"]["children"][1], sent[0]["root"]);
    }

    #[test]
    fn content_column_delivers_without_pinning_the_renderers_previous_widgets() {
        let mut host = Host::default();
        host.fixture_view("md", Surface::Content);
        let segment = Arc::new(ui::text("first"));
        let weak = Arc::downgrade(&segment);
        host.show_transient_column("md", ui::SharedColumn::new("medium", vec![segment.clone()]));
        assert!(host.is_shown("md"));
        assert_eq!(
            host.sent.borrow().last().unwrap()["root"]["children"][0],
            *segment
        );
        drop(segment);
        assert!(weak.upgrade().is_none());
        host.failed("md", "bad revision");
        assert_eq!(host.sent.borrow().last().unwrap()["type"], "content_error");
    }

    #[test]
    fn shown_column_shares_one_allocation_until_replaced() {
        let mut host = Host::default();
        let widget = Arc::new(ui::text("shared 🧪"));
        let cached = Arc::downgrade(&widget);
        host.show_shared_column(
            "figure",
            ui::SharedColumn::new("medium", vec![widget.clone()]),
        );
        assert_eq!(Arc::strong_count(&widget), 2);
        drop(widget);

        host.fixture_view("figure", Surface::Content);
        host.failed("figure", "old revision");
        assert_eq!(host.sent.borrow().last().unwrap()["type"], "content_error");
        assert_eq!(cached.strong_count(), 1);

        host.fixture_view("figure", Surface::Page);
        for _ in 0..2 {
            host.failed("figure", "fallback");
            let sent = host.sent.borrow();
            let previous = &sent.last().unwrap()["root"]["children"][1];
            assert_eq!(previous["children"], json!([ui::text("shared 🧪")]));
            assert_eq!(cached.strong_count(), 1);
        }

        host.show("figure", ui::text("replacement"));
        assert!(cached.upgrade().is_none());
    }

    #[test]
    fn unbound_output_moves_into_the_first_route_without_admitting_it_early() {
        #[derive(Default)]
        struct Probe {
            close_saw_root: bool,
        }
        impl Extension for Probe {
            fn render(
                &mut self,
                _host: &mut Host,
                _view: &str,
                _surface: Surface,
                _argument: Option<&str>,
            ) -> crate::Result {
                anyhow::bail!("first render unavailable")
            }
            fn closed(&mut self, host: &mut Host, view: &str) {
                self.close_saw_root = host.is_shown(view);
            }
        }

        let mut host = Host::default();
        let mut extension = Probe::default();
        let shared = Arc::new(ui::text("unbound"));
        let weak = Arc::downgrade(&shared);
        host.show_shared_root("panel", shared);
        assert!(host.is_shown("panel"));
        assert!(host.surface("panel").is_none());
        assert!(
            host.handle(&mut extension, json!({"type":"close","view":"panel"}))
                .is_err()
        );
        assert!(
            host.handle(&mut extension, json!({"type":"action","view":"panel"}))
                .is_err()
        );
        let open = json!({"type":"render","context":"w","view":"panel","surface":"panel"});
        host.handle(&mut extension, open.clone()).unwrap();
        assert_eq!(
            host.sent.borrow().last().unwrap()["root"]["children"][1],
            ui::text("unbound")
        );
        assert!(host.unbound_roots.is_empty());
        assert!(weak.upgrade().is_some());
        host.handle(&mut extension, json!({"type":"close","view":"panel"}))
            .unwrap();
        assert!(extension.close_saw_root);
        assert!(!host.is_shown("panel"));
        assert!(weak.upgrade().is_none());
        host.handle(&mut extension, open).unwrap();
        assert_eq!(
            host.sent.borrow().last().unwrap()["root"]["children"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn retaining_replacement_reuses_the_publication_slot() {
        let mut host = Host::default();
        host.fixture_view("panel", Surface::Panel);
        host.show("panel", ui::text("first"));
        let address = host.last_root("panel").unwrap() as *const Shown;
        host.show("panel", ui::text("second"));
        assert_eq!(host.last_root("panel").unwrap() as *const Shown, address);
    }
}

#[cfg(test)]
#[test]
fn stable_background_panel_uses_only_its_own_clean_exact_root() {
    use crate::{Surface, json, ui};

    let mut host = Host::default();
    host.fixture_view("panel", Surface::Panel);
    let root = json!({"type":"text","text":"stable","hint":"first"});
    host.show_panel_on_change("panel", root.clone());
    assert_eq!(host.sent.borrow().len(), 1);
    host.background_render = true;
    host.show_panel_on_change("panel", root.clone());
    assert_eq!(host.sent.borrow().len(), 1);
    host.failed("panel", "temporary");
    host.show_panel_on_change("panel", root.clone());
    assert_eq!(host.sent.borrow().len(), 3, "must clear the error overlay");
    host.show_with_keys("panel", root.clone(), json!({"escape":"close"}));
    host.show_panel_on_change("panel", root.clone());
    assert_eq!(host.sent.borrow().len(), 5, "must clear other key bindings");
    host.show_panel_on_change("panel", json!({"hint":"first","text":"stable","type":"text"}));
    assert_eq!(host.sent.borrow().len(), 6, "do not conflate JSON field order");
    host.background_render = false;
    host.show_panel_on_change("panel", root.clone());
    assert_eq!(host.sent.borrow().len(), 7, "explicit render always acknowledges");
    host.fixture_view("document", Surface::Document);
    host.background_render = true;
    host.show_panel_on_change("document", ui::text("non-panel"));
    host.show_panel_on_change("document", ui::text("non-panel"));
    assert_eq!(host.sent.borrow().len(), 9);
}
