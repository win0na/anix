//! Startup and connection handling for Rex 1.1: JSON lines over two pipes, plus a
//! socket per block on which the block acts as a terminal program. Based on
//! 1.1.0-preview.2.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{Value, json};

use crate::graphic::{Graphics, Tracker};
use crate::input::Input;
use crate::picture::{self, Picture, Room, from_base64url, next_image_id};
use crate::placed::{self, Watch};
use crate::spec::CHANGED;
use crate::wire::{Notice, Outgoing, Reply, Request};
use crate::{Error, Event, Host, log, screen};

/// Environment variable with the file descriptors of the two pipes, read end first.
pub const PIPES: &str = "REX_PLUGIN_PIPES";

/// The latest protocol revision this was tested with.
const API_REVISION: u64 = 69;
const SLOW: Duration = Duration::from_secs(5);

/// The first byte sent on a data socket, followed by the token.
const TERMINAL: u8 = 1;
/// The frame types received on a data socket.
pub(crate) const TYPED: u8 = 1;
pub(crate) const RESIZED: u8 = 2;
const MAX_FRAME: usize = 16 << 20;

/// Alternate screen, bracketed paste, focus events, hidden cursor, no line wrap,
/// reset keyboard mode.
const BEGIN: &str = "\x1b[?1049;2004;1004h\x1b[?25;7l\x1b[=1;1u\x1b[2J";
/// Report every key as an escape sequence, including repeats and releases.
const RELEASES: &str = "\x1b[=11;1u";
/// Report mouse buttons and scrolling, with numeric cell positions.
const MOUSE: &str = "\x1b[?1000;1006h";
/// The same, plus movement without a pressed button.
const MOVEMENT: &str = "\x1b[?1003;1006h";
const DRAW: &str = "\x1b[?2026h";
const DRAWN: &str = "\x1b[?2026l";

pub(crate) enum Arrived {
    Line(String),
    /// The server closed its end.
    Gone,
    Frame(u64, u8, Vec<u8>),
    Closed(u64),
    /// The number of bytes of a drawing still being sent to the client.
    Written(u64, usize),
    /// The blocks that are currently in a window.
    Placed(HashSet<String>),
}

struct Terminal {
    /// The ID assigned by the server.
    stream: u64,
    block: String,
    socket: UnixStream,
    room: Room,
    input: Input,
    sent: u64,
    lines: Vec<String>,
    /// The width of the lines currently on the terminal.
    lines_width: u16,
    picture: Option<Picture>,
    /// The wire id used for this terminal's picture.
    picture_id: u32,
    /// Wire ids for the block's graphics as seen by this terminal.
    graphics: Tracker,
    /// Deletions and clears that must precede the next drawing.
    pending: String,
    asked: bool,
    /// Forces a full clear on the next drawing, even for an empty room.
    force_clear: bool,
    /// Drawings are written by a separate thread, so a slow client does not block the
    /// plugin. While that thread is busy, newer drawings replace each other and only
    /// the latest is sent.
    writer: Sender<Vec<u8>>,
    busy: bool,
    behind: bool,
}

struct Server<W: Write> {
    out: W,
    host: Host,
    endpoint: String,
    /// Keyed by our own IDs. The server numbers the streams of each block from 1, so
    /// its IDs are not unique across blocks.
    terminals: HashMap<u64, Terminal>,
    opened: u64,
    numbers: HashMap<String, u64>,
    arrive: Sender<Arrived>,
    /// Disabled in tests, where there is no Rex to query.
    may_watch: bool,
    watch: Option<Watch>,
    looks: HashMap<String, Looks>,
}

/// What we know about a block's visibility.
#[derive(Default)]
struct Looks {
    /// A terminal has been attached at least once.
    opened: bool,
    placed: bool,
    /// The block was in a window, but no longer is.
    gone: bool,
    told: Option<bool>,
}

/// The most messages to handle before the blocks get their turn.
const AT_ONCE: usize = 100;

