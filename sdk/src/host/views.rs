//! Borrowed wire envelopes for owned roots and immutable shared widget trees.
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

use super::{Host, set_view};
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
        matches: impl Fn(&Self, &str) -> bool,
    ) {
        // Callbacks can change the active scope. Freeze only membership and
        // order here; render_view still resolves the live view and context.
        // The caller already owns the preferred ID. Keep it only if it
        // belongs to this snapshot, without cloning or rotating the list.
        let mut preferred = None;
        let mut others = Vec::new();
        for view in self.views.keys().filter(|view| matches(self, view)) {
            if first == Some(view.as_str()) {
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
        self.send_ref(&View {
            session_dir: self.session.as_deref(),
            view,
            root: &root,
            title,
            sequence: self.sequence(view),
            source_revision: self
                .content(view)
                .and_then(|content| content.source_revision),
            content_render: self.content_render_enabled(view).then_some(delivery),
            keys,
        });
        let keep = matches!(on_content, OnContent::Retain)
            || self.surface(view) != Some(crate::Surface::Content);
        set_view(&mut self.shown, view, keep.then_some(root));
    }

    pub(super) fn failed(&self, view: &str, error: &str) {
        if self.surface(view) == Some(crate::Surface::Content) {
            self.send_content_error(view, error);
            return;
        }
        // Прежний вид остаётся под ошибкой, его элементы работают дальше.
        let notice = Shown::Owned(row(vec![
            text(error).with("tone", "danger"),
            button("Повторить", "refresh").with("icon", "refresh-cw"),
        ]));
        let children: &[&Shown] = match self.shown.get(view).and_then(Option::as_ref) {
            Some(previous) => &[&notice, previous],
            None => &[&notice],
        };
        self.send_ref(&Failure {
            session_dir: self.session.as_deref(),
            view,
            sequence: self.sequence(view),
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
        host.views.insert("v".into(), (Surface::Content, None));
        host.show("v", ui::text("rendered content"));
        assert!(host.is_shown("v"));
        assert!(host.shown["v"].is_none());
        host.failed("v", "replacement failed");
        assert_eq!(host.sent.borrow().last().unwrap()["type"], "content_error");

        // Shared publications may be the strong owner for a package's weak cache.
        let root = Arc::new(ui::text("shared content"));
        let weak = Arc::downgrade(&root);
        host.show_shared_root("v", root);
        assert!(weak.upgrade().is_some());
        host.show("v", ui::text("owned content again"));
        assert!(weak.upgrade().is_none());

        host.views.insert("page".into(), (Surface::Page, None));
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
            host.views.insert("v".into(), (surface, None));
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
        host.views.insert("figure".into(), (Surface::Page, None));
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
        host.views.insert("file".into(), (Surface::Document, None));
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
        host.views.insert("v".into(), (Surface::Content, None));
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
        host.views.insert("page".into(), (Surface::Page, None));
        let column = ui::SharedColumn::new("medium", vec![Arc::new(ui::text("first"))]);
        host.show_transient_column("page", column);
        host.failed("page", "retry");
        let sent = host.sent.borrow();
        assert_eq!(sent[1]["root"]["children"][1], sent[0]["root"]);
    }

    #[test]
    fn content_column_delivers_without_pinning_the_renderers_previous_widgets() {
        let mut host = Host::default();
        host.views.insert("md".into(), (Surface::Content, None));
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

        host.views.insert("figure".into(), (Surface::Content, None));
        host.failed("figure", "old revision");
        assert_eq!(host.sent.borrow().last().unwrap()["type"], "content_error");
        assert_eq!(cached.strong_count(), 1);

        host.views.insert("figure".into(), (Surface::Page, None));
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
}
