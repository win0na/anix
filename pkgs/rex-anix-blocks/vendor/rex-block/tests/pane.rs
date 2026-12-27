//! Uses blocks the way a person does, on a simulated Rex server.

use std::time::Duration;

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::layout::Rect;
use rex_block::ratatui::style::Style;
use rex_block::serde_json::{Value, json};
use rex_block::testing::Rex;
use rex_block::{Block, Cx, Error, Event, Method, Picture, Plugin, Room, Spec};

/// Records everything that happens to it.
#[derive(Default)]
struct Diary {
    lines: Vec<String>,
    ticks: u32,
    big: bool,
}

impl Block for Diary {
    type Options = Value;
    type State = Vec<String>;

    fn spec() -> Spec {
        Spec::new("test.diary", "Diary", "For tests.")
            .releases()
            .mouse()
            .closing()
            .method(Method::new(
                "tick",
                "Draws something new 100 times a second.",
            ))
            .method(Method::new("panic", ""))
            .event("wrote", json!({}))
    }
    fn new(options: Value, saved: Option<Self::State>, _: &mut Cx<'_>) -> Result<Self, Error> {
        if options["bad"] == true {
            return Err(Error::bad_request("bad is not good"));
        }
        Ok(Self {
            lines: saved.unwrap_or_default(),
            ..Self::default()
        })
    }
    fn state(&self) -> Self::State {
        self.lines.clone()
    }
    fn draw(&self, buffer: &mut Buffer) {
        let area = buffer.area;
        let size = format!("{}x{} ticks {}", area.width, area.height, self.ticks);
        buffer.set_string(0, 0, size, Style::new());
        for (y, line) in self.lines.iter().enumerate().take(area.height as usize - 1) {
            buffer.set_string(0, y as u16 + 1, line, Style::new());
        }
    }
    fn picture(&self, room: Room) -> Option<Picture> {
        let side = if self.big { 350 } else { 2 };
        let mut picture = Picture::new(Rect::new(0, 0, room.columns, room.rows), side, side);
        if self.big {
            // Noise does not compress, so one picture is more than a socket can buffer.
            let mut noise = 1u32;
            std::sync::Arc::make_mut(&mut picture.rgb).fill_with(|| {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (noise >> 24) as u8
            });
        }
        picture.set(1, 0, [self.ticks as u8, 7, 9]);
        Some(picture)
    }
    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        match method {
            "panic" => panic!("on purpose"),
            "tick" => {
                self.big = args["big"] == true;
                cx.wake_in(Duration::ZERO);
                Ok(json!({"ticks": self.ticks}))
            }
            _ => Err(Error::method_not_found(method)),
        }
    }
    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        self.lines.push(match event {
            Event::Key(key) => format!("{} {}", key.action, key.name()),
            Event::Mouse(m) => format!("{:?} {},{}", m.what, m.column, m.row),
            Event::Shown(shown) => format!("shown {shown}"),
            Event::Closed(closed) => format!("closed {closed}"),
            other => format!("{other:?}"),
        });
        cx.emit("wrote", json!(self.lines.len()));
        cx.redraw();
    }
    fn wake(&mut self, cx: &mut Cx<'_>) {
        self.ticks += 1;
        cx.redraw();
        cx.wake_in(Duration::from_millis(10));
    }
}

fn rex() -> Rex {
    Rex::start(Plugin::new().block::<Diary>())
}

#[test]
fn a_person_types_and_clicks() {
    let rex = rex();
    let pane = rex.open("test.diary", json!({}));
    pane.wait_for("80x24");
    pane.key("arrow_left");
    pane.hold("x");
    pane.click(3, 1);
    pane.scroll(-1, 5, 6);
    pane.paste("some text");
    pane.focus(false);
    pane.wait_for("Focus(false)");
    let text = pane.text();
    let lines: Vec<_> = text.lines().skip(1).take(9).collect();
    assert_eq!(
        lines,
        [
            "shown true",
            "press arrow_left",
            "release arrow_left",
            "press x",
            "Left 3,1",
            "Release 3,1",
            "WheelUp 5,6",
            "Paste(\"some text\")",
            "Focus(false)",
        ]
    );
    pane.wait(|p| p.events().len() == 9);
    assert_eq!(pane.events()[8], ("wrote".into(), json!(9)));
    pane.resize(40, 10);
    pane.wait_for("40x10");
}