/// Runs until the server asks the plugin to stop or disconnects.
pub fn serve(pipes: &str, host: Host) -> io::Result<()> {
    let open = |fd: Option<&str>, write: bool| {
        let fd: u32 = fd
            .and_then(|n| n.trim().parse().ok())
            .ok_or_else(|| io::Error::other(format!("{PIPES} is {pipes:?}")))?;
        File::options()
            .read(!write)
            .write(write)
            .open(format!("/dev/fd/{fd}"))
    };
    let mut fds = pipes.split(',');
    let input = open(fds.next(), false)?;
    let output = open(fds.next(), true)?;
    run(input, output, host, true, channel())
}

pub(crate) fn run(
    input: impl Read + Send + 'static,
    out: impl Write,
    host: Host,
    may_watch: bool,
    (arrive, arrivals): (Sender<Arrived>, Receiver<Arrived>),
) -> io::Result<()> {
    let lines = arrive.clone();
    thread::spawn(move || {
        for line in BufReader::new(input).lines() {
            let Ok(line) = line else { break };
            if lines.send(Arrived::Line(line)).is_err() {
                return;
            }
        }
        let _ = lines.send(Arrived::Gone);
    });
    let mut server = Server {
        out,
        host,
        endpoint: String::new(),
        terminals: HashMap::new(),
        opened: 0,
        numbers: HashMap::new(),
        arrive,
        may_watch,
        watch: None,
        looks: HashMap::new(),
    };
    server.run(&arrivals)
}

