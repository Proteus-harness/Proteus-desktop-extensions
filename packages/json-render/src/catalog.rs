//! A closed, display-only catalog using the public native widget schema.
//! Invalid data returns a content error, allowing the host's raw fallback.

use anyhow::{Context as _, Result, anyhow, bail};
use proteus_extension::ui;
use serde_json::{Map, Value};

mod element_tree;
mod svg_size;

const MAX_SOURCE: usize = 256 * 1024;
const MAX_DEPTH: usize = 24;
const MAX_NODES: usize = 2_000;

pub(super) fn check_source(source: &str) -> Result<()> {
    if source.len() > MAX_SOURCE {
        bail!("visualization source exceeds 256 KiB");
    }
    Ok(())
}

pub(super) fn render_json(source: &str, table_filters: bool) -> Result<Value> {
    check_source(source)?;
    let document = serde_json::from_str(source).context("invalid json-render source")?;
    render_document(document, table_filters)
}

fn render_document(document: Value, table_filters: bool) -> Result<Value> {
    let (mut root, elements) = element_tree::open(document)?;
    let mut validation = Validation {
        count: 0,
        tab_headers: 0,
        table_filters,
        elements,
        property_error: None,
    };
    check(&mut root, 0, &mut validation)?;
    if validation
        .elements
        .as_ref()
        .is_some_and(|map| !map.is_empty())
    {
        bail!("some elements are unreachable from the root");
    }
    match validation.property_error {
        Some(error) => Err(error),
        None => Ok(root),
    }
}

// The package only chooses the preferred viewport. SVG validation,
// fragment references and drawing belong to the shared host primitive.
// This never treats source as a path or loads assets.
pub(super) fn render_svg(source: &str) -> Result<Value> {
    check_source(source)?;
    if source.trim().is_empty() {
        bail!("svg source is empty");
    }
    let (width, height) = svg_size::dimensions(source);
    Ok(ui::svg(source, width, height))
}

fn object<'a>(value: &'a mut Value, allowed: &[&str]) -> Result<&'a mut Map<String, Value>> {
    let map = value
        .as_object_mut()
        .context("catalog entry must be an object")?;
    validate_fields(map, allowed)?;
    Ok(map)
}

fn validate_fields(map: &Map<String, Value>, allowed: &[&str]) -> Result<()> {
    if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
        bail!("unsupported field {key:?}");
    }
    Ok(())
}

fn string<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("{key} must be a string"))
}

fn array<'a>(map: &'a mut Map<String, Value>, key: &str) -> Result<&'a mut [Value]> {
    map.get_mut(key)
        .and_then(Value::as_array_mut)
        .map(Vec::as_mut_slice)
        .ok_or_else(|| anyhow!("{key} must be an array"))
}

fn optional_flag(map: &Map<String, Value>, key: &str) -> Result<()> {
    if map.get(key).is_some_and(|v| !v.is_boolean()) {
        bail!("{key} must be a boolean");
    }
    Ok(())
}

fn optional_string(map: &Map<String, Value>, key: &str) -> Result<()> {
    if map.get(key).is_some_and(|v| !v.is_null() && !v.is_string()) {
        bail!("{key} must be a string or null");
    }
    Ok(())
}

fn choice(map: &Map<String, Value>, key: &str, allowed: &[&str]) -> Result<()> {
    if let Some(value) = map.get(key)
        && !allowed.contains(
            &value
                .as_str()
                .with_context(|| format!("{key} must be a string"))?,
        )
    {
        bail!("unsupported {key}");
    }
    Ok(())
}

fn tone(map: &Map<String, Value>) -> Result<()> {
    let Some(tone) = map.get("tone") else {
        return Ok(());
    };
    let tone = tone.as_str().context("tone must be a string")?;
    if ["default", "muted", "accent", "success", "warning", "danger"].contains(&tone)
        || tone.len() == 7
            && tone.starts_with('#')
            && tone.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
    {
        return Ok(());
    }
    bail!("tone must be a semantic name or #rrggbb");
}

struct Validation {
    count: usize,
    tab_headers: usize,
    table_filters: bool,
    elements: Option<Map<String, Value>>,
    property_error: Option<anyhow::Error>,
}

