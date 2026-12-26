//! Tests blocks with messages recorded from a Rex 1.0.1 server.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::Style;
use rex_block::serde_json::{self, Value, json};
use rex_block::{Block, Cx, Error, Event, Host, Method, Spec, Store};
use serde::{Deserialize, Serialize};

const ID: &str = "block:00000000-0000-7000-8000-000000000001";

#[derive(Clone, Serialize, Deserialize)]
struct Notes {
    lines: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Options {
    first: Option<String>,
}

impl Block for Notes {
    type Options = Options;
    type State = Notes;

    fn spec() -> Spec {
        Spec::new("test.notes", "Notes", "For tests.")
            .method(Method::new("panic", ""))
            .method(Method::new("later", ""))
            .method(Method::new("shout", ""))
            .event("shouted", json!({}))
    }

    fn new(options: Options, saved: Option<Notes>, _: &mut Cx<'_>) -> Result<Self, Error> {
        Ok(saved.unwrap_or(Notes {
            lines: options.first.into_iter().collect(),
        }))
    }

    fn state(&self) -> Notes {
        self.clone()
    }

    fn call(&mut self, method: &str, _: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        match method {
            "panic" => panic!("on purpose"),
            "later" => cx.wake_in(Duration::from_secs(60)),
            "shout" => {
                cx.emit("shouted", json!({}));
                cx.emit("undeclared", json!({}));
            }
            _ => return Err(Error::method_not_found(method)),
        }
        Ok(json!({}))
    }

    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        match event {
            Event::Paste(text) => self.lines.push(text),
            Event::Sibling(s) => self.lines.push(s.name),
            _ => return,
        }
        cx.redraw();
    }

    fn wake(&mut self, cx: &mut Cx<'_>) {
        self.lines.push("woke".into());
        cx.redraw();
    }

    fn draw(&self, buffer: &mut Buffer) {
        for (y, line) in (0..buffer.area.height).zip(&self.lines) {
            buffer.set_string(0, y, line, Style::new());
        }
    }
}

struct Server {
    host: Host,
    now: Instant,
}

impl Server {
    fn new(store: Store) -> Self {
        let mut host = Host::new(store);
        host.add::<Notes>().unwrap();
        Self {
            host,
            now: Instant::now(),
        }
    }

    /// The response, and the names of the events sent before it.
    fn ask(&mut self, method: &str, payload: Value) -> (Value, Vec<String>) {
        let request = json!({"id": "control-7", "method": method, "payload": payload});
        let request = serde_json::from_value(request).unwrap();
        let mut out: Vec<Value> = self
            .host
            .handle(0, request, self.now)
            .iter()
            .map(|o| serde_json::to_value(o).unwrap())
            .collect();
        let reply = out.pop().unwrap();
        assert_eq!(
            (&reply["type"], &reply["id"]),
            (&json!("response"), &json!("control-7"))
        );
        let names = out
            .iter()
            .map(|e| e["payload"]["payload"]["name"].as_str().unwrap().into())
            .collect();
        (reply, names)
    }

    fn create(&mut self, options: Value) -> Value {
        let p = json!({"flavor": "test.notes.default", "options": options,
                       "session_id": "session:1", "block_id": ID});
        self.ask("block.create", p).0
    }

    fn paste(&mut self, text: &str) -> Vec<String> {
        let event = json!({"type": "paste", "payload": {"text": text}});
        self.ask("block.event", json!({"block_id": ID, "event": event}))
            .1
    }

    fn call(&mut self, method: &str, args: Value) -> (Value, Vec<String>) {
        self.ask(
            "block.method",
            json!({"block_id": ID, "method": method, "args": args}),
        )
    }

    fn lines(&mut self) -> Vec<String> {
        let reply = self.call("screen", json!({"columns": 30, "rows": 5})).0;
        let lines: Vec<String> = serde_json::from_value(reply["payload"]["lines"].clone()).unwrap();
        lines.into_iter().filter(|l| !l.is_empty()).collect()
    }
}

/// A separate directory for each test, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rex-block-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn lists_its_creators() {
    let mut s = Server::new(Store::none());
    let (reply, _) = s.ask("block_creator.list", Value::Null);
    assert_eq!(reply["payload"]["creators"][0]["name"], "test.notes");
}

#[test]
fn makes_changes_draws_and_closes_a_block() {
    let mut s = Server::new(Store::none());
    assert_eq!(
        s.create(json!({"first": "one"}))["payload"],
        json!({"block_id": ID})
    );
    assert_eq!(s.paste("two"), ["changed"]);
    assert_eq!(s.lines(), ["one", "two"]);
    s.ask("block.close", json!({"block_id": ID}));
    let (reply, _) = s.call("screen", json!({}));
    assert_eq!(reply["error"]["code"], "not_found");
}