impl<W: Write> Server<W> {
    fn run(&mut self, arrivals: &Receiver<Arrived>) -> io::Result<()> {
        loop {
            let mut arrived = match self.host.next_wake() {
                Some(t) => arrivals.recv_timeout(t.saturating_duration_since(Instant::now())),
                None => arrivals.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            // A block that is slow to wake must not fall behind with its messages, or Rex
            // takes it for dead.
            for left in (0..AT_ONCE).rev() {
                match arrived {
                    Ok(Arrived::Gone) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
                    Err(RecvTimeoutError::Timeout) => break,
                    Ok(arrived) => {
                        if !self.arrived(arrived)? {
                            return Ok(());
                        }
                    }
                }
                if left == 0 {
                    break;
                }
                arrived = arrivals.recv_timeout(Duration::ZERO);
            }
            let woken = self.host.wake(Instant::now());
            self.tell(woken.into_iter().map(|(_, o)| o).collect())?;
        }
    }

    /// Returns false when it is time to exit.
    fn arrived(&mut self, arrived: Arrived) -> io::Result<bool> {
        match arrived {
            Arrived::Line(line) => return self.line(&line),
            Arrived::Frame(number, kind, bytes) => self.frame(number, kind, &bytes)?,
            Arrived::Closed(number) => self.closed(number)?,
            Arrived::Written(number, bytes) => self.written(number, bytes)?,
            Arrived::Placed(blocks) => self.placed(&blocks)?,
            Arrived::Gone => return Ok(false),
        }
        Ok(true)
    }

    fn send(&mut self, message: &Value) -> io::Result<()> {
        log::line(&format!("> {message}"));
        writeln!(self.out, "{message}")?;
        self.out.flush()
    }

    /// Returns false when it is time to exit.
    fn line(&mut self, line: &str) -> io::Result<bool> {
        log::line(&format!("< {line}"));
        let Ok(mut m) = serde_json::from_str::<Value>(line) else {
            log::line("invalid message");
            return Ok(true);
        };
        let kind = m["type"].as_str().unwrap_or_default().to_owned();
        let block = m["block_id"].as_str().unwrap_or_default().to_owned();
        match kind.as_str() {
            "hello" => {
                self.endpoint = m["data_endpoint"].as_str().unwrap_or_default().into();
                let revision = m["api_revision"].as_u64().unwrap_or(API_REVISION);
                self.send(&json!({
                    "type": "welcome",
                    "api_revision": revision.min(API_REVISION),
                    "version": env!("CARGO_PKG_VERSION"),
                    "creators": self.host.creators(),
                }))?;
            }
            "block.create" | "block.restore" => {
                let (creator, flavor) = (&m["creator"], &m["flavor"]);
                let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
                m["flavor"] = format!("{}.{}", text(creator), text(flavor)).into();
                self.ask(&kind, m, false)?;
                self.watch_or_not();
            }
            "block.snapshot" => self.ask(&kind, m, false)?,
            "block.close" => {
                self.ask(&kind, m, false)?;
                self.hang_up(&block, |_| true);
                self.looks.remove(&block);
                self.watch_or_not();
            }
            "block.call" => self.ask("block.method", m, true)?,
            "block.event" => {
                let seq = m["seq"].clone();
                let request = Request {
                    id: String::new(),
                    method: kind,
                    payload: m,
                };
                let mut out = self.host.handle(0, request, Instant::now());
                out.pop();
                self.tell(out)?;
                self.send(&json!({"type": "ack", "block_id": block, "seq": seq}))?;
            }
            "terminal.open" => {
                let result = self.open(&block, &m);
                let room = result.as_ref().ok().map(|&(_, room)| room);
                self.looks.entry(block.clone()).or_default().opened |= result.is_ok();
                self.reply(&m["id"], result.map(|_| Value::Null))?;
                if let Some(room) = room {
                    let out = self.host.resized(&block, room, Instant::now());
                    self.tell(out)?;
                }
                self.look(&block)?;
                self.paint(&block)?;
            }
            "data.cancel" => {
                let stream = m["stream_id"].as_u64();
                self.hang_up(&block, |t| Some(t.stream) == stream);
            }
            "ping" => self.reply(&m["id"], Ok(Value::Null))?,
            "shutdown" => {
                self.send(&json!({"type": "bye", "reason": "shutdown"}))?;
                return Ok(false);
            }
            // The server expects a response to every message with an ID.
            other if m["id"].is_u64() && other != "reply" => {
                self.reply(&m["id"], Err(Error::method_not_found(other)))?;
            }
            _ => {}
        }
        Ok(true)
    }

    fn ask(&mut self, method: &str, m: Value, wants_result: bool) -> io::Result<()> {
        let id = m["id"].clone();
        let request = Request {
            id: String::new(),
            method: method.into(),
            payload: m,
        };
        let mut out = self.host.handle(0, request, Instant::now());
        let result = match out.pop() {
            Some(Outgoing::Response { reply, .. }) => match reply {
                Reply::Payload(v) if wants_result => Ok(v),
                Reply::Payload(_) => Ok(Value::Null),
                Reply::Error(e) => Err(e),
            },
            _ => Err(Error::internal("the block did not respond")),
        };
        self.reply(&id, result)?;
        self.tell(out)
    }

    fn reply(&mut self, id: &Value, result: Result<Value, Error>) -> io::Result<()> {
        let mut m = json!({"type": "reply", "id": id});
        match result {
            Ok(Value::Null) => {}
            Ok(v) => m["result"] = v,
            Err(e) => m["error"] = json!({"code": e.code, "message": e.message}),
        }
        self.send(&m)
    }

    /// Sends the events emitted by blocks. `changed` only triggers a redraw here and
    /// is not forwarded, since an animation would otherwise wake every block in the
    /// session.
    fn tell(&mut self, all: Vec<Outgoing>) -> io::Result<()> {
        let mut changed = Vec::new();
        for o in all {
            let Outgoing::Event {
                payload:
                    Notice::BlockEvent {
                        block_id,
                        name,
                        payload,
                    },
            } = o
            else {
                continue;
            };
            if name == CHANGED {
                if !changed.contains(&block_id) {
                    changed.push(block_id);
                }
                continue;
            }
            let seq = self.numbers.entry(block_id.clone()).or_default();
            *seq += 1;
            let m = json!({"type": "block.action", "block_id": block_id, "seq": *seq,
                "action": {"type": "event", "payload": {"name": name, "payload": payload}}});
            self.send(&m)?;
        }
        for block in changed {
            self.paint(&block)?;
        }
        Ok(())
    }

    /// The thread reading the socket then reports that it is closed.
    fn hang_up(&self, block: &str, which: impl Fn(&Terminal) -> bool) {
        for t in self.terminals.values() {
            if t.block == block && which(t) {
                let _ = t.socket.shutdown(Shutdown::Both);
            }
        }
    }

    fn open(&mut self, block: &str, m: &Value) -> Result<(u64, Room), Error> {
        let stream = m["stream_id"]
            .as_u64()
            .ok_or_else(|| Error::bad_request("stream_id is missing"))?;
        let token = m["token"]
            .as_str()
            .and_then(from_base64url)
            .ok_or_else(|| Error::bad_request("the token is not valid base64"))?;
        let side = |name: &str| m["size"][name].as_u64().unwrap_or(0) as u16;
        let room = Room {
            columns: side("columns"),
            rows: side("rows"),
            cell_width: side("cell_width"),
            cell_height: side("cell_height"),
        };
        let mut socket = UnixStream::connect(&self.endpoint).map_err(Error::internal)?;
        let mut reader = socket.try_clone().map_err(Error::internal)?;
        socket
            .set_write_timeout(Some(SLOW))
            .map_err(Error::internal)?;
        let mut first = vec![TERMINAL];
        first.extend(token);
        socket.write_all(&first).map_err(Error::internal)?;
        let mut begin = BEGIN.to_owned();
        if self.host.wants_releases(block) {
            begin.push_str(RELEASES);
        }
        match self.host.wants_mouse(block) {
            (_, true) => begin.push_str(MOVEMENT),
            (true, _) => begin.push_str(MOUSE),
            _ => {}
        }
        socket
            .write_all(begin.as_bytes())
            .map_err(Error::internal)?;

        self.opened += 1;
        let number = self.opened;
        let arrive = self.arrive.clone();
        thread::spawn(move || {
            while let Ok((kind, bytes)) = read_frame(&mut reader) {
                if arrive.send(Arrived::Frame(number, kind, bytes)).is_err() {
                    return;
                }
            }
            let _ = arrive.send(Arrived::Closed(number));
        });
        let writer = write(number, &socket, self.arrive.clone()).map_err(Error::internal)?;
        let terminal = Terminal {
            stream,
            block: block.into(),
            socket,
            room,
            input: Input::default(),
            sent: begin.len() as u64,
            lines: Vec::new(),
            lines_width: 0,
            picture: None,
            picture_id: next_image_id(),
            graphics: Tracker::default(),
            pending: String::new(),
            asked: false,
            force_clear: false,
            writer,
            busy: false,
            behind: false,
        };
        self.terminals.insert(number, terminal);
        Ok((number, room))
    }

    fn frame(&mut self, number: u64, kind: u8, bytes: &[u8]) -> io::Result<()> {
        let Some(t) = self.terminals.get_mut(&number) else {
            return Ok(());
        };
        let block = t.block.clone();
        match kind {
            TYPED => {
                let events = t.input.feed(bytes);
                for event in events {
                    let out = self.host.input(&block, event, Instant::now());
                    self.tell(out)?;
                }
            }
            RESIZED => {
                if let Some(room) = room(bytes) {
                    let changed = t.room != room;
                    t.room = room;
                    if changed {
                        t.reset_room();
                    }
                    let out = self.host.resized(&block, room, Instant::now());
                    self.tell(out)?;
                    if changed {
                        self.paint(&block)?;
                    }
                }
            }
            other => log::line(&format!("a frame of kind {other}: {bytes:?}")),
        }
        Ok(())
    }

    fn closed(&mut self, number: u64) -> io::Result<()> {
        let Some(t) = self.terminals.remove(&number) else {
            return Ok(());
        };
        self.send(&json!({"type": "data.closed", "block_id": t.block,
            "stream_id": t.stream, "code": 1, "count": t.sent,
            "message": "the terminal was closed", "terminal_result": "failed"}))?;
        self.look(&t.block)
    }

    fn watch_or_not(&mut self) {
        if self.host.wanting_closing().is_empty() {
            self.watch = None;
        } else if self.may_watch && self.watch.is_none() {
            let arrive = self.arrive.clone();
            self.watch = placed::watch(move |b| arrive.send(Arrived::Placed(b)).is_ok());
        }
    }

    fn placed(&mut self, blocks: &HashSet<String>) -> io::Result<()> {
        for block in self.host.wanting_closing() {
            let looks = self.looks.entry(block.clone()).or_default();
            let placed = blocks.contains(&block);
            // A block that was never in a window is being used by a program.
            let gone = !placed && (looks.placed || looks.gone);
            let changed = std::mem::replace(&mut looks.gone, gone) != gone;
            looks.placed = placed;
            if changed && self.host.has(&block) {
                let out = self.host.input(&block, Event::Closed(gone), Instant::now());
                self.tell(out)?;
            }
            self.look(&block)?;
        }
        Ok(())
    }

    /// Tells the block when its visibility changes.
    fn look(&mut self, block: &str) -> io::Result<()> {
        if !self.host.has(block) {
            return Ok(());
        }
        let viewed = self.terminals.values().any(|t| t.block == block);
        let looks = self.looks.entry(block.into()).or_default();
        let shown = !looks.gone && (viewed || !looks.opened);
        let news = match looks.told {
            None => looks.gone || viewed,
            Some(told) => told != shown,
        };
        if !news {
            return Ok(());
        }
        looks.told = Some(shown);
        let out = self.host.input(block, Event::Shown(shown), Instant::now());
        self.tell(out)
    }

    fn written(&mut self, number: u64, bytes: usize) -> io::Result<()> {
        let Some(t) = self.terminals.get_mut(&number) else {
            return Ok(());
        };
        t.sent += bytes as u64;
        t.busy = false;
        if std::mem::take(&mut t.behind) {
            let block = t.block.clone();
            self.paint(&block)?;
        }
        Ok(())
    }

    fn paint(&mut self, block: &str) -> io::Result<()> {
        for t in self.terminals.values_mut().filter(|t| t.block == block) {
            if t.busy {
                t.behind = true;
                continue;
            }
            let drawn = self.host.draw(block, t.room);
            let (buffer, picture, graphics) = match drawn {
                Ok(d) => d,
                Err(e) => {
                    log::line(&format!("draw {block}: {e}"));
                    continue;
                }
            };
            let out = t.update(&buffer, picture, graphics);
            if out.is_empty() {
                continue;
            }
            let out = format!("{DRAW}{out}{DRAWN}");
            // This fails only if the socket is closed, which the reader reports.
            t.busy = t.writer.send(out.into_bytes()).is_ok();
        }
        Ok(())
    }
}

/// Exits when the terminal is dropped or the client disconnects.
fn write(number: u64, socket: &UnixStream, done: Sender<Arrived>) -> io::Result<Sender<Vec<u8>>> {
    let mut socket = socket.try_clone()?;
    let (writer, drawings) = channel::<Vec<u8>>();
    thread::spawn(move || {
        for drawing in drawings {
            if let Err(e) = socket.write_all(&drawing) {
                log::line(&format!("terminal {number}: {e}"));
                // This also stops the reader, which then reports the disconnect.
                let _ = socket.shutdown(Shutdown::Both);
                return;
            }
            if done.send(Arrived::Written(number, drawing.len())).is_err() {
                return;
            }
        }
    });
    Ok(writer)
}

impl Terminal {
    /// Forgets what this terminal showed and queues explicit deletions and a
    /// full clear for the next drawing.
    fn reset_room(&mut self) {
        if self.picture.is_some() {
            self.pending
                .push_str(&picture::remove_for_id(self.picture_id));
        }
        self.picture = None;
        self.pending.push_str(&self.graphics.clear());
        self.lines.clear();
        self.lines_width = 0;
        self.force_clear = true;
    }

