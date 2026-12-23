use super::{MAX_DEPTH, MAX_NODES, MAX_SOURCE, render_document, render_json, render_svg};
use serde_json::{Value, json};

#[test]
fn accepts_the_display_catalog_without_rewriting_source_values() {
    let root = json!({"type":"stack","direction":"row","gap":"large","children":[
        {"type":"card","title":"Synthetic report","children":[
            {"type":"text","text":"Report","size":"large","tone":"accent","single_line":true,"mono":false},
            {"type":"metric","label":"Completed","value":"12","detail":"Synthetic data","tone":"success"},
            {"type":"table","columns":["Name","Value"],"rows":[["A","12"]]},
            {"type":"bar_chart","unit":"ms","bars":[{"label":"A","value":12.5,"tone":"#5a7fcd"}]}]},
        {"type":"tabs","tabs":[{"label":"Diagram","count":1,"children":[
            {"type":"svg","source":"<svg xmlns=\"http://www.w3.org/2000/svg\"/>","width":320,"height":180}]}]}]});
    assert_eq!(render_json(&root.to_string(), true).unwrap(), root);
    let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\" fill=\"red\"/></svg>";
    let image = render_svg(svg).unwrap();
    assert_eq!(image["source"], svg);
    assert_eq!(image["width"], 10.);
    assert_eq!(image["height"], 10.);
}

#[test]
fn resolves_named_elements_tabs_and_scalar_display_values() {
    let source = json!({
        "root": "report",
        "elements": {
            "report": {"type":"Card","props":{"title":"Report"},"children":["tabs"]},
            "tabs": {"type":"Tabs","props":{"labels":["Tools","Checks"]},"children":["tools","checks"]},
            "tools": {"type":"Table","props":{"columns":["Name","Count"],"rows":[["read",2]],"filterable":true},"children":[]},
            "checks": {"type":"Stack","props":{},"children":["flag","count","note"]},
            "flag": {"type":"Metric","props":{"label":"Valid","value":true},"children":[]},
            "count": {"type":"Metric","props":{"label":"Errors","value":0}},
            "note": {"type":"Text","props":{"text":"Done"}}
        }
    });
    let expected = json!({"type":"card","title":"Report","children":[{"type":"tabs","tabs":[
        {"label":"Tools","children":[{"type":"table","columns":["Name","Count"],"rows":[["read","2"]],"filterable":true}]},
        {"label":"Checks","children":[{"type":"stack","children":[
            {"type":"metric","label":"Valid","value":"true"},
            {"type":"metric","label":"Errors","value":"0"},
            {"type":"text","text":"Done"}
        ]}]}
    ]}]});
    let source = source.to_string();
    assert_eq!(render_json(&source, true).unwrap(), expected);
    let root = render_json(&source, false).unwrap();
    let table = &root["children"][0]["tabs"][0]["children"][0];
    assert!(table.get("filterable").is_none());
    assert_eq!(table["rows"], json!([["read", "2"]]));
}

