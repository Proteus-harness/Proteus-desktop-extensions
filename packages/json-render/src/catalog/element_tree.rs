//! Resolve the root/element-ID form into the same display-only widget tree.

use anyhow::{Context as _, Result, bail};
use serde_json::{Map, Value};

use super::{MAX_DEPTH, MAX_NODES, validate_fields};

pub(super) fn resolve(document: Value) -> Result<Value> {
    let Value::Object(mut document) = document else {
        bail!("catalog entry must be an object");
    };
    validate_fields(&document, &["root", "elements"])?;
    let Some(Value::String(root)) = document.swap_remove("root") else {
        bail!("root must be a string");
    };
    let Some(Value::Object(mut elements)) = document.swap_remove("elements") else {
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
    let Value::Object(mut entry) = elements
        .remove(id)
        .with_context(|| format!("unknown or repeated element {id:?}"))?
    else {
        bail!("catalog entry must be an object");
    };
    validate_fields(&entry, &["type", "props", "children"])?;
    let Some((type_key, Value::String(mut type_name))) = entry.swap_remove_entry("type") else {
        bail!("type must be a string");
    };
    let kind = match type_name.as_str() {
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
    // After taking all three admitted fields, the decoded envelope can
    // become the widget itself when there are no properties to move.
    let children = entry.swap_remove_entry("children");
    let mut props = match entry.swap_remove("props") {
        Some(Value::Object(props)) if !props.is_empty() => props,
        None | Some(Value::Object(_)) => entry,
        _ => bail!("props must be an object"),
    };
    if props.contains_key("type") || props.contains_key("children") {
        bail!("type and children belong on the element, outside props");
    }
    let children = match children {
        Some((key, Value::Array(children))) => Some((key, children)),
        None => None,
        _ => bail!("children must be an array"),
    };
    let mut resolve_child = |child: Value| {
        let child = child
            .as_str()
            .context("child reference must be an element ID")?;
        widget(child, elements, depth + 1)
    };
    match (kind, children) {
        // Preserve omission on containers, rather than emitting children: [].
        ("stack" | "card", Some((key, children))) => {
            let children = children
                .into_iter()
                .map(resolve_child)
                .collect::<Result<_>>()?;
            props.insert(key, Value::Array(children));
        }
        ("tabs", children) => {
            let children = children.map(|(_, rows)| rows).unwrap_or_default();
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
        (_, Some((_, children))) if !children.is_empty() => {
            bail!("widget {kind:?} cannot have children")
        }
        _ => {}
    }
    if type_name != kind {
        // Reuse the decoded buffer when it fits exactly, without retaining
        // spare capacity or growing the old buffer for a longer alias.
        if type_name.capacity() == kind.len() {
            type_name.clear();
            type_name.push_str(kind);
        } else {
            type_name = kind.into();
        }
    }
    props.insert(type_key, Value::String(type_name));
    Ok(Value::Object(props))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bare_containers_move_the_children_key_and_keep_the_declared_order() {
        let document = json!({"root":"r", "elements":{
            "r":{"children":["b","a"], "type":"Stack"},
            "a":{"type":"Stack","props":{}},
            "b":{"type":"Card","props":{},"children":[]}
        }});
        let key = |node: &Value| {
            node.as_object()
                .unwrap()
                .get_key_value("children")
                .unwrap()
                .0
                .as_ptr()
        };
        let root_key = key(&document["elements"]["r"]);
        let card_key = key(&document["elements"]["b"]);
        let widget = resolve(document).unwrap();
        assert_eq!(
            widget,
            json!({"type":"stack","children":[
                {"type":"card","children":[]}, {"type":"stack"}
            ]})
        );
        assert_eq!(key(&widget), root_key);
        assert_eq!(key(&widget["children"][0]), card_key);
    }

    #[test]
    fn normalization_reuses_the_owned_name_when_the_capacity_matches() {
        let mut document = json!({"root":"row", "elements":{
            "row":{"props":{"text":"Alpha"}}
        }});
        let name: Box<str> = Box::from("Text");
        let original = name.as_ptr();
        document["elements"]["row"]["type"] = Value::String(name.into_string());
        let widget = resolve(document).unwrap();
        assert_eq!(widget, json!({"text":"Alpha","type":"text"}));
        assert_eq!(widget["type"].as_str().unwrap().as_ptr(), original);
    }
}
