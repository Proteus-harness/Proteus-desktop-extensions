// Keep private types private in the shipped renderer. Build a sibling entry
// point in OUT_DIR, reusing its main module and the original submodules.
use std::{env, fs, path::PathBuf};

fn main() {
    let source = PathBuf::from("../../packages/markdown-render/src");
    println!("cargo:rerun-if-changed={}", source.display());
    if env::var_os("CARGO_FEATURE_MARKDOWN_RENDER").is_none() {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for item in fs::read_dir(&source).unwrap() {
        let item = item.unwrap();
        if item.file_name() == "main.rs" {
            continue;
        }
        let link = out.join(item.file_name());
        if !link.is_symlink() {
            std::os::unix::fs::symlink(item.path().canonicalize().unwrap(), link).unwrap();
        }
    }
    let mut code = fs::read_to_string(source.join("main.rs"))
        .unwrap()
        .replace("//!", "//");
    code.push_str(
        r#"
pub fn evaluate(input: &[u8]) -> Vec<u8> {
    let source = std::str::from_utf8(input).unwrap();
    let column = render::Document::default().render_shared(source, ["json"].into_iter()).unwrap();
    serde_json::to_vec(&column).unwrap()
}
"#,
    );
    fs::write(out.join("renderer.rs"), code).unwrap();
}
