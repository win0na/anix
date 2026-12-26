//! A minimal block that only draws text.

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::Stylize;
use rex_block::ratatui::widgets::{Paragraph, Widget};
use rex_block::serde_json::Value;
use rex_block::{Block, Cx, Error, Plugin, Spec};

struct Hello;

impl Block for Hello {
    type Options = Value;
    type State = ();

    fn spec() -> Spec {
        Spec::new("demo.rust.hello", "Hello", "Says hello from Rust.")
    }

    fn new(_: Value, _: Option<()>, _: &mut Cx<'_>) -> Result<Self, Error> {
        Ok(Self)
    }

    fn state(&self) {}

    fn draw(&self, buffer: &mut Buffer) {
        Paragraph::new("Hello from Rust".bold().green()).render(buffer.area, buffer);
    }
}

fn main() -> std::io::Result<()> {
    Plugin::new().block::<Hello>().serve()
}
