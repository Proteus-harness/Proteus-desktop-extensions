//! Resolve the root/element-ID form into the same display-only widget tree.

use std::collections::HashSet;

use anyhow::{Context as _, Result, bail};
use serde_json::{Map, Value, json};

use super::{MAX_DEPTH, MAX_NODES, array, object, string};

pub(super) fn resolve(document: &Value) -> Result<Value> {
    let document = object(document, &["root", "elements"])?;
    let root = string(document, "root")?;
    let elements = document
        .get("elements")
        .and_then(Value::as_object)
        .context("elements must be an object")?;
    if elements.len() > MAX_NODES {
        bail!("visualization exceeds {MAX_NODES} widgets");
    }
    let mut visited = HashSet::new();
    let root = widget(root, elements, &mut visited, 0)?;
    if visited.len() != elements.len() {
        bail!("some elements are unreachable from the root");
    }
    Ok(root)
}

fn widget<'a>(
    id: &'a str,
    elements: &'a Map<String, Value>,
    visited: &mut HashSet<&'a str>,
    depth: usize,
) -> Result<Value> {
    if depth > MAX_DEPTH {
        bail!("visualization exceeds {MAX_DEPTH} levels");
    }
    let entry = elements
        .get(id)
        .with_context(|| format!("unknown element {id:?}"))?;
    if !visited.insert(id) {
        bail!("element {id:?} is referenced more than once");
    }
    let entry = object(entry, &["type", "props", "children"])?;
    let kind = match string(entry, "type")? {
        "Stack" | "stack" => "stack",
        "Card" | "card" => "card",
        "Text" | "text" => "text",
        "Metric" | "metric" => "metric",
        "Table" | "table" => "table",
        "BarChart" | "bar_chart" => "bar_chart",
        "Tabs" | "tabs" => "tabs",
        "Svg" | "SVG" | "svg" => "svg",
        other => bail!("unsupported display widget {other:?}"),
    };
    let mut props = match entry.get("props") {
        Some(Value::Object(props)) => props.clone(),
        None => Map::new(),
        _ => bail!("props must be an object"),
    };
    if props.contains_key("type") || props.contains_key("children") {
        bail!("type and children belong on the element, outside props");
    }
    let children = if entry.contains_key("children") {
        array(entry, "children")?
    } else {
        &[]
    };
    let mut resolve_child = |child: &'a Value| {
        let child = child
            .as_str()
            .context("child reference must be an element ID")?;
        widget(child, elements, visited, depth + 1)
    };
    match kind {
        "stack" | "card" => {
            let children = children.iter().map(resolve_child).collect::<Result<_>>()?;
            props.insert("children".into(), Value::Array(children));
        }
        "tabs" => {
            let labels = props.remove("labels").context("tabs need labels")?;
            let labels = labels.as_array().context("labels must be an array")?;
            if labels.len() != children.len() {
                bail!("tabs need one child per label");
            }
            if let Some(key) = props.keys().next() {
                bail!("unsupported field {key:?}");
            }
            let tabs = labels
                .iter()
                .zip(children)
                .map(|(label, child)| {
                    let label = label.as_str().context("tab label must be a string")?;
                    Ok(json!({"label": label, "children": [resolve_child(child)?]}))
                })
                .collect::<Result<_>>()?;
            props.insert("tabs".into(), Value::Array(tabs));
        }
        _ if !children.is_empty() => bail!("widget {kind:?} cannot have children"),
        "metric" => {
            if let Some(value) = props.get_mut("value") {
                display_scalar(value);
            }
        }
        "table" => {
            if let Some(Value::Array(rows)) = props.get_mut("rows") {
                for row in rows.iter_mut().filter_map(Value::as_array_mut) {
                    row.iter_mut().for_each(display_scalar);
                }
            }
        }
        _ => {}
    }
    props.insert("type".into(), Value::String(kind.into()));
    Ok(Value::Object(props))
}

fn display_scalar(value: &mut Value) {
    if value.is_number() || value.is_boolean() {
        *value = Value::String(value.to_string());
    }
}
