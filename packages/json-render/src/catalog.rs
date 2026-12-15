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

pub(super) fn render(language: &str, source: &str, table_filters: bool) -> Result<Value> {
    if source.len() > MAX_SOURCE {
        bail!("visualization source exceeds 256 KiB");
    }
    match language {
        "json-render" => {
            let document = serde_json::from_str(source).context("invalid json-render source")?;
            let (mut root, named_elements) = element_tree::resolve(document)?;
            let mut validation = Validation {
                count: 0,
                table_filters,
                named_elements,
            };
            check(&mut root, 0, &mut validation)?;
            Ok(root)
        }
        // The package only chooses the preferred viewport. SVG validation,
        // fragment references and drawing belong to the shared host primitive.
        // This never treats source as a path or loads assets.
        "svg" if !source.trim().is_empty() => {
            let (width, height) = svg_size::dimensions(source);
            Ok(ui::svg(source, width, height))
        }
        "svg" => bail!("svg source is empty"),
        _ => bail!("unsupported visualization language {language:?}"),
    }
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
    table_filters: bool,
    named_elements: bool,
}

impl Validation {
    // Only root/elements lets these display fields contain numbers or booleans.
    fn display_string(&self, value: &mut Value) -> bool {
        let text = match value {
            Value::String(_) => return true,
            Value::Number(number) if self.named_elements => number.to_string(),
            Value::Bool(boolean) if self.named_elements => boolean.to_string(),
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

fn check(value: &mut Value, depth: usize, validation: &mut Validation) -> Result<()> {
    if depth > MAX_DEPTH {
        bail!("visualization exceeds {MAX_DEPTH} levels");
    }
    validation.count += 1;
    if validation.count > MAX_NODES {
        bail!("visualization exceeds {MAX_NODES} widgets");
    }
    let map = value
        .as_object_mut()
        .context("catalog entry needs a string type")?;
    let kind = map
        .get("type")
        .and_then(Value::as_str)
        .context("catalog entry needs a string type")?;
    let (kind, _) = WidgetKind::parse(kind, false)?;
    match kind {
        WidgetKind::Stack => {
            validate_fields(map, &["type", "direction", "gap", "children"])?;
            choice(map, "direction", &["column", "row"])?;
            choice(map, "gap", &["none", "small", "medium", "large"])?;
            children(map, depth, validation)?;
        }
        WidgetKind::Card => {
            validate_fields(map, &["type", "title", "children"])?;
            optional_string(map, "title")?;
            children(map, depth, validation)?;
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
        WidgetKind::Tabs => {
            validate_fields(map, &["type", "tabs"])?;
            for tab in array(map, "tabs")? {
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