#[test]
fn checks_what_the_server_does_not() {
    let mut s = Server::new(Store::none());
    let reply = s.create(json!({"unknown": 1}));
    assert_eq!(reply["error"]["code"], "bad_request");
    s.create(json!({}));
    assert_eq!(
        s.call("nope", json!({})).0["error"]["code"],
        "method_not_found"
    );
    for args in [
        json!({"rows": 0}),
        json!({"columns": 1e9}),
        json!({"format": "png"}),
    ] {
        assert_eq!(s.call("screen", args).0["error"]["code"], "bad_request");
    }
    assert_eq!(s.call("shout", json!({})).1, ["shouted"]);
    let (reply, _) = s.ask("data.connect", json!({}));
    assert_eq!(reply["error"]["code"], "method_not_found");
}

#[test]
fn a_panic_stays_in_the_call() {
    let mut s = Server::new(Store::none());
    s.create(json!({"first": "still here"}));
    let (reply, _) = s.call("panic", json!({}));
    assert_eq!(reply["error"]["message"], "the block panicked: on purpose");
    assert_eq!(s.lines(), ["still here"]);
}

#[test]
fn hears_the_others_and_not_itself() {
    let mut s = Server::new(Store::none());
    s.create(json!({}));
    for from in [ID, "block:other"] {
        let event = json!({"type": "block_event", "payload": {"block_id": from,
            "creator_name": "x.y", "name": "changed", "payload": {}}});
        s.ask("block.event", json!({"block_id": ID, "event": event}));
    }
    assert_eq!(s.lines(), ["changed"]);
}

#[test]
fn wakes_once_when_the_time_has_come() {
    let mut s = Server::new(Store::none());
    s.create(json!({}));
    s.call("later", json!({}));
    let at = s.host.next_wake().unwrap();
    assert_eq!(at - s.now, Duration::from_secs(60));
    s.host.wake(at - Duration::from_secs(1));
    assert!(s.lines().is_empty());
    s.host.wake(at);
    s.host.wake(at + Duration::from_secs(1));
    assert_eq!(s.lines(), ["woke"]);
    assert_eq!(s.host.next_wake(), None);
}

#[test]
fn a_snapshot_brings_the_state_back() {
    let dir = Dir::new("snapshot");
    let mut s = Server::new(Store::none());
    s.create(json!({}));
    s.paste("kept");
    s.ask("block.snapshot", json!({"block_id": ID, "dir": dir.0}));

    let mut s = Server::new(Store::none());
    s.ask(
        "block.restore",
        json!({"flavor": "test.notes.default", "options": {},
        "session_id": "session:1", "block_id": ID, "dir": dir.0}),
    );
    assert_eq!(s.lines(), ["kept"]);
}

#[test]
fn the_own_copy_covers_a_reload_and_a_crash() {
    let dir = Dir::new("own");
    let snapshot = Dir::new("own-snapshot");
    let mut s = Server::new(Store::new(&dir.0));
    s.create(json!({"first": "one"}));
    s.ask("block.snapshot", json!({"block_id": ID, "dir": snapshot.0}));
    s.paste("after the snapshot");

    let mut s = Server::new(Store::new(&dir.0));
    s.create(json!({"first": "one"}));
    assert_eq!(s.lines(), ["one", "after the snapshot"]);

    let mut s = Server::new(Store::new(&dir.0));
    s.ask(
        "block.restore",
        json!({"flavor": "test.notes.default", "options": {},
        "session_id": "session:1", "block_id": ID, "dir": snapshot.0}),
    );
    assert_eq!(s.lines(), ["one", "after the snapshot"]);

    s.ask("block.close", json!({"block_id": ID}));
    let mut s = Server::new(Store::new(&dir.0));
    s.create(json!({"first": "one"}));
    assert_eq!(s.lines(), ["one"]);
}

#[test]
fn a_state_that_no_longer_fits_is_set_aside() {
    let dir = Dir::new("unfit");
    let file = dir.0.join("test.notes").join(ID.replace(':', "-"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file.with_extension("json"), r#"{"text":"older"}"#).unwrap();

    let mut s = Server::new(Store::new(&dir.0));
    let reply = s.create(json!({"first": "new"}));
    assert_eq!(reply["payload"]["block_id"], ID);
    assert_eq!(s.lines(), ["new"]);
    let old = std::fs::read_to_string(file.with_extension("old")).unwrap();
    assert_eq!(old, r#"{"text":"older"}"#);
}

#[test]
fn events_go_to_the_connection_that_made_the_block() {
    let mut s = Server::new(Store::none());
    let p = json!({"flavor": "test.notes.default", "block_id": ID});
    let request = json!({"id": "1", "method": "block.create", "payload": p});
    s.host
        .handle(3, serde_json::from_value(request).unwrap(), s.now);
    s.call("later", json!({}));
    let at = s.host.next_wake().unwrap();
    let links: Vec<_> = s.host.wake(at).into_iter().map(|(link, _)| link).collect();
    assert_eq!(links, [3]);
}
