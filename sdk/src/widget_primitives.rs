//! Widget primitives shared by the host and UI facade.

use std::sync::Arc;

use crate::value::tight_string;
use serde_json::{Value, json};

/// Adds optional fields to a node.
pub trait Node {
    fn with(self, key: &str, value: impl Into<Value>) -> Value;
    /// Adds the field only when `value` is `Some`.
    fn maybe(self, key: &str, value: Option<impl Into<Value>>) -> Value;
}

impl Node for Value {
    fn with(mut self, key: &str, value: impl Into<Value>) -> Value {
        if let Value::Object(map) = &mut self {
            map.insert(key.to_owned(), value.into());
        }
        self
    }

    fn maybe(self, key: &str, value: Option<impl Into<Value>>) -> Value {
        match value {
            Some(value) => self.with(key, value),
            None => self,
        }
    }
}

// Plain text, loading and empty states all own one tightly sized label.
pub(crate) fn text_node(kind: &'static str, value: String) -> Value {
    json!({"type": kind}).with("text", tight_string(value))
}

pub fn text(value: impl ToString) -> Value {
    text_node("text", value.to_string())
}

/// Stack whose immutable widgets are shared with an extension's render cache.
/// The visible root and error fallback use the same nodes without copying.
#[derive(serde::Serialize)]
pub struct SharedColumn {
    #[serde(rename = "type")]
    kind: &'static str,
    direction: &'static str,
    gap: &'static str,
    children: ColumnChildren,
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum ColumnChildren {
    Owned(Vec<Arc<Value>>),
    Shared(Arc<Vec<Arc<Value>>>),
}

impl SharedColumn {
    pub fn new(gap: &'static str, children: Vec<Arc<Value>>) -> Self {
        Self {
            kind: "stack",
            direction: "column",
            gap,
            children: ColumnChildren::Owned(children),
        }
    }

    /// Reuse an immutable list as well as its widgets across repeated redraws.
    /// Serializes to the same children array as an owned column.
    pub fn with_shared_children(gap: &'static str, children: Arc<Vec<Arc<Value>>>) -> Self {
        Self {
            kind: "stack",
            direction: "column",
            gap,
            children: ColumnChildren::Shared(children),
        }
    }
}

pub fn row(children: Vec<Value>) -> Value {
    json!({"type": "stack", "direction": "row"}).with("children", Value::Array(children))
}

pub fn button(label: &str, action: &str) -> Value {
    json!({"type": "button", "label": label, "action": action, "value": null})
}