impl Validation {
    // Only root/elements lets these display fields contain numbers or booleans.
    fn display_string(&self, value: &mut Value) -> bool {
        let text = match value {
            Value::String(_) => return true,
            Value::Number(number) if self.elements.is_some() => number.to_string(),
            Value::Bool(boolean) if self.elements.is_some() => boolean.to_string(),
            _ => return false,
        };
        *value = Value::String(text);
        true
    }
}

fn children(map: &mut Map<String, Value>, depth: usize, validation: &mut Validation) -> Result<()> {
    if let Some(children) = map.get_mut("children") {
        for child in children
            .as_array_mut()
            .context("children must be an array")?
        {
            check(child, depth + 1, validation)?;
        }
    }
    Ok(())
}

// Both input forms use one catalog; the inline form accepts only canonical
// wire names, while named elements also accept their authored aliases.
#[derive(Clone, Copy)]
enum WidgetKind {
    Stack,
    Card,
    Text,
    Metric,
    Table,
    BarChart,
    Tabs,
    Svg,
}

impl WidgetKind {
    fn parse(spelling: &str, aliases: bool) -> Result<(Self, &'static str)> {
        let found = match spelling {
            "stack" | "Stack" => (Self::Stack, "stack"),
            "card" | "Card" => (Self::Card, "card"),
            "text" | "Text" => (Self::Text, "text"),
            "metric" | "Metric" => (Self::Metric, "metric"),
            "table" | "Table" => (Self::Table, "table"),
            "bar_chart" | "BarChart" => (Self::BarChart, "bar_chart"),
            "tabs" | "Tabs" => (Self::Tabs, "tabs"),
            "svg" | "Svg" | "SVG" => (Self::Svg, "svg"),
            _ => bail!("unsupported display widget {spelling:?}"),
        };
        anyhow::ensure!(
            aliases || spelling == found.1,
            "unsupported display widget {spelling:?}"
        );
        Ok(found)
    }
}

fn check_depth(depth: usize) -> Result<()> {
    anyhow::ensure!(
        depth <= MAX_DEPTH,
        "visualization exceeds {MAX_DEPTH} levels"
    );
    Ok(())
}

