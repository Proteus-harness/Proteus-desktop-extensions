//! Wire compatibility across repeated independent panes and owner close.
#[allow(dead_code)]
#[path = "../../../tests/support/gated_extension.rs"]
mod gated_extension;

use gated_extension::Fixture;
use proteus_extension::{Value, json};

#[test]
fn sibling_tables_keep_their_revision_and_owner_close_discards_the_hint() {
    let mut fixture = Fixture::with_features(
        env!("CARGO_BIN_EXE_json-render"),
        &["surfaces.content.v1", "widgets.table.filterable.v1"],
    );
    let rows: Vec<_> = (0..256).map(|n| [format!("Файл {n:04}")]).collect();
    let small = json!({
        "type":"table","columns":["Сводка"],"filterable":true,"rows":rows
    })
    .to_string();
    let frame = |view: &str, revision: u64, source: &str| {
        json!({
            "type":"render","context":"window","session_dir":"/chat",
            "view":view,"surface":"content","content":{
                "language":"json-render","source":source,"source_revision":revision
            }
        })
    };
    fixture.send(frame("owner", 1, &small));
    let first = fixture.read(|f| f["view"] == "owner");
    assert_eq!(first["root"]["rows"].as_array().map(Vec::len), Some(256));
    for revision in 2..12 {
        let view = format!("sibling-{revision}");
        fixture.send(frame(&view, revision, &small));
        let sibling = fixture.read(|f| f["view"] == view);
        assert_eq!(sibling["source_revision"], revision);
        assert_eq!(sibling["root"], first["root"]);
    }
    fixture.send(json!({"type":"close","view":"owner"}));
    let changed = json!({"type":"text","text":"changed"}).to_string();
    fixture.send(frame("sibling-2", 12, &changed));
    let updated: Value = fixture.read(|f| f["view"] == "sibling-2");
    assert_eq!(updated["source_revision"], 12);
    assert_eq!(updated["root"]["text"], "changed");
}