    fn clear_tracked(&mut self) -> String {
        let mut out = String::new();
        if self.picture.is_some() {
            out.push_str(&picture::remove_for_id(self.picture_id));
        }
        self.picture = None;
        out.push_str(&self.graphics.clear());
        out
    }

    /// The output needed to update the terminal to the new drawing.
    fn update(
        &mut self,
        buffer: &Buffer,
        picture: Option<Picture>,
        graphics: Option<Graphics>,
    ) -> String {
        let mut out = std::mem::take(&mut self.pending);
        let lines = screen::ansi(buffer);
        let width = buffer.area.width;
        if lines.len() != self.lines.len() || self.lines_width != width || self.force_clear {
            self.force_clear = false;
            // A full clear erases placements and images as well, so start over.
            out.push_str(&self.clear_tracked());
            self.lines.clear();
            out.push_str("\x1b[0m\x1b[2J");
            self.lines_width = width;
        }
        for (y, line) in lines.iter().enumerate() {
            if self.lines.get(y) != Some(line) {
                out.push_str(&format!("\x1b[{};1H{line}", y + 1));
            }
        }
        self.lines = lines;

        let mut new_picture = None;
        if picture != self.picture {
            if self.picture.is_some() {
                out.push_str(&picture::remove_for_id(self.picture_id));
            }
            if let Some(p) = &picture
                && let Some(escape) = p.escape_with_id(self.picture_id, !self.asked)
            {
                self.asked = true;
                new_picture = Some(escape);
            }
            self.picture = picture;
        }
        // Deletions and uploads for graphics come before a new picture, so a
        // switch between picture and graphics clears the old one first.
        out.push_str(&self.graphics.update(graphics.as_ref()));
        if let Some(escape) = new_picture {
            out.push_str(&escape);
        }
        out
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let mut out = std::mem::take(&mut self.pending);
        if self.picture.is_some() {
            out.push_str(&picture::remove_for_id(self.picture_id));
        }
        if !self.graphics.is_empty() {
            out.push_str(&self.graphics.clear());
        }
        if !out.is_empty() {
            let _ = self.writer.send(out.into_bytes());
        }
    }
}

impl Room {
    pub(crate) fn buffer(self) -> Buffer {
        Buffer::empty(Rect::new(0, 0, self.columns, self.rows))
    }
}

/// Four 32-bit numbers: columns, rows, cell width and cell height.
fn room(b: &[u8]) -> Option<Room> {
    let n = |i: usize| {
        let four = b.get(i * 4..i * 4 + 4)?.try_into().ok()?;
        u16::try_from(u32::from_be_bytes(four)).ok()
    };
    Some(Room {
        columns: n(0)?,
        rows: n(1)?,
        cell_width: n(2)?,
        cell_height: n(3)?,
    })
}

/// A frame type, a 32-bit length, and the payload.
fn read_frame(from: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0; 5];
    from.read_exact(&mut head)?;
    let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if size > MAX_FRAME {
        return Err(io::Error::other("the frame is too large"));
    }
    let mut bytes = vec![0; size];
    from.read_exact(&mut bytes)?;
    Ok((head[0], bytes))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::net::UnixListener;

