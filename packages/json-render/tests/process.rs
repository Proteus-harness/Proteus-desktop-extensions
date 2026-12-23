//! Exercise actual renderer output, not just projected state equality.

#[allow(dead_code)]
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use gated_extension::Fixture;
use proteus_extension::{Value, json};

fn render(view: &str, revision: usize, language: &str, source: &str) -> Value {
    json!({"type":"render","context":"window","surface":"content","view":view,
        "session_dir":"/chat","content":{"language":language,"source":source,
            "source_revision":revision}})
}

#[test]
fn state_churn_does_not_resend_mounted_visualizations() {
    let mut ext = Fixture::with_features(
        env!("CARGO_BIN_EXE_json-render"),
        &[
            "surfaces.content.v1",
            "widgets.svg.v1",
            "widgets.table.filterable.v1",
        ],
    );
    let rows: Vec<_> = (0..128).map(|n| [format!("Строка {n:03}")]).collect();
    let table =
        json!({"type":"table","filterable":true,"columns":["Итог"],"rows":rows}).to_string();
    let svg = r#"<svg width="24" height="8"><rect width="24" height="8"/></svg>"#;
    ext.send(render("table", 1, "json-render", &table));
    let first = ext.read(|f| f["view"] == "table" && f["source_revision"] == 1);
    assert_eq!(first["root"]["filterable"], true);
    ext.send(render("diagram", 1, "svg", svg));
    let second = ext.read(|f| f["view"] == "diagram" && f["source_revision"] == 1);
    assert_eq!(second["root"]["source"], svg);

    for turn in 1..=64 {
        ext.send(
            json!({"type":"session_update","context":"window","session_dir":"/chat",
            "update":{"type":"state","state":{"run":{"turn":turn},"config":{"model":"fixture"}}}}),
        );
    }
    // Explicit same-source redraws still publish with the requested revision.
    // Read all preceding frames in order; no polling or sleeps.
    ext.send(render("table", 2, "json-render", &table));
    let (mut frames, mut bytes) = (0, 0);
    let current = ext.read(|f| {
        if f["type"] == "view" && f["source_revision"] == 1 {
            frames += 1;
            bytes += f.to_string().len() + 1;
        }
        f["view"] == "table" && f["source_revision"] == 2
    });
    assert_eq!(current["root"], first["root"]);
    assert_eq!(
        (frames, bytes),
        (0, 0),
        "unrelated state resent mounted content"
    );

    ext.send(render(
        "table",
        3,
        "json-render",
        r#"{"type":"metric","label":"Итог","value":"129"}"#,
    ));
    let changed = ext.read(|f| f["view"] == "table" && f["source_revision"] == 3);
    assert_eq!(changed["root"]["type"], "metric");
    assert_eq!(changed["root"]["value"], "129");

    // Full snapshots still redisplay the current revision, not the old table.
    ext.send(
        json!({"type":"session_snapshot","context":"window","session_dir":"/chat",
        "state":{"config":{"model":"new model"}},"entries":[]}),
    );
    let snapshot = ext.read(|f| f["view"] == "table" && f["source_revision"] == 3);
    assert_eq!(snapshot["root"], changed["root"]);
}