#[test]
fn a_block_hears_when_its_pane_is_closed_and_opened_again() {
    let rex = rex();
    let pane = rex.open("test.diary", json!({}));
    let shown = |n: usize| pane.text().matches("shown").count() == n;
    pane.wait(|_| shown(1));
    pane.close();
    pane.wait_for("shown false");
    pane.undo_close();
    pane.wait(|_| shown(3));
    // A second client makes no difference to the block.
    pane.view();
    let before = pane.events().len();
    pane.hide();
    // Showing it again too early would go unnoticed.
    pane.wait(|p| p.events().len() > before);
    pane.view();
    pane.wait(|_| shown(5));
    let text = pane.text();
    let lines: Vec<_> = text.lines().skip(1).take(7).collect();
    let closed = ["closed true", "shown false", "closed false", "shown true"];
    assert_eq!(lines[0], "shown true");
    assert_eq!(lines[1..5], closed);
    // Hiding is not closing.
    assert_eq!(lines[5..], ["shown false", "shown true"]);
}

#[test]
fn a_slow_app_gets_the_newest_drawing_and_does_not_hold_up_the_block() {
    let rex = rex();
    let pane = rex.open("test.diary", json!({}));
    pane.call("tick", json!({"big": true})).unwrap();
    pane.wait_for("ticks 2");
    pane.stall(true);
    let ticks = || pane.call("tick", json!({"big": true})).unwrap()["ticks"].as_u64();
    let before = ticks().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let after = ticks().unwrap();
    assert!(after > before + 5, "from {before} to {after}");
    let drawn = pane.drawings();
    pane.stall(false);
    pane.wait(|p| p.drawings() > drawn + 2);
    let words = pane.text();
    let shown = words.split_whitespace().nth(2).unwrap().parse::<u64>();
    assert!(shown.unwrap() > after, "it shows {words}");
}

#[test]
fn a_block_comes_back_after_a_restart_and_after_a_panic() {
    let rex = rex();
    let pane = rex.open("test.diary", json!({}));
    pane.key("q");
    pane.wait_for("release q");
    rex.restart();
    pane.wait_for("press q");
    assert!(pane.call("panic", json!({})).is_err());
    pane.key("z");
    pane.wait_for("press z");
    assert_eq!(pane.picture().unwrap().rgb[3..6], [0, 7, 9]);
}

#[test]
fn wrong_requests_get_an_answer() {
    let rex = rex();
    let e = rex
        .create("test.diary", json!({"bad": true}))
        .err()
        .unwrap();
    assert!(e.contains("bad is not good"), "{e}");
    assert!(rex.create("test.nobody", json!({})).is_err());
    let pane = rex.create("test.diary", json!({})).unwrap();
    assert!(pane.call("nothing", json!({})).is_err());
}

/// Takes longer to wake than it sleeps, like a game on a machine that is too slow.
struct Busy;

impl Block for Busy {
    type Options = Value;
    type State = Value;

    fn spec() -> Spec {
        Spec::new("test.busy", "Busy", "For tests.")
            .mouse_movement()
            .method(Method::new("hello", ""))
    }
    fn new(_: Value, _: Option<Value>, cx: &mut Cx<'_>) -> Result<Self, Error> {
        cx.wake_in(Duration::ZERO);
        Ok(Self)
    }
    fn state(&self) -> Value {
        Value::Null
    }
    fn draw(&self, buffer: &mut Buffer) {
        buffer.set_string(0, 0, "busy", Style::new());
    }
    fn call(&mut self, _: &str, _: Value, _: &mut Cx<'_>) -> Result<Value, Error> {
        Ok(json!({}))
    }
    fn wake(&mut self, cx: &mut Cx<'_>) {
        std::thread::sleep(Duration::from_millis(50));
        cx.wake_in(Duration::ZERO);
    }
}

#[test]
fn a_busy_block_still_answers() {
    let rex = Rex::start(Plugin::new().block::<Busy>());
    let pane = rex.open("test.busy", json!({}));
    pane.wait_for("busy");
    for i in 0..400 {
        pane.point(i % 70, 5);
        std::thread::sleep(Duration::from_micros(500));
    }
    let start = std::time::Instant::now();
    pane.call("hello", json!({})).unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
}