    use super::*;
    use crate::{Block, Cx, Spec, Store};

    struct Last(String);

    impl Block for Last {
        type Options = Value;
        type State = String;

        fn spec() -> Spec {
            Spec::new("test.last", "Last", "Shows the last key.").event("typed", json!({}))
        }
        fn new(_: Value, saved: Option<String>, _: &mut Cx<'_>) -> Result<Self, Error> {
            Ok(Self(saved.unwrap_or_else(|| "nothing".into())))
        }
        fn state(&self) -> String {
            self.0.clone()
        }
        fn draw(&self, buffer: &mut Buffer) {
            let style = ratatui::style::Style::new();
            buffer.set_string(0, 0, format!("{} {}", self.0, buffer.area.width), style);
        }
        fn event(&mut self, event: crate::Event, cx: &mut Cx<'_>) {
            if let crate::Event::Key(key) = event {
                self.0 = key.name();
                cx.emit("typed", json!({}));
                cx.redraw();
            }
        }
    }

    struct Watched;

    impl Block for Watched {
        type Options = Value;
        type State = ();

        fn spec() -> Spec {
            Spec::new("test.watched", "Watched", "Says who looks.")
                .event("shown", json!({}))
                .closing()
        }
        fn new(_: Value, _: Option<()>, _: &mut Cx<'_>) -> Result<Self, Error> {
            Ok(Self)
        }
        fn state(&self) {}
        fn draw(&self, _: &mut Buffer) {}
        fn event(&mut self, event: crate::Event, cx: &mut Cx<'_>) {
            if let crate::Event::Shown(shown) = event {
                cx.emit("shown", json!(shown));
            }
        }
    }

