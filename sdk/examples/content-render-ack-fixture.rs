//! Synthetic process for tests/test_content_render_ack.py. No backend is used.
use proteus_extension::{Extension, Host, Result, Surface, bail, run, ui};

#[derive(Default)]
struct Fixture;

impl Extension for Fixture {
    fn render(&mut self, host: &mut Host, view: &str, _: Surface, _: Option<&str>) -> Result {
        let mode = host
            .content(view)
            .map(|content| content.source.clone())
            .unwrap_or_default();
        if mode == "none" {
            return Ok(());
        }
        host.show(view, ui::text("first 🧪"));
        match mode.as_str() {
            "many" => host.show(view, ui::text("second 🧪")),
            "error" => bail!("synthetic error"),
            "panic" => panic!("synthetic panic"),
            _ => {}
        }
        Ok(())
    }
}

fn main() {
    run(Fixture);
}
