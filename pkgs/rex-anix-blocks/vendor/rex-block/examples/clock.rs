//! Demonstrates a timer: the block wakes up at the start of every second.

use std::time::Duration;

use jiff::ZonedDateTime;
use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::Stylize;
use rex_block::ratatui::text::{Line, Text};
use rex_block::ratatui::widgets::{Paragraph, Widget};
use rex_block::serde_json::Value;
use rex_block::{Block, Cx, Error, Plugin, Spec};

struct Clock {
    now: ZonedDateTime,
}

impl Clock {
    fn tick(&mut self, cx: &mut Cx<'_>) {
        self.now = ZonedDateTime::now();
        cx.redraw();
        let into_second = u64::from(self.now.subsec_nanosecond().unsigned_abs());
        cx.wake_in(Duration::from_nanos(1_000_000_000 - into_second));
    }
}

impl Block for Clock {
    type Options = Value;
    type State = ();

    fn spec() -> Spec {
        Spec::new("demo.rust.clock", "Clock", "Show the current time.")
    }

    fn new(_: Value, _: Option<()>, cx: &mut Cx<'_>) -> Result<Self, Error> {
        let mut clock = Self {
            now: ZonedDateTime::now(),
        };
        clock.tick(cx);
        Ok(clock)
    }

    fn state(&self) {}

    fn wake(&mut self, cx: &mut Cx<'_>) {
        self.tick(cx);
    }

    fn draw(&self, buffer: &mut Buffer) {
        Paragraph::new(Text::from(vec![
            Line::from(self.now.strftime("%H:%M:%S").to_string().bold().yellow()),
            Line::from(self.now.strftime("%A %-d %B").to_string().dim()),
        ]))
        .centered()
        .render(buffer.area, buffer);
    }
}

fn main() -> std::io::Result<()> {
    Plugin::new().block::<Clock>().serve()
}