fn check(value: &mut Value, depth: usize, validation: &mut Validation) -> Result<()> {
    let (kind, labels) = if let Some(elements) = &mut validation.elements {
        element_tree::unpack(value, elements, depth)?
    } else {
        check_depth(depth)?;
        validation.count += 1;
        if validation.count > MAX_NODES {
            bail!("visualization exceeds {MAX_NODES} widgets");
        }
        let spelling = value
            .get("type")
            .and_then(Value::as_str)
            .context("catalog entry needs a string type")?;
        (WidgetKind::parse(spelling, false)?.0, Vec::new())
    };
    let map = value
        .as_object_mut()
        .context("catalog entry needs a string type")?;
    // The graph error must win over the first invalid field, even in an earlier sibling.
    if validation.property_error.is_none()
        && let Err(error) = properties(kind, map, validation)
    {
        if validation.elements.is_none() {
            return Err(error);
        }
        validation.property_error = Some(error);
    }
    match kind {
        WidgetKind::Stack | WidgetKind::Card => children(map, depth, validation)?,
        WidgetKind::Tabs => {
            let tabs = array(map, "tabs")?;
            // Named tabs each consume a unique authored element. Inline
            // headers may have no children, so bound them across the
            // document without changing the existing widget count rules.
            if validation.elements.is_none() {
                validation.tab_headers += tabs.len();
                if validation.tab_headers > MAX_NODES {
                    bail!("visualization exceeds {MAX_NODES} tab headers");
                }
            }
            let mut labels = labels.into_iter();
            for tab in tabs {
                if let Some(label) = labels.next() {
                    if !label.is_string() {
                        bail!("tab label must be a string");
                    }
                    // A named tab contributes one authored child. Resolve it
                    // before publishing the trusted wrapper; only inline tabs
                    // have authored wrapper fields that need validation.
                    check(tab, depth + 1, validation)?;
                    *tab = Value::Object(Map::from_iter([
                        ("label".into(), label),
                        ("children".into(), Value::Array(vec![tab.take()])),
                    ]));
                    continue;
                }
                let tab = object(tab, &["label", "count", "children"])?;
                string(tab, "label")?;
                if tab
                    .get("count")
                    .is_some_and(|v| !v.is_null() && !v.is_u64())
                {
                    bail!("tab count must be a non-negative integer or null");
                }
                children(tab, depth, validation)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn properties(
    kind: WidgetKind,
    map: &mut Map<String, Value>,
    validation: &Validation,
) -> Result<()> {
    match kind {
        WidgetKind::Stack => {
            validate_fields(map, &["type", "direction", "gap", "children"])?;
            choice(map, "direction", &["column", "row"])?;
            choice(map, "gap", &["none", "small", "medium", "large"])?;
        }
        WidgetKind::Card => {
            validate_fields(map, &["type", "title", "children"])?;
            optional_string(map, "title")?;
        }
        WidgetKind::Text => {
            validate_fields(
                map,
                &["type", "text", "single_line", "tone", "size", "mono"],
            )?;
            string(map, "text")?;
            choice(map, "size", &["small", "normal", "large"])?;
            tone(map)?;
            optional_flag(map, "single_line")?;
            optional_flag(map, "mono")?;
        }
        WidgetKind::Metric => {
            validate_fields(map, &["type", "label", "value", "detail", "tone"])?;
            string(map, "label")?;
            if !map
                .get_mut("value")
                .is_some_and(|value| validation.display_string(value))
            {
                bail!("value must be a string");
            }
            optional_string(map, "detail")?;
            tone(map)?;
        }
        WidgetKind::Table => {
            validate_fields(map, &["type", "columns", "rows", "filterable"])?;
            optional_flag(map, "filterable")?;
            let columns = array(map, "columns")?;
            if columns.iter().any(|v| !v.is_string()) {
                bail!("table columns must be strings");
            }
            let width = columns.len();
            for row in array(map, "rows")? {
                let row = row.as_array_mut().context("table row must be an array")?;
                if row.len() != width || row.iter_mut().any(|cell| !validation.display_string(cell))
                {
                    bail!("table rows must contain one string per column");
                }
            }
            if !validation.table_filters {
                map.remove("filterable");
            }
        }
        WidgetKind::BarChart => {
            validate_fields(map, &["type", "bars", "unit"])?;
            optional_string(map, "unit")?;
            for bar in array(map, "bars")? {
                let bar = object(bar, &["label", "value", "tone"])?;
                string(bar, "label")?;
                if !bar
                    .get("value")
                    .and_then(Value::as_f64)
                    .is_some_and(|v| v.is_finite() && v >= 0.)
                {
                    bail!("bar value must be finite and non-negative");
                }
                tone(bar)?;
            }
        }
        WidgetKind::Tabs => validate_fields(map, &["type", "tabs"])?,
        WidgetKind::Svg => {
            validate_fields(map, &["type", "source", "width", "height"])?;
            if string(map, "source")?.trim().is_empty() {
                bail!("svg source is empty");
            }
            for key in ["width", "height"] {
                if !map
                    .get(key)
                    .and_then(Value::as_f64)
                    .is_some_and(|v| v.is_finite() && (1. ..=4096.).contains(&v))
                {
                    bail!("svg {key} must be within 1..=4096");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn inline_tab_headers_share_a_document_wide_budget() {
    // An empty tab still creates a native tab header. Use two strips so
    // neither strip exceeds the budget on its own.
    let input = |second: usize| {
        let tabs = |count| vec![serde_json::json!({"label":"Summary","children":[]}); count];
        serde_json::json!({"type":"stack","children":[
            {"type":"tabs","tabs":tabs(MAX_NODES / 2)},
            {"type":"tabs","tabs":tabs(second)},
        ]})
        .to_string()
    };
    let within = input(MAX_NODES / 2);
    let root = render_json(&within, true).unwrap();
    assert_eq!(root["children"][0]["tabs"].as_array().unwrap().len(), MAX_NODES / 2);
    assert_eq!(root["children"][1]["tabs"].as_array().unwrap().len(), MAX_NODES / 2);
    let over = input(MAX_NODES / 2 + 1);
    assert!(over.len() < MAX_SOURCE);
    let error = render_json(&over, true).err().expect("too many tab headers rendered");
    assert_eq!(error.to_string(), format!("visualization exceeds {MAX_NODES} tab headers"));
}
