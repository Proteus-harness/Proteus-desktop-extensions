//! Resolve the root/element-ID form into the same display-only widget tree.

use anyhow::{Context as _, Result, bail};
use serde_json::{Map, Value};

use super::{MAX_NODES, WidgetKind, check_depth, validate_fields};

pub(super) fn open(document: Value) -> Result<(Value, Option<Map<String, Value>>)> {
    let mut document = match document {
        Value::Object(fields) if fields.contains_key("elements") => fields,
        inline => return Ok((inline, None)),
    };
    validate_fields(&document, &["root", "elements"])?;
    let Some(Value::String(root)) = document.swap_remove("root") else {
        bail!("root must be a string");
    };
    let Some(Value::Object(elements)) = document.swap_remove("elements") else {
        bail!("elements must be an object");
    };
    if elements.len() > MAX_NODES {
        bail!("visualization exceeds {MAX_NODES} widgets");
    }
    Ok((Value::String(root), Some(elements)))
}

// Decompose one envelope. Child IDs stay in their original slots for the shared traversal.
pub(super) fn unpack(
    value: &mut Value,
    elements: &mut Map<String, Value>,
    depth: usize,
) -> Result<(WidgetKind, Vec<Value>)> {
    let id = value
        .as_str()
        .context("child reference must be an element ID")?;
    check_depth(depth)?;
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
    let (kind, canonical) = WidgetKind::parse(&type_name, true)?;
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
    let mut tab_labels = Vec::new();
    match (kind, children) {
        (WidgetKind::Stack | WidgetKind::Card, Some((key, children))) => {
            props.insert(key, Value::Array(children));
        }
        (WidgetKind::Tabs, children) => {
            let tabs = children.map(|(_, rows)| rows).unwrap_or_default();
            let Value::Array(labels) = props.remove("labels").context("tabs need labels")? else {
                bail!("labels must be an array");
            };
            if labels.len() != tabs.len() {
                bail!("tabs need one child per label");
            }
            if let Some(key) = props.keys().next() {
                bail!("unsupported field {key:?}");
            }
            tab_labels = labels;
            props.insert("tabs".into(), Value::Array(tabs));
        }
        (_, Some((_, children))) if !children.is_empty() => {
            bail!("widget {canonical:?} cannot have children")
        }
        _ => {}
    }
    if type_name != canonical {
        // Reuse the decoded buffer when it fits exactly, without retaining
        // spare capacity or growing the old buffer for a longer alias.
        if type_name.capacity() == canonical.len() {
            type_name.clear();
            type_name.push_str(canonical);
        } else {
            type_name = canonical.into();
        }
    }
    props.insert(type_key, Value::String(type_name));
    *value = Value::Object(props);
    Ok((kind, tab_labels))
}

#[cfg(test)]
mod tests {
    use super::super::render_document;
    use serde_json::Value;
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
        let widget = render_document(document, true).unwrap();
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
        let widget = render_document(document, true).unwrap();
        assert_eq!(widget, json!({"text":"Alpha","type":"text"}));
        assert_eq!(widget["type"].as_str().unwrap().as_ptr(), original);
    }
}