#[test]
fn only_named_metric_values_and_table_cells_accept_display_scalars() {
    let named = |kind: &str, props: Value| {
        json!({"root":"r","elements":{"r":{"type":kind,"props":props}}}).to_string()
    };
    let cells = json!([true, false, -1, 1.25, ""]);
    let props = json!({"columns":["A","B","C","D","E"],"rows":[cells],"filterable":true});
    for filterable in [true, false] {
        let table = render_json(&named("Table", props.clone()), filterable).unwrap();
        assert_eq!(table["rows"], json!([["true", "false", "-1", "1.25", ""]]));
        assert_eq!(table.get("filterable").is_some(), filterable);
        let native = json!({
            "type":"table","columns":props["columns"],"rows":props["rows"],"filterable":true
        });
        assert_eq!(
            render_json(&native.to_string(), filterable)
                .unwrap_err()
                .to_string(),
            "table rows must contain one string per column"
        );
    }
    for (kind, props, error) in [
        (
            "Table",
            json!({"columns":[1],"rows":[[1]]}),
            "table columns must be strings",
        ),
        (
            "Table",
            json!({"columns":["A"],"rows":[[null]]}),
            "table rows must contain one string per column",
        ),
        (
            "Table",
            json!({"columns":["A"],"rows":[[[]]]}),
            "table rows must contain one string per column",
        ),
        (
            "Table",
            json!({"columns":["A"],"rows":[[1, true]]}),
            "table rows must contain one string per column",
        ),
        (
            "Table",
            json!({"columns":["A"],"rows":[true]}),
            "table row must be an array",
        ),
        (
            "Metric",
            json!({"label":true,"value":0}),
            "label must be a string",
        ),
        (
            "Metric",
            json!({"label":"A","value":{}}),
            "value must be a string",
        ),
        ("Metric", json!({"label":"A"}), "value must be a string"),
    ] {
        assert_eq!(
            render_json(&named(kind, props), true)
                .unwrap_err()
                .to_string(),
            error
        );
    }
    assert_eq!(
        render_json(r#"{"type":"metric","label":"A","value":5}"#, true)
            .unwrap_err()
            .to_string(),
        "value must be a string"
    );
}

#[test]
fn named_elements_reject_invalid_references_and_use_the_same_closed_catalog() {
    for elements in [
        json!({"r":{"type":"Stack","children":["missing"]}}),
        json!({"r":{"type":"Stack","children":["r"]}}),
        json!({"r":{"type":"Stack","children":["a","a"]},"a":{"type":"Text","props":{"text":"x"}}}),
        json!({"r":{"type":"Tabs","props":{"labels":[]}, "children":["a"]},"a":{"type":"Text","props":{"text":"x"}}}),
        json!({"r":{"type":"Text","props":{"text":"x"}},"orphan":{"type":"Text","props":{"text":"y"}}}),
        json!({"r":{"type":"Button","props":{"label":"Run"}}}),
        json!({"r":{"type":"Text","props":{"text":"x","action":"run"}}}),
        json!({"r":{"type":"Text","props":{"text":"x","children":[]}}}),
    ] {
        let source = json!({"root":"r","elements":elements});
        assert!(render_json(&source.to_string(), true).is_err(), "{source}");
    }

    let mut elements = serde_json::Map::new();
    for depth in 0..=MAX_DEPTH {
        elements.insert(
            depth.to_string(),
            json!({"type":"Stack","children":[(depth + 1).to_string()]}),
        );
    }
    elements.insert(
        (MAX_DEPTH + 1).to_string(),
        json!({"type":"Text","props":{"text":"leaf"}}),
    );
    let source = json!({"root":"0","elements":elements});
    let error = render_json(&source.to_string(), true).unwrap_err();
    assert!(error.to_string().contains("levels"), "{error}");
}

#[test]
fn raw_svg_uses_its_authored_dimensions_without_upscaling_or_letterboxing() {
    for (attributes, width, height) in [
        (r#"viewBox="0 0 300 460""#, 300., 460.),
        (r#"width="1200" height="300""#, 640., 160.),
        (r#"width="300" height="12000""#, 102.4, 4096.),
        (r#"width="2in" height="72pt""#, 192., 96.),
        (r#"width="25.4mm" height="2.54cm""#, 96., 96.),
        (r#"width="6pc" height="101.6Q""#, 96., 96.),
        (r#"width="120px" viewBox="-10,-20,300,600""#, 120., 240.),
        (r#"height="80" viewBox="0 0 300 600""#, 40., 80.),
        (r#"width="100%" viewBox="0 0 300 460""#, 300., 460.),
        (
            r#"width="200" height="100" viewBox="0 0 10 10""#,
            200.,
            100.,
        ),
    ] {
        let source = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {attributes}/>"#);
        let image = render_svg(&source).unwrap();
        assert_eq!(image["source"], source);
        assert!(
            (image["width"].as_f64().unwrap() - width).abs() < 1e-9,
            "{attributes}"
        );
        assert!(
            (image["height"].as_f64().unwrap() - height).abs() < 1e-9,
            "{attributes}"
        );
    }
}

#[test]
fn svg_unknown_dimensions_keep_the_fallback_and_extreme_values_stay_valid() {
    for attributes in [
        "",
        r#"width="100%" height="50%""#,
        r#"viewBox="0 0 -1 40""#,
        r#"viewBox="0 0 30 40 50""#,
        r#"width="NaN" height="100""#,
    ] {
        let source = format!("<svg {attributes}/>");
        let image = render_svg(&source).unwrap();
        assert_eq!(image["width"], 640., "{attributes}");
        assert_eq!(image["height"], 360., "{attributes}");
    }
    for dimensions in ["0.001 20000", "1e300 1e-300"] {
        let image = render_svg(&format!(r#"<svg viewBox="0 0 {dimensions}"/>"#)).unwrap();
        for field in ["width", "height"] {
            let value = image[field].as_f64().unwrap();
            assert!(
                value.is_finite() && (1. ..=4096.).contains(&value),
                "{image}"
            );
        }
        assert!(image["width"].as_f64().unwrap() <= 640.);
    }
}

#[test]
fn malformed_unknown_and_actionable_data_falls_back_instead_of_becoming_controls() {
    for source in ["", "{", "[]", "null", "{\"type\":\"Text\",\"text\":\"x\"}"] {
        assert!(render_json(source, true).is_err(), "{source}");
    }
    for root in [
        json!({"type":"button","label":"Run","action":"run"}),
        json!({"type":"text","text":"Run","action":"run"}),
        json!({"type":"card","children":[],"on_click":{"command":"run"}}),
        json!({"type":"tabs","tabs":[],"action":"switch"}),
        json!({"type":"text","text":"x","href":"https://example.com"}),
        json!({"type":"table","columns":["A"],"rows":[["a","b"]]}),
        json!({"type":"table","columns":["A"],"rows":[["a"]],"filterable":"true"}),
        json!({"type":"bar_chart","bars":[{"label":"A","value":-1}]}),
        json!({"type":"svg","source":"<svg/>","width":0,"height":20}),
        json!({"type":"text","text":"x","tone":"#nothex"}),
        json!({"type":"text","text":"x","mono":"yes"}),
    ] {
        assert!(render_json(&root.to_string(), true).is_err(), "{root}");
        assert!(render_json(&root.to_string(), false).is_err(), "{root}");
    }
    assert!(render_svg(" \n ").is_err());
}

#[test]
fn bounded_sources_depth_and_node_count_are_explicit() {
    let oversized = " ".repeat(MAX_SOURCE + 1);
    assert_eq!(
        render_svg(&oversized).unwrap_err().to_string(),
        "visualization source exceeds 256 KiB"
    );
    assert_eq!(
        render_json(&oversized, false).unwrap_err().to_string(),
        "visualization source exceeds 256 KiB"
    );
    let mut root = json!({"type":"text","text":"leaf"});
    for _ in 0..=MAX_DEPTH {
        root = json!({"type":"stack","children":[root]});
    }
    assert!(render_json(&root.to_string(), true).is_err());
    let leaf = r#"{"type":"text","text":"x"}"#;
    let leaves = format!("{leaf},").repeat(MAX_NODES - 1);
    let source = format!(r#"{{"type":"stack","children":[{leaves}{leaf}]}}"#);
    assert!(render_json(&source, true).is_err());
}

#[test]
fn named_containers_do_not_synthesize_unwritten_empty_children() {
    for (source_type, widget_type) in [("Stack", "stack"), ("Card", "card")] {
        let mut document = json!({"root":"parent", "elements":{
            "parent":{"type":source_type}
        }});
        let view = render_json(&document.to_string(), true).unwrap();
        assert_eq!(view, json!({"type":widget_type}));

        document["elements"]["parent"]["children"] = json!([]);
        let explicit_empty = render_json(&document.to_string(), true).unwrap();
        assert_eq!(explicit_empty, json!({"type":widget_type,"children":[]}));

        document["elements"]["parent"]["children"] = json!(["child"]);
        document["elements"]["child"] = json!({"type":"Text", "props":{"text":"Visible"}});
        let with_child = render_json(&document.to_string(), true).unwrap();
        assert_eq!(
            with_child["children"][0],
            json!({"type":"text","text":"Visible"})
        );
    }
}

#[test]
fn graph_errors_precede_property_errors_but_field_errors_stay_in_document_order() {
    let mut input = json!({"root":"r","elements":{
        "r":{"type":"Stack","props":{"gap":"bad"},"children":["a","b"]},
        "a":{"type":"Metric","props":{"value":false}}
    }});
    let error = |value: &Value| {
        render_json(&value.to_string(), false)
            .unwrap_err()
            .to_string()
    };
    assert_eq!(error(&input), r#"unknown or repeated element "b""#);
    input["elements"]["b"] = json!({"type":"Text","props":{}});
    assert_eq!(error(&input), "unsupported gap");
    input["elements"]["r"]["props"] = json!({});
    assert_eq!(error(&input), "label must be a string");
    input["elements"]["orphan"] = json!({});
    assert_eq!(error(&input), "some elements are unreachable from the root");
}

#[test]
fn named_tabs_check_authored_labels_and_children_but_emit_native_wrappers() {
    let mut source = json!({"root":"root","elements":{
        "root":{"type":"Tabs","props":{"labels":["Alpha", "Beta"]},"children":["a","b"]},
        "a":{"type":"Stack","children":["leaf"]},
        "b":{"type":"Text","props":{"text":"second"}},
        "leaf":{"type":"Text","props":{"text":"first"}}
    }});
    let native = render_document(source.clone(), true).unwrap();
    assert_eq!(
        native["tabs"].to_string(),
        r#"[{"label":"Alpha","children":[{"children":[{"text":"first","type":"text"}],"type":"stack"}]},{"label":"Beta","children":[{"text":"second","type":"text"}]}]"#
    );

    source["elements"]["a"]["children"][0] = json!("missing");
    source["elements"]["root"]["props"]["labels"][0] = json!(12);
    assert_eq!(
        render_document(source.clone(), true)
            .unwrap_err()
            .to_string(),
        "tab label must be a string"
    );
    source["elements"]["root"]["props"]["labels"][0] = json!("Alpha");
    assert_eq!(
        render_document(source, true).unwrap_err().to_string(),
        "unknown or repeated element \"missing\""
    );
    assert_eq!(
        render_json(
            r#"{"type":"tabs","tabs":[{"label":"Alpha","count":-1,"children":[]}]}"#,
            true
        )
        .unwrap_err()
        .to_string(),
        "tab count must be a non-negative integer or null"
    );
}
