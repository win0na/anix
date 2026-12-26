//! Lists the programs that ran in the session's panes, and for how long.
//!
//! Blocks receive events from other blocks in the same session. A terminal emits
//! `process_changed` when its foreground program changes, so this list needs no
//! polling or shell setup. It only covers programs that ran while the block was
//! open, and only if they stayed in the foreground long enough for Rex to notice.

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::Timestamp;
use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::layout::Constraint;
use rex_block::ratatui::style::{Style, Stylize};
use rex_block::ratatui::widgets::{Cell, Row, Table, Widget};
use rex_block::serde_json::{Value, json};
use rex_block::{Block, Cx, Error, Event, Method, Plugin, Spec};
use serde::{Deserialize, Serialize};

const TERMINAL: &str = "com.superlogical.terminal";
const SHELLS: [&str; 7] = ["bash", "zsh", "fish", "nu", "sh", "dash", "login"];

struct Runs {
    options: Options,
    state: State,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    #[serde(default = "keep")]
    keep: usize,
}

fn keep() -> usize {
    200
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct State {
    /// Keyed by block ID.
    running: BTreeMap<String, Run>,
    /// Newest last.
    done: Vec<Run>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Run {
    block_id: String,
    program: String,
    #[serde(default)]
    cwd: String,
    started: Timestamp,
    ended: Option<Timestamp>,
}

impl Run {
    fn seconds(&self, now: Timestamp) -> i64 {
        (self.ended.unwrap_or(now) - self.started).as_secs()
    }
}

impl State {
    /// `front` is the current foreground program, unless it is a shell.
    fn change(&mut self, block: &str, front: Option<(&str, &str)>, now: Timestamp, keep: usize) {
        if let (Some(run), Some((program, _))) = (self.running.get(block), front)
            && run.program == program
        {
            return;
        }
        if let Some(mut run) = self.running.remove(block) {
            run.ended = Some(now);
            self.done.push(run);
            let extra = self.done.len().saturating_sub(keep);
            self.done.drain(..extra);
        }
        if let Some((program, cwd)) = front {
            let run = Run {
                block_id: block.into(),
                program: program.into(),
                cwd: cwd.into(),
                started: now,
                ended: None,
            };
            self.running.insert(block.into(), run);
        }
    }

    fn newest_first(&self) -> impl Iterator<Item = &Run> {
        self.running.values().chain(self.done.iter().rev())
    }
}

fn short(seconds: i64) -> String {
    match seconds {
        ..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

impl Block for Runs {
    type Options = Options;
    type State = State;

    fn spec() -> Spec {
        Spec::new(
            "demo.rust.runs",
            "Runs",
            "List the programs that ran in this session, and for how long.",
        )
        .options(json!({"keep": {"type": "integer", "description": "The number of programs to remember. Defaults to 200."}}))
        .method(
            Method::new("list", "List running and finished programs, newest first.")
                .returns(json!({"runs": {"type": "array", "items": {"type": "object"}}})),
        )
        .method(
            Method::new("forget", "Remove finished programs from the list.")
                .action("forget", "Runs: Clear", Value::Null),
        )
    }

    fn new(options: Options, saved: Option<State>, _: &mut Cx<'_>) -> Result<Self, Error> {
        Ok(Self {
            options,
            state: saved.unwrap_or_default(),
        })
    }

    fn state(&self) -> State {
        self.state.clone()
    }

    fn call(&mut self, method: &str, _: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        match method {
            "list" => {
                let now = Timestamp::now();
                let runs: Vec<_> = self
                    .state
                    .newest_first()
                    .map(|r| {
                        json!({
                            "block_id": r.block_id,
                            "program": r.program,
                            "cwd": r.cwd,
                            "started": r.started,
                            "ended": r.ended,
                            "seconds": r.seconds(now),
                        })
                    })
                    .collect();
                Ok(json!({"runs": runs}))
            }
            "forget" => {
                self.state.done.clear();
                cx.redraw();
                Ok(json!({}))
            }
            _ => Err(Error::method_not_found(method)),
        }
    }

    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        let now = Timestamp::now();
        let keep = self.options.keep;
        match event {
            Event::Sibling(e) if e.creator_name == TERMINAL && e.name == "process_changed" => {
                let front = &e.payload["foreground"];
                let program = front["name"].as_str().filter(|n| !SHELLS.contains(n));
                let cwd = front["cwd"].as_str().unwrap_or_default();
                self.state
                    .change(&e.block_id, program.map(|p| (p, cwd)), now, keep);
            }
            Event::Other { kind, payload } if kind == "block_closed" => {
                let block = payload["block_id"].as_str().unwrap_or_default();
                self.state.change(block, None, now, keep);
            }
            _ => return,
        }
        cx.redraw();
        cx.wake_in(Duration::from_secs(1));
    }

    fn wake(&mut self, cx: &mut Cx<'_>) {
        if !self.state.running.is_empty() {
            cx.redraw();
            cx.wake_in(Duration::from_secs(1));
        }
    }

    fn draw(&self, buffer: &mut Buffer) {
        let now = Timestamp::now();
        let rows = self.state.newest_first().map(|r| {
            let start = r.started.to_zoned_datetime(jiff::tz::TimeZone::system());
            let style = if r.ended.is_none() {
                Style::new().green()
            } else {
                Style::new()
            };
            let pane = &r.block_id[r.block_id.len().saturating_sub(6)..];
            Row::new([
                Cell::from(start.strftime("%H:%M:%S").to_string()).dim(),
                Cell::from(pane.to_owned()).dim(),
                Cell::from(short(r.seconds(now))),
                Cell::from(r.program.clone()),
            ])
            .style(style)
        });
        let widths = [
            Constraint::Length(8),
            Constraint::Length(6),
            Constraint::Length(8),
            Constraint::Fill(1),
        ];
        Table::new(rows, widths)
            .header(Row::new(["START", "PANE", "TIME", "PROGRAM"]).bold())
            .render(buffer.area, buffer);
    }
}

fn main() -> std::io::Result<()> {
    Plugin::new().block::<Runs>().serve()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    #[test]
    fn times_a_program_from_start_to_end() {
        let mut s = State::default();
        s.change("block:a", Some(("cargo", "/src")), at(10), 5);
        s.change("block:a", Some(("cargo", "/src")), at(12), 5);
        s.change("block:b", Some(("vim", "/")), at(13), 5);
        s.change("block:a", None, at(75), 5);
        assert_eq!(s.done.len(), 1);
        assert_eq!(
            (s.done[0].program.as_str(), s.done[0].seconds(at(99))),
            ("cargo", 65)
        );
        assert_eq!(s.running["block:b"].seconds(at(20)), 7);
        let order: Vec<_> = s.newest_first().map(|r| r.program.as_str()).collect();
        assert_eq!(order, ["vim", "cargo"]);
    }

    #[test]
    fn forgets_the_oldest() {
        let mut s = State::default();
        for i in 0..5 {
            s.change("block:a", Some((&format!("p{i}"), "/")), at(i), 3);
        }
        s.change("block:a", None, at(9), 3);
        let left: Vec<_> = s.done.iter().map(|r| r.program.as_str()).collect();
        assert_eq!(left, ["p2", "p3", "p4"]);
    }

    #[test]
    fn writes_times_shortly() {
        assert_eq!(
            [short(5), short(65), short(3700)],
            ["5s", "1m 05s", "1h 01m"]
        );
    }
}
