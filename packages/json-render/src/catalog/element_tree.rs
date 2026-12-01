//! Resolve the root/element-ID form into the same display-only widget tree.

use anyhow::{Context as _, Result, bail};
use serde_json::{Map, Value};

use super::{MAX_DEPTH, MAX_NODES, object, string};

pub(super) fn resolve(mut document: Value) -> Result<Value> {
    let root = string(object(&document, &["root", "elements"])?, "root")?.to_owned();
    let Some(Value::Object(mut elements)) = document.get_mut("elements").map(Value::take) else {
        bail!("elements must be an object");
    };
    if elements.len() > MAX_NODES {
        bail!("visualization exceeds {MAX_NODES} widgets");
    }
    let root = widget(&root, &mut elements, 0)?;
    if !elements.is_empty() {
        bail!("some elements are unreachable from the root");
    }
    Ok(root)
}

fn widget(id: &str, elements: &mut Map<String, Value>, depth: usize) -> Result<Value> {
    if depth > MAX_DEPTH {
        bail!("visualization exceeds {MAX_DEPTH} levels");
    }
    // Consuming each entry moves its props into the output and also rejects
    // cycles and shared references when the same ID is encountered again.
    let mut entry = elements
        .remove(id)
        .with_context(|| format!("unknown or repeated element {id:?}"))?;
    let kind = match string(object(&entry, &["type", "props", "children"])?, "type")? {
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
    let mut props = match entry.get_mut("props").map(Value::take) {
        Some(Value::Object(props)) => props,
        None => Map::new(),
        _ => bail!("props must be an object"),
    };
    if props.contains_key("type") || props.contains_key("children") {
        bail!("type and children belong on the element, outside props");
    }
    let children = match entry.get_mut("children").map(Value::take) {
        Some(Value::Array(children)) => children,
        None => Vec::new(),
        _ => bail!("children must be an array"),
    };
    let mut resolve_child = |child: Value| {
        let child = child
            .as_str()
            .context("child reference must be an element ID")?;
        widget(child, elements, depth + 1)
    };
    match kind {
        "stack" | "card" => {
            let children = children
                .into_iter()
                .map(resolve_child)
                .collect::<Result<_>>()?;
            props.insert("children".into(), Value::Array(children));
        }
        "tabs" => {
            let Value::Array(labels) = props.remove("labels").context("tabs need labels")? else {
                bail!("labels must be an array");
            };
            if labels.len() != children.len() {
                bail!("tabs need one child per label");
            }
            if let Some(key) = props.keys().next() {
                bail!("unsupported field {key:?}");
            }
            let tabs = labels
                .into_iter()
                .zip(children)
                .map(|(label, child)| {
                    if !label.is_string() {
                        bail!("tab label must be a string");
                    }
                    Ok(Value::Object(Map::from_iter([
                        ("label".into(), label),
                        ("children".into(), Value::Array(vec![resolve_child(child)?])),
                    ])))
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
