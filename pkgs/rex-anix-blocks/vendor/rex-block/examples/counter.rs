//! Demonstrates keyboard input, options, a method with an action, and saved state.

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::Stylize;
use rex_block::ratatui::text::{Line, Text};
use rex_block::ratatui::widgets::{Paragraph, Widget};
use rex_block::serde_json::{self, Value, json};
use rex_block::{Block, Cx, Error, Event, Method, Plugin, Spec};
use serde::{Deserialize, Serialize};

struct Counter {
    step: i64,
    state: State,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    #[serde(default)]
    start: i64,
    #[serde(default = "one")]
    step: i64,
}

#[derive(Clone, Serialize, Deserialize)]
struct State {
    count: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    #[serde(default = "one")]
    by: i64,
}

fn one() -> i64 {
    1
}

impl Counter {
    fn add(&mut self, by: i64, cx: &mut Cx<'_>) {
        self.state.count = self.state.count.saturating_add(by);
        cx.redraw();
    }
}

impl Block for Counter {
    type Options = Options;
    type State = State;

    fn spec() -> Spec {
        let integer = json!({"type": "integer"});
        let count = json!({"count": integer});
        Spec::new(
            "demo.rust.counter",
            "Counter",
            "A counter that keeps its value across restarts.",
        )
        .options(json!({"start": integer, "step": integer}))
        .method(
            Method::new("add", "Add a number (default 1).")
                .args(json!({"by": integer}))
                .returns(count.clone())
                .action("add_one", "Counter: Add One", json!({"by": 1})),
        )
        .method(
            Method::new("zero", "Reset the counter to 0.")
                .returns(count)
                .action("zero", "Counter: Reset", Value::Null),
        )
    }

    fn new(options: Options, saved: Option<State>, _: &mut Cx<'_>) -> Result<Self, Error> {
        let state = saved.unwrap_or(State {
            count: options.start,
        });
        Ok(Self {
            step: options.step,
            state,
        })
    }

    fn state(&self) -> State {
        self.state.clone()
    }

    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        match method {
            "add" => {
                let args: Add = serde_json::from_value(args).map_err(Error::bad_request)?;
                self.add(args.by, cx);
            }
            "zero" => {
                self.state.count = 0;
                cx.redraw();
            }
            _ => return Err(Error::method_not_found(method)),
        }
        Ok(json!({"count": self.state.count}))
    }

    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        if let Event::Key(key) = event
            && key.is_down()
        {
            match key.name().as_str() {
                "+" | "arrow_up" => self.add(self.step, cx),
                "-" | "arrow_down" => self.add(-self.step, cx),
                _ => {}
            }
        }
    }

    fn draw(&self, buffer: &mut Buffer) {
        Paragraph::new(Text::from(vec![
            Line::from(self.state.count.to_string().bold().cyan()),
            Line::default(),
            Line::from("+ and - count".dim()),
        ]))
        .centered()
        .render(buffer.area, buffer);
    }
}

fn main() -> std::io::Result<()> {
    Plugin::new().block::<Counter>().serve()
}