    fn until(socket: &mut UnixStream, wanted: &str) -> String {
        let mut all = Vec::new();
        let mut some = [0; 1024];
        loop {
            let n = socket.read(&mut some).unwrap();
            assert!(n > 0, "{wanted:?} is not in {all:?}");
            all.extend_from_slice(&some[..n]);
            let text = String::from_utf8_lossy(&all);
            if text.contains(wanted) {
                return text.into_owned();
            }
        }
    }

    /// Rex keeps the terminal of a closed pane open for "Undo Close".
    #[test]
    fn a_closed_pane_is_not_shown_though_its_terminal_is_open() {
        let mut host = Host::new(Store::none());
        host.add::<Watched>().unwrap();
        let mut server = Server {
            out: Vec::new(),
            host,
            endpoint: String::new(),
            terminals: HashMap::new(),
            opened: 0,
            numbers: HashMap::new(),
            arrive: channel().0,
            may_watch: false,
            watch: None,
            looks: HashMap::new(),
        };
        for id in ["block:1", "block:2"] {
            let make = json!({"type": "block.create", "id": 1, "session_id": "session:1",
                "block_id": id, "creator": "test.watched", "flavor": "default"});
            assert!(server.line(&make.to_string()).unwrap());
        }
        let room = Room {
            columns: 20,
            rows: 4,
            cell_width: 8,
            cell_height: 16,
        };
        let terminal = Terminal {
            stream: 1,
            block: "block:1".into(),
            socket: UnixStream::pair().unwrap().0,
            room,
            input: Input::default(),
            sent: 0,
            lines: Vec::new(),
            lines_width: 0,
            picture: None,
            picture_id: next_image_id(),
            graphics: Tracker::default(),
            pending: String::new(),
            asked: false,
            force_clear: false,
            writer: channel().0,
            busy: false,
            behind: false,
        };
        server.terminals.insert(1, terminal);
        server.looks.entry("block:1".into()).or_default().opened = true;
        server.look("block:1").unwrap();

        let mut told = |blocks: &[&str]| {
            server.out.clear();
            let blocks = blocks.iter().map(|b| b.to_string()).collect();
            server.placed(&blocks).unwrap();
            let out = String::from_utf8(server.out.clone()).unwrap();
            out.lines()
                .map(|l| {
                    let m: Value = serde_json::from_str(l).unwrap();
                    let shown = m["action"]["payload"]["payload"].as_bool().unwrap();
                    (m["block_id"].as_str().unwrap().to_owned(), shown)
                })
                .collect::<Vec<_>>()
        };
        // The list may predate the block, and the second block has no window.
        assert_eq!(told(&[]), []);
        assert_eq!(told(&["block:1"]), []);
        assert_eq!(told(&[]), [("block:1".into(), false)]);
        assert_eq!(told(&[]), []);
        assert_eq!(told(&["block:1"]), [("block:1".into(), true)]);
    }

