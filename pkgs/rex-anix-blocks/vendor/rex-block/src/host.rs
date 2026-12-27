//! Manages the blocks of one plugin and answers the server's requests. It is
//! independent of the transport, so tests can drive it with plain JSON.

use std::any::Any;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::block::Asked;
use crate::spec::{CHANGED, SCREEN};
use crate::wire::{Outgoing, Request};
use crate::{Block, Cx, Error, Event, Graphics, Picture, Room, Spec, Store, log, screen, store};

const SNAPSHOT: &str = "state.json";
const MAX_COLUMNS: u64 = 500;
const MAX_ROWS: u64 = 300;

/// Identifies the connection that a block belongs to.
pub type Link = usize;

pub struct Host {
    kinds: Vec<Kind>,
    blocks: HashMap<String, Live>,
    store: Store,
}

struct Kind {
    spec: Spec,
    make: Make,
}

/// Also reports whether the saved state, if any, could be restored.
type Make = fn(Value, Option<&Value>, &mut Cx<'_>) -> Result<(Box<dyn AnyBlock>, bool), Error>;

struct Live {
    kind: usize,
    session: String,
    link: Link,
    block: Box<dyn AnyBlock>,
    saved: Value,
    wake: Option<Instant>,
}

/// A type-erased [`Block`].
trait AnyBlock {
    fn state(&self) -> Result<Value, Error>;
    #[allow(dead_code)]
    fn draw(&self, buffer: &mut Buffer);
    fn draw_room(&self, buffer: &mut Buffer, room: Room);
    fn draw_screen(&self, buffer: &mut Buffer);
    fn picture(&self, room: Room) -> Option<Picture>;
    fn graphics(&self, room: Room) -> Option<Graphics>;
    fn resized(&mut self, room: Room, cx: &mut Cx<'_>);
    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error>;
    fn event(&mut self, event: Event, cx: &mut Cx<'_>);
    fn wake(&mut self, cx: &mut Cx<'_>);
}

impl<B: Block> AnyBlock for B {
    fn state(&self) -> Result<Value, Error> {
        serde_json::to_value(Block::state(self)).map_err(Error::internal)
    }
    fn draw(&self, buffer: &mut Buffer) {
        Block::draw(self, buffer);
    }
    fn draw_room(&self, buffer: &mut Buffer, room: Room) {
        Block::draw_room(self, buffer, room);
    }
    fn draw_screen(&self, buffer: &mut Buffer) {
        Block::draw_screen(self, buffer);
    }
    fn picture(&self, room: Room) -> Option<Picture> {
        Block::picture(self, room)
    }
    fn graphics(&self, room: Room) -> Option<Graphics> {
        Block::graphics(self, room)
    }
    fn resized(&mut self, room: Room, cx: &mut Cx<'_>) {
        Block::resized(self, room, cx);
    }
    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        Block::call(self, method, args, cx)
    }
    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        Block::event(self, event, cx);
    }
    fn wake(&mut self, cx: &mut Cx<'_>) {
        Block::wake(self, cx);
    }
}

impl Host {
    pub fn new(store: Store) -> Self {
        Self {
            kinds: Vec::new(),
            blocks: HashMap::new(),
            store,
        }
    }

    pub fn add<B: Block>(&mut self) -> Result<(), String> {
        let spec = B::spec();
        spec.check()?;
        if self
            .kinds
            .iter()
            .any(|k| k.spec.creator() == spec.creator())
        {
            return Err(format!("creator name {:?} is used twice", spec.creator()));
        }
        self.kinds.push(Kind {
            spec,
            make: |options, saved, cx| {
                let options = if options.is_null() {
                    json!({})
                } else {
                    options
                };
                let options = serde_json::from_value(options)
                    .map_err(|e| Error::bad_request(format!("options: {e}")))?;
                let state = saved.map(B::State::deserialize);
                let fits = !matches!(state, Some(Err(_)));
                let block = B::new(options, state.and_then(Result::ok), cx)?;
                Ok((Box::new(block), fits))
            },
        });
        Ok(())
    }

    /// The response, preceded by any events that the request caused.
    pub fn handle(&mut self, link: Link, request: Request, now: Instant) -> Vec<Outgoing> {
        let p = request.payload;
        let id = p["block_id"].as_str().unwrap_or_default().to_owned();
        let mut out = Vec::new();
        let result = match request.method.as_str() {
            "block_creator.list" => {
                let creators: Vec<_> = self.kinds.iter().map(|k| k.spec.to_json()).collect();
                Ok(json!({"creators": creators}))
            }
            "block.create" | "block.restore" => self.make(link, &id, &p, now, &mut out),
            "block.close" => self.close(&id),
            "block.snapshot" => self.snapshot(&id, &p),
            "block.event" => self.event(&id, &p["event"], now, &mut out),
            "block.method" => self.method(&id, &p, now, &mut out),
            other => Err(Error::method_not_found(other)),
        };
        if let Err(e) = &result {
            log::line(&format!("{} {id}: {e}", request.method));
        }
        out.push(Outgoing::response(request.id, result));
        out
    }

    /// The block types in the format expected by Rex 1.1.
    pub(crate) fn creators(&self) -> Vec<Value> {
        self.kinds.iter().map(|k| k.spec.for_pipes()).collect()
    }

    pub(crate) fn draw(
        &self,
        id: &str,
        room: Room,
    ) -> Result<(Buffer, Option<Picture>, Option<Graphics>), Error> {
        let live = self.blocks.get(id).ok_or_else(|| no_block(id))?;
        guard(|| {
            let mut buffer = room.buffer();
            live.block.draw_room(&mut buffer, room);
            (buffer, live.block.picture(room), live.block.graphics(room))
        })
    }

    pub(crate) fn wants_mouse(&self, id: &str) -> (bool, bool) {
        let live = self.blocks.get(id);
        live.map_or((false, false), |l| self.kinds[l.kind].spec.wants_mouse())
    }

    /// The blocks that want to be notified when their pane is closed.
    pub(crate) fn wanting_closing(&self) -> Vec<String> {
        let wants = |l: &Live| self.kinds[l.kind].spec.wants_closing();
        let some = self.blocks.iter().filter(|(_, l)| wants(l));
        some.map(|(id, _)| id.clone()).collect()
    }

    pub(crate) fn wants_releases(&self, id: &str) -> bool {
        let live = self.blocks.get(id);
        live.is_some_and(|l| self.kinds[l.kind].spec.wants_releases())
    }

    pub(crate) fn has(&self, id: &str) -> bool {
        self.blocks.contains_key(id)
    }

    /// Handles input typed in the block's terminal.
    pub(crate) fn input(&mut self, id: &str, event: Event, now: Instant) -> Vec<Outgoing> {
        let mut out = Vec::new();
        let result = self.with(id, now, &mut out, |live, cx| {
            live.block.event(event, cx);
            Ok(())
        });
        if let Err(e) = result {
            log::line(&format!("input {id}: {e}"));
        }
        out
    }

    /// Tells the block that one of its terminals opened or changed room.
    pub(crate) fn resized(&mut self, id: &str, room: Room, now: Instant) -> Vec<Outgoing> {
        let mut out = Vec::new();
        let result = self.with(id, now, &mut out, |live, cx| {
            live.block.resized(room, cx);
            Ok(())
        });
        if let Err(e) = result {
            log::line(&format!("resized {id}: {e}"));
        }
        out
    }

    pub fn next_wake(&self) -> Option<Instant> {
        self.blocks.values().filter_map(|b| b.wake).min()
    }

    /// Wakes every block whose timer has expired.
    pub fn wake(&mut self, now: Instant) -> Vec<(Link, Outgoing)> {
        let due: Vec<_> = self
            .blocks
            .iter()
            .filter(|(_, b)| b.wake.is_some_and(|t| t <= now))
            .map(|(id, b)| (id.clone(), b.link))
            .collect();
        let mut all = Vec::new();
        for (id, link) in due {
            let mut out = Vec::new();
            let result = self.with(&id, now, &mut out, |live, cx| {
                live.wake = None;
                live.block.wake(cx);
                Ok(())
            });
            if let Err(e) = result {
                log::line(&format!("wake {id}: {e}"));
            }
            all.extend(out.into_iter().map(|o| (link, o)));
        }
        all
    }

    fn make(
        &mut self,
        link: Link,
        id: &str,
        p: &Value,
        now: Instant,
        out: &mut Vec<Outgoing>,
    ) -> Result<Value, Error> {
        let flavor = p["flavor"].as_str().unwrap_or_default();
        let kind = self
            .kinds
            .iter()
            .position(|k| k.spec.flavor() == flavor)
            .ok_or_else(|| Error::not_found(format!("no flavor {flavor:?}")))?;
        if id.is_empty() {
            return Err(Error::bad_request("block_id is missing"));
        }
        let Kind { spec, make } = &self.kinds[kind];
        // Our own copy is never older than the server's snapshot.
        let saved = self.store.load(spec.creator(), id).or_else(|| {
            let dir = p["dir"].as_str()?;
            store::read(&Path::new(dir).join(SNAPSHOT))
        });
        let session = p["session_id"].as_str().unwrap_or_default().to_owned();
        let mut cx = Cx::new(id, &session);
        let (block, fits) = guard(|| make(p["options"].clone(), saved.as_ref(), &mut cx))??;
        if let (false, Some(saved)) = (fits, &saved) {
            // An error here would make Rex discard the block permanently.
            log::line(&format!(
                "{id}: the saved state does not fit, starting anew"
            ));
            self.store.set_aside(spec.creator(), id, saved);
        }
        let asked = cx.asked;
        let live = Live {
            kind,
            session,
            link,
            block,
            saved: Value::Null,
            wake: None,
        };
        self.blocks.insert(id.into(), live);
        self.settle(id, asked, now, out)?;
        Ok(json!({"block_id": id}))
    }

    fn close(&mut self, id: &str) -> Result<Value, Error> {
        let live = self.blocks.remove(id).ok_or_else(|| no_block(id))?;
        self.store.forget(self.kinds[live.kind].spec.creator(), id);
        Ok(json!({}))
    }

    fn snapshot(&mut self, id: &str, p: &Value) -> Result<Value, Error> {
        let live = self.blocks.get(id).ok_or_else(|| no_block(id))?;
        let dir = p["dir"]
            .as_str()
            .ok_or_else(|| Error::bad_request("dir is missing"))?;
        store::write(&Path::new(dir).join(SNAPSHOT), &live.saved).map_err(Error::internal)?;
        Ok(json!({}))
    }

    fn event(
        &mut self,
        id: &str,
        event: &Value,
        now: Instant,
        out: &mut Vec<Outgoing>,
    ) -> Result<Value, Error> {
        let event = Event::parse(event);
        if matches!(&event, Event::Sibling(s) if s.block_id == id) {
            return Ok(json!({}));
        }
        self.with(id, now, out, |live, cx| {
            live.block.event(event, cx);
            Ok(json!({}))
        })
    }

    fn method(
        &mut self,
        id: &str,
        p: &Value,
        now: Instant,
        out: &mut Vec<Outgoing>,
    ) -> Result<Value, Error> {
        let live = self.blocks.get(id).ok_or_else(|| no_block(id))?;
        let method = p["method"].as_str().unwrap_or_default();
        if !self.kinds[live.kind].spec.has_method(method) {
            return Err(Error::method_not_found(method));
        }
        let args = match &p["args"] {
            Value::Null => json!({}),
            args => args.clone(),
        };
        if method == SCREEN {
            return guard(|| draw(&*live.block, &args))?;
        }
        self.with(id, now, out, |live, cx| live.block.call(method, args, cx))
    }

    fn with<T>(
        &mut self,
        id: &str,
        now: Instant,
        out: &mut Vec<Outgoing>,
        f: impl FnOnce(&mut Live, &mut Cx<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let live = self.blocks.get_mut(id).ok_or_else(|| no_block(id))?;
        let session = live.session.clone();
        let mut cx = Cx::new(id, &session);
        let result = guard(|| f(live, &mut cx));
        let asked = cx.asked;
        self.settle(id, asked, now, out)?;
        result?
    }

    /// Carries out what a block requested, and saves its state if it changed.
    fn settle(
        &mut self,
        id: &str,
        asked: Asked,
        now: Instant,
        out: &mut Vec<Outgoing>,
    ) -> Result<(), Error> {
        let Some(live) = self.blocks.get_mut(id) else {
            return Ok(());
        };
        let spec = &self.kinds[live.kind].spec;
        if let Some(time) = asked.wake {
            live.wake = Some(now + time);
        }
        for (name, payload) in asked.events {
            if spec.has_event(&name) {
                out.push(Outgoing::event(id, &name, payload));
            } else {
                log::line(&format!("{id}: event {name:?} is not in the spec"));
            }
        }
        if asked.redraw {
            out.push(Outgoing::event(id, CHANGED, json!({})));
        }
        let state = guard(|| live.block.state())??;
        if state != live.saved {
            self.store.save(spec.creator(), id, &state);
            live.saved = state;
        }
        Ok(())
    }
}

fn draw(block: &dyn AnyBlock, args: &Value) -> Result<Value, Error> {
    let side = |name: &str, default: u64, max: u64| match &args[name] {
        Value::Null => Ok(default),
        v => v
            .as_u64()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| Error::bad_request(format!("{name}: use a number from 1 to {max}"))),
    };
    let (columns, rows) = (
        side("columns", 80, MAX_COLUMNS)?,
        side("rows", 24, MAX_ROWS)?,
    );
    let lines = match args["format"].as_str() {
        None | Some("text") => screen::text,
        Some("ansi") => screen::ansi,
        Some(other) => return Err(Error::bad_request(format!("no format {other:?}"))),
    };
    let mut buffer = Buffer::empty(Rect::new(0, 0, columns as u16, rows as u16));
    block.draw_screen(&mut buffer);
    Ok(json!({"columns": columns, "rows": rows, "lines": lines(&buffer)}))
}

/// When a program exits, all its blocks are lost and Rex 1.0.1 does not restart it.
/// Panics must therefore be contained within the call.
fn guard<T>(f: impl FnOnce() -> T) -> Result<T, Error> {
    catch_unwind(AssertUnwindSafe(f)).map_err(|p| {
        let text = message(&*p);
        log::line(&format!("panic: {text}"));
        Error::internal(format!("the block panicked: {text}"))
    })
}

fn message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message")
}

fn no_block(id: &str) -> Error {
    Error::not_found(format!("no block {id:?}"))
}