    /// The messages are taken from a trace of 1.1.0-preview.2 and shortened.
    #[test]
    fn a_block_is_made_drawn_typed_in_and_resized() {
        let dir = std::env::temp_dir().join(format!("rex-pipes-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s");
        let listener = UnixListener::bind(&path).unwrap();
        let (mut tell, input) = UnixStream::pair().unwrap();
        let (output, hear) = UnixStream::pair().unwrap();
        for s in [&tell, &hear] {
            s.set_read_timeout(Some(SLOW)).unwrap();
        }
        let server = thread::spawn(move || {
            let mut host = Host::new(Store::none());
            host.add::<Last>().unwrap();
            host.add::<Watched>().unwrap();
            run(input, output, host, false, channel()).unwrap();
        });
        let mut hear = BufReader::new(hear);
        let mut next = || {
            let mut line = String::new();
            hear.read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let mut say = |m: Value| writeln!(tell, "{m}").unwrap();

        say(json!({"type": "hello", "api_revision": 70, "data_endpoint": path}));
        let welcome = next();
        assert_eq!(welcome["api_revision"], API_REVISION);
        let flavor = &welcome["creators"][0]["flavors"][0];
        assert_eq!(flavor["name"], "default");
        assert_eq!(flavor["ui"], json!(["terminal"]));

        say(
            json!({"type": "block.create", "id": 1, "session_id": "session:1",
            "block_id": "block:1", "creator": "test.last", "flavor": "default"}),
        );
        assert_eq!(next(), json!({"type": "reply", "id": 1}));
        say(
            json!({"type": "block.event", "block_id": "block:1", "seq": 1,
            "event": {"type": "session_view_changed", "payload": {}}}),
        );
        assert_eq!(
            next(),
            json!({"type": "ack", "block_id": "block:1", "seq": 1})
        );

        say(
            json!({"type": "terminal.open", "id": 2, "block_id": "block:1", "stream_id": 1,
            "token": "HKcSErUgcGYEYR-2clahxw",
            "size": {"columns": 30, "rows": 4, "cell_width": 8, "cell_height": 16}}),
        );
        let (mut data, _) = listener.accept().unwrap();
        data.set_read_timeout(Some(SLOW)).unwrap();
        assert_eq!(next(), json!({"type": "reply", "id": 2}));
        assert!(until(&mut data, "nothing 30").starts_with('\u{1}'));

        data.write_all(b"\x01\0\0\0\x03\x1b[A").unwrap();
        until(&mut data, "arrow_up 30");
        let action = next();
        assert_eq!(action["action"]["payload"]["name"], "typed");
        data.write_all(b"\x02\0\0\0\x10\0\0\0\x3c\0\0\0\x09\0\0\0\x08\0\0\0\x10")
            .unwrap();
        until(&mut data, "arrow_up 60");

        // The server numbers the streams of each block from 1.
        say(
            json!({"type": "block.create", "id": 5, "session_id": "session:1",
            "block_id": "block:2", "creator": "test.last", "flavor": "default"}),
        );
        assert_eq!(next(), json!({"type": "reply", "id": 5}));
        say(
            json!({"type": "terminal.open", "id": 6, "block_id": "block:2", "stream_id": 1,
            "token": "HKcSErUgcGYEYR-2clahxw",
            "size": {"columns": 20, "rows": 4, "cell_width": 8, "cell_height": 16}}),
        );
        let (mut other, _) = listener.accept().unwrap();
        other.set_read_timeout(Some(SLOW)).unwrap();
        assert_eq!(next(), json!({"type": "reply", "id": 6}));
        until(&mut other, "nothing 20");
        data.write_all(b"\x01\0\0\0\x03\x1b[B").unwrap();
        until(&mut data, "arrow_down 60");
        assert_eq!(next()["block_id"], "block:1");
        say(json!({"type": "block.close", "id": 7, "block_id": "block:2"}));
        assert_eq!(next(), json!({"type": "reply", "id": 7}));
        assert_eq!(next()["block_id"], "block:2");
        data.write_all(b"\x01\0\0\0\x03\x1b[C").unwrap();
        until(&mut data, "arrow_right 60");
        assert_eq!(next()["block_id"], "block:1");

        say(json!({"type": "something.new", "id": 3}));
        assert_eq!(next()["error"]["code"], "method_not_found");
        drop(data);
        assert_eq!(next()["type"], "data.closed");

        // Two clients view this block. It is told when the first one arrives and
        // when the last one leaves.
        say(
            json!({"type": "block.create", "id": 8, "session_id": "session:1",
            "block_id": "block:3", "creator": "test.watched", "flavor": "default"}),
        );
        assert_eq!(next(), json!({"type": "reply", "id": 8}));
        let mut views = Vec::new();
        for id in [9, 10] {
            say(
                json!({"type": "terminal.open", "id": id, "block_id": "block:3", "stream_id": id,
                "token": "HKcSErUgcGYEYR-2clahxw",
                "size": {"columns": 20, "rows": 4, "cell_width": 8, "cell_height": 16}}),
            );
            views.push(listener.accept().unwrap().0);
            assert_eq!(next(), json!({"type": "reply", "id": id}));
            if id == 9 {
                assert_eq!(next()["action"]["payload"]["payload"], true);
            }
        }
        views.pop();
        assert_eq!(next()["type"], "data.closed");
        views.pop();
        assert_eq!(next()["type"], "data.closed");
        assert_eq!(next()["action"]["payload"]["payload"], false);
        say(json!({"type": "shutdown", "grace_ms": 1000}));
        assert_eq!(next()["type"], "bye");
        server.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}
