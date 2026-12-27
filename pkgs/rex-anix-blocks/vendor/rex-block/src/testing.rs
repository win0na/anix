//! Simulates a Rex server, so tests can use a block the way a person does: with
//! keys, a mouse, a screen, and panes that open and close. It speaks the Rex 1.1
//! protocol to the same code that handles a real server.
//!
//! ```
//! # use rex_block::ratatui::{buffer::Buffer, style::Style};
//! # use rex_block::serde_json::{Value, json};
//! # use rex_block::{Block, Cx, Error, Event, Plugin, Spec};
//! # struct Last(String);
//! # impl Block for Last {
//! #     type Options = Value;
//! #     type State = String;
//! #     fn spec() -> Spec { Spec::new("test.last", "Last", "Shows the last key.") }
//! #     fn new(_: Value, s: Option<String>, _: &mut Cx<'_>) -> Result<Self, Error> {
//! #         Ok(Self(s.unwrap_or_default()))
//! #     }
//! #     fn state(&self) -> String { self.0.clone() }
//! #     fn draw(&self, b: &mut Buffer) { b.set_string(0, 0, &self.0, Style::new()); }
//! #     fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
//! #         if let Event::Key(key) = event { self.0 = key.name(); cx.redraw(); }
//! #     }
//! # }
//! use rex_block::testing::Rex;
//!
//! let rex = Rex::start(Plugin::new().block::<Last>());
//! let pane = rex.open("test.last", json!({}));
//! pane.key("arrow_up");
//! pane.wait_for("arrow_up");
//! ```
//!
//! The simulation does not cover how the Rex app renders a block, or how other
//! versions of Rex behave.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use std::{env, fs, process};

use ratatui::layout::Rect;
use ratatui::text::Span;
use serde_json::{Value, json};

use crate::picture::from_base64url;
use crate::pipes::{self, Arrived, RESIZED, TYPED};
use crate::{Picture, Plugin, Room, Store};
use miniz_oxide::inflate::decompress_to_vec_zlib;

/// How long to wait before a test fails.
const PATIENCE: Duration = Duration::from_secs(10);
const LOOK_AGAIN: Duration = Duration::from_millis(20);
/// An arbitrary 16-byte token.
const TOKEN: &str = "HKcSErUgcGYEYR-2clahxw";
const ROOM: Room = Room {
    columns: 80,
    rows: 24,
    cell_width: 8,
    cell_height: 16,
};

/// An image the simulated terminal received over the graphics protocol.
#[derive(Clone, Debug, PartialEq)]
pub struct SeenImage {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    /// Decoded RGBA data, four bytes per pixel.
    pub rgba: Arc<Vec<u8>>,
}

/// A placement the simulated terminal currently shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeenPlacement {
    pub image: u32,
    pub placement: u32,
    pub area: Rect,
    pub z: i32,
}

/// The graphics state of a simulated terminal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SeenGraphics {
    pub images: Vec<SeenImage>,
    pub placements: Vec<SeenPlacement>,
}

/// One graphics protocol command received by the simulated terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphicsCommand {
    /// Control keys, before the semicolon.
    pub keys: String,
    /// Length in bytes of the payload after the semicolon.
    pub payload: usize,
}

/// A simulated server running one plugin.
pub struct Rex {
    all: Arc<All>,
}

/// An open block and the contents of its screen.
pub struct Pane {
    all: Arc<All>,
    id: String,
}

struct All {
    plugin: Plugin,
    dir: PathBuf,
    listener: UnixListener,
    link: Mutex<Option<Link>>,
    known: Mutex<Known>,
    news: Condvar,
    count: AtomicU64,
}

/// The connection to the plugin, which runs in its own thread.
struct Link {
    to: UnixStream,
    arrive: Sender<Arrived>,
    runs: JoinHandle<()>,
}

#[derive(Default)]
struct Known {
    replies: HashMap<u64, Value>,
    blocks: HashMap<String, About>,
    /// The blocks that are currently in a window.
    placed: HashSet<String>,
}

struct About {
    create: Value,
    events: Vec<(String, Value)>,
    views: Vec<View>,
    room: Room,
}

struct View {
    socket: UnixStream,
    screen: Arc<Mutex<Screen>>,
}

impl Rex {
    pub fn start(plugin: Plugin) -> Self {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("rext-{}-{number}", process::id());
        // Socket paths are limited to about 100 bytes.
        let base = Some(env::temp_dir()).filter(|d| d.as_os_str().len() < 70);
        let dir = base.unwrap_or_else(|| "/tmp".into()).join(name);
        fs::create_dir_all(&dir).unwrap();
        let all = Arc::new(All {
            plugin,
            listener: UnixListener::bind(dir.join("s")).unwrap(),
            dir,
            link: Mutex::default(),
            known: Mutex::default(),
            news: Condvar::new(),
            count: AtomicU64::new(1),
        });
        all.connect();
        Self { all }
    }

    /// Opens a block in a window with a screen of 80 by 24 cells.
    ///
    /// # Panics
    /// If the block cannot be created. Use [`Rex::create`] to get the error instead.
    pub fn open(&self, creator: &str, options: Value) -> Pane {
        let pane = self.create(creator, options).unwrap();
        pane.view();
        pane
    }

    /// Creates a block without showing it.
    pub fn create(&self, creator: &str, options: Value) -> Result<Pane, String> {
        let number = self.all.count.fetch_add(1, Ordering::Relaxed);
        let id = format!("block:{number}");
        let create = json!({"session_id": "session:1", "block_id": id, "creator": creator,
            "flavor": "default", "options": options});
        let about = About {
            create: create.clone(),
            events: Vec::new(),
            views: Vec::new(),
            room: ROOM,
        };
        self.all.known().blocks.insert(id.clone(), about);
        self.all.ask("block.create", create)?;
        Ok(Pane {
            all: self.all.clone(),
            id,
        })
    }

    /// Restarts the plugin, as Rex does after a new build. Existing blocks are
    /// restored and visible panes are reattached.
    pub fn restart(&self) {
        self.all.disconnect();
        self.all.connect();
        let blocks: Vec<_> = {
            let mut known = self.all.known();
            let blocks = known.blocks.iter_mut();
            blocks
                .map(|(id, b)| (id.clone(), b.create.clone(), !b.views.is_empty()))
                .collect()
        };
        for (id, create, seen) in blocks {
            self.all.known().blocks.get_mut(&id).unwrap().views.clear();
            self.all.ask("block.restore", create).unwrap();
            if seen {
                self.all.view(&id);
            }
        }
    }
}

impl Drop for Rex {
    fn drop(&mut self) {
        self.all.disconnect();
        let _ = fs::remove_dir_all(&self.all.dir);
    }
}

impl All {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn connect(self: &Arc<Self>) {
        let (to, input) = UnixStream::pair().unwrap();
        let (output, from) = UnixStream::pair().unwrap();
        let (arrive, arrivals) = channel();
        let (plugin, state) = (self.plugin.clone(), self.dir.join("state"));
        let also = arrive.clone();
        let runs = thread::spawn(move || {
            let host = plugin.host(Store::new(state)).unwrap();
            pipes::run(input, output, host, false, (also, arrivals)).unwrap();
        });
        let all = Arc::downgrade(self);
        thread::spawn(move || {
            for line in BufReader::new(from).lines() {
                let (Ok(line), Some(all)) = (line, all.upgrade()) else {
                    return;
                };
                all.heard(serde_json::from_str(&line).unwrap());
            }
        });
        *self.link.lock().unwrap() = Some(Link { to, arrive, runs });
        self.say(
            &json!({"type": "hello", "api_revision": 64, "data_endpoint": self.dir.join("s")}),
        );
    }

    fn disconnect(&self) {
        let Some(link) = self.link.lock().unwrap().take() else {
            return;
        };
        let _ = link.to.shutdown(Shutdown::Both);
        for view in self.known().blocks.values().flat_map(|b| &b.views) {
            let _ = view.socket.shutdown(Shutdown::Both);
        }
        let ended = link.runs.join();
        assert!(ended.is_ok() || thread::panicking(), "the plugin panicked");
    }

    fn heard(&self, m: Value) {
        let mut known = self.known();
        match m["type"].as_str() {
            Some("reply") => {
                known.replies.insert(m["id"].as_u64().unwrap(), m);
            }
            Some("block.action") => {
                let event = &m["action"]["payload"];
                let name = event["name"].as_str().unwrap_or_default().to_owned();
                let block = m["block_id"].as_str().unwrap_or_default();
                if let Some(about) = known.blocks.get_mut(block) {
                    about.events.push((name, event["payload"].clone()));
                }
            }
            _ => {}
        }
        self.news.notify_all();
    }

    fn say(&self, m: &Value) {
        let mut link = self.link.lock().unwrap();
        writeln!(link.as_mut().expect("a plugin").to, "{m}").unwrap();
    }

    /// Sends a request and returns its ID.
    fn request(&self, kind: &str, mut m: Value) -> u64 {
        let id = self.count.fetch_add(1, Ordering::Relaxed);
        m["type"] = kind.into();
        m["id"] = id.into();
        self.say(&m);
        id
    }

    fn reply(&self, id: u64) -> Result<Value, String> {
        let mut answer = None;
        let there = self.wait(|known| {
            answer = known.replies.remove(&id);
            answer.is_some()
        });
        assert!(there, "no answer to request {id}");
        let answer = answer.unwrap_or_default();
        match answer["error"]["message"].as_str() {
            Some(e) => Err(e.to_owned()),
            None => Ok(answer["result"].clone()),
        }
    }

    fn ask(&self, kind: &str, m: Value) -> Result<Value, String> {
        let id = self.request(kind, m);
        self.reply(id)
    }

    /// Returns false on timeout.
    fn wait(&self, mut is: impl FnMut(&mut Known) -> bool) -> bool {
        let end = Instant::now() + PATIENCE;
        let mut known = self.known();
        loop {
            if is(&mut known) {
                return true;
            }
            if Instant::now() > end {
                return false;
            }
            let again = self.news.wait_timeout(known, LOOK_AGAIN);
            known = again.unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn view(self: &Arc<Self>, id: &str) {
        let room = self.known().blocks[id].room;
        let stream = self.count.fetch_add(1, Ordering::Relaxed);
        let request = self.request(
            "terminal.open",
            json!({"block_id": id, "stream_id": stream, "token": TOKEN,
                "size": {"columns": room.columns, "rows": room.rows,
                    "cell_width": room.cell_width, "cell_height": room.cell_height}}),
        );
        let (mut socket, _) = self.listener.accept().unwrap();
        self.reply(request).unwrap();
        let mut token = [0; 17];
        socket.read_exact(&mut token).unwrap();
        assert_eq!(Some(&token[1..]), from_base64url(TOKEN).as_deref());

        let screen = Arc::new(Mutex::new(Screen::new(room)));
        let view = View {
            socket: socket.try_clone().unwrap(),
            screen: screen.clone(),
        };
        let shows = screen.clone();
        let all = Arc::downgrade(self);
        thread::spawn(move || {
            let mut some = vec![0; 1 << 16];
            loop {
                while screen.lock().unwrap().stalled {
                    thread::sleep(LOOK_AGAIN);
                }
                let n = match socket.read(&mut some) {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let answer = screen.lock().unwrap().feed(&some[..n]);
                if !answer.is_empty() {
                    let _ = socket.write_all(&frame(TYPED, &answer));
                }
                let Some(all) = all.upgrade() else { return };
                all.news.notify_all();
            }
        });
        // Wait for the first drawing, as a user would.
        let drawn = self.wait(|_| shows.lock().unwrap().drawings > 0);
        assert!(drawn, "{id} draws nothing");
        let mut known = self.known();
        known.placed.insert(id.into());
        known.blocks.get_mut(id).unwrap().views.push(view);
        drop(known);
        self.tell_placed();
    }

    fn tell_placed(&self) {
        let placed = self.known().placed.clone();
        let link = self.link.lock().unwrap();
        let _ = link.as_ref().unwrap().arrive.send(Arrived::Placed(placed));
    }
}

impl Pane {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Calls a method, as the `rex` command and agents do.
    pub fn call(&self, method: &str, args: Value) -> Result<Value, String> {
        let m = json!({"block_id": self.id, "method": method, "args": args});
        self.all.ask("block.call", m)
    }

    /// Types a character such as `a` or `+`, or presses and releases a key such as
    /// `arrow_up`, `enter`, `ctrl+c` or `shift+tab`.
    pub fn key(&self, name: &str) {
        self.hold(name);
        self.release(name);
    }

    /// Presses a key without releasing it.
    pub fn hold(&self, name: &str) {
        self.send(|s| Some(encode(name, s.releases, 1)));
    }

    /// Releases a key. Blocks receive this only if they requested key releases.
    pub fn release(&self, name: &str) {
        self.send(|s| s.releases.then(|| encode(name, true, 3)));
    }

    pub fn paste(&self, text: &str) {
        self.send(|_| Some(format!("\x1b[200~{text}\x1b[201~")));
    }

    pub fn focus(&self, is: bool) {
        self.send(|_| Some(format!("\x1b[{}", if is { 'I' } else { 'O' })));
    }

    /// Left-clicks a cell, counted from 0. Blocks receive this only if they requested
    /// mouse events.
    pub fn click(&self, column: u16, row: u16) {
        self.mouse(0, column, row, true);
        self.mouse(0, column, row, false);
    }

    /// Scrolls down, or up if `lines` is negative.
    pub fn scroll(&self, lines: i32, column: u16, row: u16) {
        let button = if lines < 0 { 64 } else { 65 };
        for _ in 0..lines.abs() {
            self.mouse(button, column, row, true);
        }
    }

    /// Moves the mouse to a cell without clicking. Blocks receive this only if they
    /// requested mouse movement.
    pub fn point(&self, column: u16, row: u16) {
        if self.screen(|s| s.movement).unwrap_or(false) {
            self.mouse(35, column, row, true);
        }
    }

    /// Presses the left button at one cell, moves to another, and releases.
    /// Blocks receive this only if they requested mouse movement.
    pub fn drag(&self, from_column: u16, from_row: u16, to_column: u16, to_row: u16) {
        if !self.screen(|s| s.movement).unwrap_or(false) {
            return;
        }
        self.mouse(0, from_column, from_row, true);
        self.mouse(35, to_column, to_row, true);
        self.mouse(0, to_column, to_row, false);
    }

    fn mouse(&self, button: u16, column: u16, row: u16, down: bool) {
        let end = if down { 'M' } else { 'm' };
        let text = format!("\x1b[<{button};{};{}{end}", column + 1, row + 1);
        self.send(|s| s.mouse.then_some(text));
    }

    /// The text on the screen, one line per row, without trailing spaces.
    pub fn text(&self) -> String {
        self.screen(Screen::text).unwrap_or_default()
    }

    /// The image behind the text, if there is one.
    pub fn picture(&self) -> Option<Picture> {
        self.screen(Screen::picture).flatten()
    }

    /// The graphics shown by the terminal, if any.
    pub fn graphics(&self) -> Option<SeenGraphics> {
        self.screen(Screen::graphics).flatten()
    }

    /// The graphics protocol commands the terminal has received, oldest first.
    pub fn graphics_commands(&self) -> Vec<GraphicsCommand> {
        self.screen(|s| s.commands.clone()).unwrap_or_default()
    }

    /// The number of full-screen clears the terminal received.
    pub fn clears(&self) -> u64 {
        self.screen(|s| s.clears).unwrap_or(0)
    }

    /// The number of times the block has drawn to this screen.
    pub fn drawings(&self) -> u64 {
        self.screen(|s| s.drawings).unwrap_or(0)
    }

    /// The events emitted by the block, oldest first.
    pub fn events(&self) -> Vec<(String, Value)> {
        self.all.known().blocks[&self.id].events.clone()
    }

    /// Waits until the condition is true.
    ///
    /// # Panics
    /// After ten seconds, printing the contents of the screen.
    pub fn wait(&self, mut is: impl FnMut(&Self) -> bool) {
        let end = Instant::now() + PATIENCE;
        while !is(self) {
            assert!(
                Instant::now() < end,
                "waited in vain; the screen is\n{}",
                self.text()
            );
            let known = self.all.known();
            drop(self.all.news.wait_timeout(known, LOOK_AGAIN));
        }
    }

    pub fn wait_for(&self, text: &str) {
        self.wait(|p| p.text().contains(text));
    }

    /// Shows the block in one more client.
    pub fn view(&self) {
        self.all.view(&self.id);
    }

    /// Hides the block in every client, which makes Rex close its terminals. The block
    /// is notified a moment later, so wait for its reaction before showing it again.
    pub fn hide(&self) {
        let mut known = self.all.known();
        for view in known.blocks.get_mut(&self.id).unwrap().views.drain(..) {
            view.screen.lock().unwrap().stalled = false;
            let _ = view.socket.shutdown(Shutdown::Both);
        }
    }

    /// Closes the pane as a user would. Rex keeps the block and its terminal alive for
    /// a few minutes, and only blocks that use [`Spec::closing`](crate::Spec::closing)
    /// are notified.
    pub fn close(&self) {
        self.all.known().placed.remove(&self.id);
        self.all.tell_placed();
    }

    /// Undoes the close, like "Undo Close" in Rex.
    pub fn undo_close(&self) {
        self.all.known().placed.insert(self.id.clone());
        self.all.tell_placed();
    }

    pub fn resize(&self, columns: u16, rows: u16) {
        let room = {
            let known = self.all.known();
            Room {
                columns,
                rows,
                ..known.blocks[&self.id].room
            }
        };
        self.tell_resize(room);
    }

    /// Changes only the size of a cell, keeping the number of columns and rows.
    pub fn resize_cells(&self, cell_width: u16, cell_height: u16) {
        let room = {
            let known = self.all.known();
            Room {
                cell_width,
                cell_height,
                ..known.blocks[&self.id].room
            }
        };
        self.tell_resize(room);
    }

    fn tell_resize(&self, room: Room) {
        let mut known = self.all.known();
        let about = known.blocks.get_mut(&self.id).unwrap();
        about.room = room;
        let sides = [room.columns, room.rows, room.cell_width, room.cell_height];
        let bytes: Vec<u8> = sides
            .iter()
            .flat_map(|n| u32::from(*n).to_be_bytes())
            .collect();
        for view in &mut about.views {
            view.screen.lock().unwrap().resize(room);
            view.socket.write_all(&frame(RESIZED, &bytes)).unwrap();
        }
    }

    /// Simulates a slow client. While enabled, nothing the block draws is read.
    pub fn stall(&self, is: bool) {
        self.screen(|s| s.stalled = is);
    }

    /// The most recent view, if any.
    fn screen<T>(&self, f: impl FnOnce(&mut Screen) -> T) -> Option<T> {
        let screen = {
            let known = self.all.known();
            known.blocks[&self.id].views.last()?.screen.clone()
        };
        let mut screen = screen.lock().unwrap();
        Some(f(&mut screen))
    }

    fn send(&self, text: impl FnOnce(&Screen) -> Option<String>) {
        let mut known = self.all.known();
        let about = known.blocks.get_mut(&self.id).unwrap();
        let view = about.views.last_mut().expect("nobody looks at the block");
        let text = text(&view.screen.lock().unwrap());
        if let Some(text) = text {
            view.socket
                .write_all(&frame(TYPED, text.as_bytes()))
                .unwrap();
        }
    }
}

fn frame(kind: u8, bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    out.extend((bytes.len() as u32).to_be_bytes());
    out.extend(bytes);
    out
}

/// Encodes a key as a terminal would. With `all`, every key is an escape sequence
/// that states whether it was pressed (1) or released (3).
fn encode(name: &str, all: bool, action: u8) -> String {
    let (mut mods, mut key) = (0, name);
    for (bit, prefix) in [(1, "shift+"), (2, "alt+"), (4, "ctrl+"), (1, "shift+")] {
        if let Some(rest) = key.strip_prefix(prefix).filter(|r| !r.is_empty()) {
            mods |= bit;
            key = rest;
        }
    }
    let tail = |mods: u32| match (all, mods) {
        (true, _) => format!("{}:{action}", mods + 1),
        (false, _) => (mods + 1).to_string(),
    };
    let plain = !all && mods == 0;
    let letter = |c: char| match plain {
        true => format!("\x1b[{c}"),
        false => format!("\x1b[1;{}{c}", tail(mods)),
    };
    let number = |n: u32| match plain {
        true => format!("\x1b[{n}~"),
        false => format!("\x1b[{n};{}~", tail(mods)),
    };
    let code = |c: char, short: &str| match plain {
        true => short.to_owned(),
        false => format!("\x1b[{};{}u", u32::from(c), tail(mods)),
    };
    match key {
        "arrow_up" => letter('A'),
        "arrow_down" => letter('B'),
        "arrow_right" => letter('C'),
        "arrow_left" => letter('D'),
        "home" => letter('H'),
        "end" => letter('F'),
        "insert" => number(2),
        "delete" => number(3),
        "page_up" => number(5),
        "page_down" => number(6),
        "enter" => code('\r', "\r"),
        "tab" => code('\t', "\t"),
        "backspace" => code('\x7f', "\x7f"),
        "escape" => code('\x1b', "\x1b[27u"),
        "space" => code(' ', " "),
        _ => {
            let mut chars = key.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                panic!("there is no key {name:?}");
            };
            code(c, key)
        }
    }
}

/// A minimal terminal that supports the features this library uses.
struct Screen {
    room: Room,
    /// Empty in the cell after a wide character.
    cells: Vec<String>,
    column: usize,
    row: usize,
    rest: Vec<u8>,
    drawings: u64,
    releases: bool,
    mouse: bool,
    movement: bool,
    stalled: bool,
    picture: Option<Coded>,
    coming: Option<Coming>,
    images: BTreeMap<u32, Coded>,
    placements: BTreeMap<(u32, u32), Placed>,
    commands: Vec<GraphicsCommand>,
    clears: u64,
}

/// An image as received. It is only decoded when a test asks for it.
#[derive(Clone, Default)]
struct Coded {
    id: u32,
    area: Rect,
    width: u32,
    height: u32,
    data: String,
}

struct Coming {
    kind: ComingKind,
    id: u32,
    area: Rect,
    width: u32,
    height: u32,
    data: String,
}

#[derive(Clone, Copy, PartialEq)]
enum ComingKind {
    Picture,
    Image,
}

#[derive(Clone, Copy)]
struct Placed {
    area: Rect,
    z: i32,
}

impl Screen {
    fn new(room: Room) -> Self {
        let mut screen = Self {
            room,
            cells: Vec::new(),
            column: 0,
            row: 0,
            rest: Vec::new(),
            drawings: 0,
            releases: false,
            mouse: false,
            movement: false,
            stalled: false,
            picture: None,
            coming: None,
            images: BTreeMap::new(),
            placements: BTreeMap::new(),
            commands: Vec::new(),
            clears: 0,
        };
        screen.resize(room);
        screen
    }

    fn resize(&mut self, room: Room) {
        self.room = room;
        self.clear();
    }

    fn clear(&mut self) {
        let count = usize::from(self.room.columns) * usize::from(self.room.rows);
        self.cells = vec![" ".into(); count];
    }

    fn clear_screen(&mut self) {
        self.clear();
        self.picture = None;
        self.images.clear();
        self.placements.clear();
    }

    fn text(&mut self) -> String {
        let rows = self.cells.chunks(usize::from(self.room.columns).max(1));
        let rows: Vec<_> = rows.map(|r| r.concat().trim_end().to_owned()).collect();
        rows.join("\n")
    }

    fn picture(&mut self) -> Option<Picture> {
        let coded = self.picture.as_ref()?;
        let data = from_base64url(&coded.data).expect("a picture in base64");
        let rgb = decompress_to_vec_zlib(&data).expect("a compressed picture");
        Some(Picture::from_rgb(
            coded.area,
            coded.width,
            coded.height,
            Arc::new(rgb),
        ))
    }

    fn graphics(&mut self) -> Option<SeenGraphics> {
        if self.images.is_empty() && self.placements.is_empty() {
            return None;
        }
        let images = self
            .images
            .values()
            .map(|coded| {
                let data = from_base64url(&coded.data).expect("an image in base64");
                let rgba = decompress_to_vec_zlib(&data).expect("a compressed image");
                let len = coded.width as usize * coded.height as usize * 4;
                assert_eq!(rgba.len(), len, "the image has the wrong byte count");
                SeenImage {
                    id: coded.id,
                    width: coded.width,
                    height: coded.height,
                    rgba: Arc::new(rgba),
                }
            })
            .collect();
        let placements = self
            .placements
            .iter()
            .map(|(&(image, placement), placed)| SeenPlacement {
                image,
                placement,
                area: placed.area,
                z: placed.z,
            })
            .collect();
        Some(SeenGraphics { images, placements })
    }

    /// The terminal's replies to queries.
    fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.rest.extend_from_slice(bytes);
        let all = std::mem::take(&mut self.rest);
        let mut b = &all[..];
        let mut answer = Vec::new();
        while let Some(used) = self.next(b, &mut answer) {
            b = &b[used..];
        }
        self.rest = b.to_vec();
        answer
    }

    /// The length of the first token, or `None` if it is incomplete.
    fn next(&mut self, b: &[u8], answer: &mut Vec<u8>) -> Option<usize> {
        match b {
            [] | [0x1b] => None,
            [0x1b, b'[', rest @ ..] => {
                let end = rest.iter().position(|c| (0x40..=0x7e).contains(c))?;
                self.sequence(&String::from_utf8_lossy(&rest[..end]), rest[end]);
                Some(end + 3)
            }
            [0x1b, b'_', ..] => {
                let end = b.windows(2).position(|w| w == b"\x1b\\")?;
                let text = String::from_utf8_lossy(&b[3..end]);
                answer.extend(self.graphics_command(&text));
                Some(end + 2)
            }
            _ => {
                let end = b.iter().position(|c| *c == 0x1b).unwrap_or(b.len());
                let text = match std::str::from_utf8(&b[..end]) {
                    Ok(text) => text,
                    Err(e) if e.valid_up_to() > 0 => {
                        std::str::from_utf8(&b[..e.valid_up_to()]).unwrap_or_default()
                    }
                    Err(e) if e.error_len().is_none() && end == b.len() => return None,
                    Err(e) => panic!("the block drew what is not text: {e}"),
                };
                self.print(text);
                Some(text.len())
            }
        }
    }

    fn print(&mut self, text: &str) {
        let columns = usize::from(self.room.columns);
        for c in text.chars() {
            let c = c.to_string();
            let width = Span::raw(c.as_str()).width();
            // Lines do not wrap; anything past the edge is cut off.
            if self.row < usize::from(self.room.rows) && self.column + width <= columns {
                let at = self.row * columns + self.column;
                if width == 0 {
                    if self.column > 0 {
                        self.cells[at - 1].push_str(&c);
                    }
                    continue;
                }
                self.cells[at] = c;
                for behind in &mut self.cells[at + 1..at + width] {
                    behind.clear();
                }
            }
            self.column += width;
        }
    }

    fn sequence(&mut self, params: &str, last: u8) {
        match (params, last) {
            (_, b'H') => {
                let mut numbers = params.split(';').map(|n| n.parse().unwrap_or(1));
                let mut number = || numbers.next().unwrap_or(1usize).max(1) - 1;
                (self.row, self.column) = (number(), number());
            }
            ("2", b'J') => {
                self.clears += 1;
                self.clear_screen();
            }
            ("=11;1", b'u') => self.releases = true,
            (_, b'h') if params.contains("1000") => self.mouse = true,
            (_, b'h') if params.contains("1003") => {
                (self.mouse, self.movement) = (true, true);
            }
            ("?2026", b'l') => self.drawings += 1,
            _ => {}
        }
    }

    /// Returns the terminal's replies to a Kitty graphics command.
    fn graphics_command(&mut self, text: &str) -> Vec<u8> {
        let (keys, data) = text.split_once(';').unwrap_or((text, ""));
        self.commands.push(GraphicsCommand {
            keys: keys.to_owned(),
            payload: data.len(),
        });
        let get = |name: &str| {
            keys.split(',')
                .filter_map(|k| k.split_once('='))
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v)
        };
        let number = |name: &str| {
            get(name)
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0)
        };
        let signed = |name: &str| {
            get(name)
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(0)
        };
        let more = number("m");
        match get("a") {
            Some("d") => self.delete(keys),
            Some("T") => {
                let area = Rect::new(
                    self.column as u16,
                    self.row as u16,
                    number("c") as u16,
                    number("r") as u16,
                );
                self.coming = Some(Coming {
                    kind: ComingKind::Picture,
                    id: number("i"),
                    area,
                    width: number("s"),
                    height: number("v"),
                    data: String::new(),
                });
                self.advance_coming(data, more);
            }
            Some("t") => {
                self.coming = Some(Coming {
                    kind: ComingKind::Image,
                    id: number("i"),
                    area: Rect::ZERO,
                    width: number("s"),
                    height: number("v"),
                    data: String::new(),
                });
                self.advance_coming(data, more);
            }
            Some("p") => {
                let image = number("i");
                let placement = number("p");
                let area = Rect::new(
                    self.column as u16,
                    self.row as u16,
                    number("c") as u16,
                    number("r") as u16,
                );
                let z = signed("z");
                if self.images.contains_key(&image) && !area.is_empty() {
                    self.placements.insert((image, placement), Placed { area, z });
                }
            }
            Some(_) => {}
            None => {
                if self.coming.is_some() {
                    self.advance_coming(data, more);
                }
            }
        }
        if get("a") == Some("T") && get("q") == Some("0") {
            return format!("\x1b_Gi={};OK\x1b\\", number("i")).into_bytes();
        }
        Vec::new()
    }

    fn advance_coming(&mut self, data: &str, more: u32) {
        if let Some(coming) = &mut self.coming {
            coming.data.push_str(data);
        }
        if more == 0
            && let Some(coming) = self.coming.take()
        {
            let id = coming.id;
            let coded = Coded {
                id,
                area: coming.area,
                width: coming.width,
                height: coming.height,
                data: coming.data,
            };
            match coming.kind {
                ComingKind::Picture => self.picture = Some(coded),
                ComingKind::Image => {
                    self.placements.retain(|(image, _), _| *image != id);
                    self.images.insert(id, coded);
                }
            }
        }
    }

    fn delete(&mut self, keys: &str) {
        let get = |name: &str| {
            keys.split(',')
                .filter_map(|k| k.split_once('='))
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v)
        };
        let number = |name: &str| get(name).and_then(|v| v.parse::<u32>().ok());
        let d = get("d").unwrap_or("a");
        let image = number("i");
        let placement = number("p");
        match d {
            "a" | "A" => {
                self.placements.clear();
                self.picture = None;
                if d == "A" {
                    self.images.clear();
                }
            }
            "i" | "I" => {
                let Some(image) = image else {
                    return;
                };
                if let Some(placement) = placement {
                    self.placements.remove(&(image, placement));
                    if d == "I" && !self.placements.keys().any(|(id, _)| *id == image) {
                        self.images.remove(&image);
                    }
                    if placement == 1 && self.picture.as_ref().is_some_and(|p| p.id == image) {
                        self.picture = None;
                    }
                } else {
                    self.placements.retain(|(id, _), _| *id != image);
                    if self.picture.as_ref().is_some_and(|p| p.id == image) {
                        self.picture = None;
                    }
                    if d == "I" {
                        self.images.remove(&image);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Input;
    use crate::{
        Block, Click, Cx, Error, Event, GraphicImage, Graphics, Method, Placement, Plugin, Spec,
    };
    use ratatui::buffer::Buffer;
    use ratatui::style::Style;

    #[test]
    fn keys_arrive_as_they_were_named() {
        let through = |name: &str, all, action| {
            let events = Input::default().feed(encode(name, all, action).as_bytes());
            let [Event::Key(key)] = &events[..] else {
                panic!("{name}: {events:?}");
            };
            (key.name(), key.action.clone())
        };
        for name in ["a", "+", "å", "arrow_up", "page_down", "enter", "escape"] {
            for all in [false, true] {
                assert_eq!(through(name, all, 1), (name.into(), "press".into()));
            }
            assert_eq!(through(name, true, 3), (name.into(), "release".into()));
        }
        assert_eq!(through("shift+tab", false, 1).0, "shift+tab");
        assert_eq!(through("ctrl+c", false, 1).0, "ctrl+key_c");
        assert_eq!(through("ctrl+arrow_left", true, 1).0, "ctrl+arrow_left");
    }

    #[test]
    fn a_screen_shows_what_was_written() {
        let mut screen = Screen::new(Room {
            columns: 6,
            rows: 2,
            ..ROOM
        });
        // Sent in two parts that split a character.
        let bytes = "\x1b[1;1Hab日c\x1b[0;1mdefg\x1b[2;3Hæ".as_bytes();
        let cut = bytes.len() - 1;
        assert!(screen.feed(&bytes[..cut]).is_empty());
        screen.feed(&bytes[cut..]);
        assert_eq!(screen.text(), "ab日cd\n  æ");
        screen.feed(b"\x1b[2J");
        assert_eq!(screen.text(), "\n");

        let mut screen = Screen::new(ROOM);
        let picture = Picture::new(Rect::new(0, 0, 1, 1), 4, 4);
        screen.feed(picture.escape_with_id(77, false).unwrap().as_bytes());
        assert!(screen.picture().is_some());
        screen.feed(b"\x1b[2J");
        assert_eq!(screen.picture(), None, "2J must clear the picture");
    }

    #[test]
    fn a_picture_comes_through_whole() {
        let mut screen = Screen::new(ROOM);
        let mut picture = Picture::new(Rect::new(3, 2, 10, 5), 60, 50);
        picture.set(59, 49, [1, 2, 255]);
        let answer = screen.feed(picture.escape_with_id(1, true).unwrap().as_bytes());
        assert!(answer.starts_with(b"\x1b_G"));
        assert_eq!(screen.picture(), Some(picture.clone()));
        screen.feed(crate::picture::REMOVE.as_bytes());
        assert_eq!(screen.picture(), None);

        // A picture with a freshly allocated id is deleted by that id.
        let id = crate::picture::next_image_id();
        let escape = picture.escape_with_id(id, false).unwrap();
        screen.feed(escape.as_bytes());
        assert_eq!(screen.picture(), Some(picture.clone()));
        screen.feed(crate::picture::remove_for_id(id + 1).as_bytes());
        assert_eq!(screen.picture(), Some(picture));
        screen.feed(crate::picture::remove_for_id(id).as_bytes());
        assert_eq!(screen.picture(), None);
    }

    struct Art {
        room: Room,
        resizes: u32,
        woke: u32,
        version: u64,
        show: bool,
        picture: bool,
        rgba: Arc<Vec<u8>>,
        pos: (u16, u16),
        log: Vec<String>,
    }

    impl Art {
        const INITIAL: [u8; 8] = [255, 0, 0, 200, 0, 255, 0, 100];
        const BUMPED: [u8; 8] = [10, 20, 30, 255, 40, 50, 60, 128];
    }

    impl Block for Art {
        type Options = Value;
        type State = Value;

        fn spec() -> Spec {
            Spec::new("test.art", "Art", "For graphics tests.")
                .mouse()
                .event("resized", json!({}))
                .method(Method::new("bump", ""))
                .method(Method::new("hide", ""))
                .method(Method::new("reveal", ""))
        }

        fn new(options: Value, _: Option<Value>, _: &mut Cx<'_>) -> Result<Self, Error> {
            Ok(Self {
                room: ROOM,
                resizes: 0,
                woke: 0,
                version: 0,
                show: true,
                picture: options["picture"] == true,
                rgba: Arc::new(Self::INITIAL.to_vec()),
                pos: (1, 2),
                log: Vec::new(),
            })
        }

        fn state(&self) -> Value {
            Value::Null
        }

        fn draw(&self, buffer: &mut Buffer) {
            buffer.set_string(
                0,
                0,
                format!(
                    "art {}x{} cell {}x{} resizes {} woke {}",
                    self.room.columns,
                    self.room.rows,
                    self.room.cell_width,
                    self.room.cell_height,
                    self.resizes,
                    self.woke
                ),
                Style::new(),
            );
            for (i, line) in self.log.iter().rev().take(4).enumerate() {
                let y = i as u16 + 1;
                if y < buffer.area.height {
                    buffer.set_string(0, y, line, Style::new());
                }
            }
        }

        fn picture(&self, _room: Room) -> Option<Picture> {
            self.picture.then(|| {
                Picture::from_rgb(Rect::new(0, 0, 1, 1), 1, 1, Arc::new(vec![7, 8, 9]))
            })
        }

        fn graphics(&self, _room: Room) -> Option<Graphics> {
            if !self.show {
                return None;
            }
            Some(Graphics {
                images: vec![GraphicImage {
                    id: 7,
                    version: self.version,
                    width: 2,
                    height: 1,
                    rgba: self.rgba.clone(),
                }],
                placements: vec![
                    Placement {
                        image: 7,
                        placement: 1,
                        area: Rect::new(self.pos.0, self.pos.1, 2, 1),
                        z: -1,
                    },
                    Placement {
                        image: 7,
                        placement: 2,
                        area: Rect::new(20, 5, 2, 1),
                        z: 2,
                    },
                ],
            })
        }

        fn resized(&mut self, room: Room, cx: &mut Cx<'_>) {
            self.room = room;
            self.resizes += 1;
            cx.emit(
                "resized",
                json!({
                    "columns": room.columns,
                    "rows": room.rows,
                    "cell_width": room.cell_width,
                    "cell_height": room.cell_height,
                    "count": self.resizes,
                }),
            );
            cx.wake_in(Duration::ZERO);
        }

        fn call(&mut self, method: &str, _: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
            match method {
                "bump" => {
                    self.version += 1;
                    self.rgba = Arc::new(Self::BUMPED.to_vec());
                }
                "hide" => self.show = false,
                "reveal" => self.show = true,
                _ => return Err(Error::method_not_found(method)),
            }
            cx.redraw();
            Ok(json!({}))
        }

        fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
            let Event::Mouse(m) = event else {
                return;
            };
            self.log
                .push(format!("{:?} {},{}", m.what, m.column, m.row));
            if self.show && matches!(m.what, Click::WheelDown) {
                self.pos.0 = self.pos.0.saturating_add(1);
            }
            if self.log.len() > 16 {
                let extra = self.log.len() - 16;
                self.log.drain(..extra);
            }
            cx.redraw();
        }

        fn wake(&mut self, cx: &mut Cx<'_>) {
            self.woke += 1;
            cx.redraw();
        }
    }

    fn art() -> (Rex, Pane) {
        let rex = Rex::start(Plugin::new().block::<Art>());
        let pane = rex.open("test.art", json!({}));
        (rex, pane)
    }

    fn wait_graphics(pane: &Pane) -> SeenGraphics {
        pane.wait(|p| p.graphics().is_some());
        pane.graphics().unwrap()
    }

    #[test]
    fn graphics_placements_are_parsed_with_alpha_and_z() {
        let (_rex, pane) = art();
        let seen = wait_graphics(&pane);
        assert_eq!(seen.images.len(), 1);
        let image = &seen.images[0];
        assert_ne!(image.id, 0);
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(&image.rgba[..], &Art::INITIAL);
        assert_eq!(seen.placements.len(), 2);
        let first = &seen.placements[0];
        let second = &seen.placements[1];
        assert_eq!(first.image, image.id);
        assert_eq!(second.image, image.id);
        assert_ne!(first.placement, 0);
        assert_ne!(second.placement, 0);
        assert_ne!(first.placement, second.placement);
        assert_eq!(first.area, Rect::new(1, 2, 2, 1));
        assert_eq!(first.z, -1);
        assert_eq!(second.area, Rect::new(20, 5, 2, 1));
        assert_eq!(second.z, 2);
    }

    #[test]
    fn moving_a_placement_sends_a_p_without_re_uploading() {
        let (_rex, pane) = art();
        let before_graphics = wait_graphics(&pane);
        let image = before_graphics.images[0].id;
        let moved = before_graphics
            .placements
            .iter()
            .find(|p| p.area == Rect::new(1, 2, 2, 1))
            .unwrap()
            .placement;
        let before_commands = pane.graphics_commands().len();
        pane.scroll(1, 3, 2);
        pane.wait(|p| {
            p.graphics().is_some_and(|g| {
                g.placements
                    .iter()
                    .any(|p| p.area == Rect::new(2, 2, 2, 1) && p.placement == moved)
            })
        });
        let seen = pane.graphics().unwrap();
        assert_eq!(seen.images.len(), 1);
        assert_eq!(seen.images[0].id, image);
        assert_eq!(seen.placements.len(), 2);
        let after = pane.graphics_commands();
        let new = &after[before_commands..];
        assert!(!new.is_empty());
        assert!(
            new.iter().all(|c| !c.keys.starts_with("a=t,")),
            "re-uploaded: {new:?}"
        );
        assert!(new.iter().any(|c| {
            c.keys
                == format!("a=p,i={image},p={moved},c=2,r=1,z=-1,C=1,q=1")
        }));
    }

    #[test]
    fn changing_an_image_uploads_new_id_places_then_deletes_old() {
        let (_rex, pane) = art();
        let old = wait_graphics(&pane);
        let old_image = old.images[0].id;
        let old_placements: Vec<_> = old.placements.iter().map(|p| p.placement).collect();
        let before = pane.graphics_commands().len();
        pane.call("bump", json!({})).unwrap();
        pane.wait(|p| {
            p.graphics().is_some_and(|g| {
                g.images.len() == 1 && g.images[0].rgba[..] == Art::BUMPED
            })
        });
        let now = pane.graphics().unwrap();
        let new_image = now.images[0].id;
        assert_ne!(new_image, old_image);
        assert_eq!(now.images.len(), 1);
        assert_eq!(&now.images[0].rgba[..], &Art::BUMPED);
        assert_eq!((now.images[0].width, now.images[0].height), (2, 1));
        assert_eq!(now.placements.len(), 2);
        // Placement ids stay stable for the new image.
        let new_placements: Vec<_> = now.placements.iter().map(|p| p.placement).collect();
        assert_eq!(new_placements, old_placements);
        for placement in &now.placements {
            assert_eq!(placement.image, new_image);
        }
        let commands = pane.graphics_commands();
        let new = &commands[before..];
        let upload = new
            .iter()
            .position(|c| c.keys.starts_with("a=t,") && c.keys.contains(&format!("i={new_image}")))
            .expect("new image upload");
        let places: Vec<_> = new
            .iter()
            .enumerate()
            .filter(|(_, c)| c.keys.starts_with("a=p,") && c.keys.contains(&format!("i={new_image}")))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(places.len(), 2);
        let delete = new
            .iter()
            .position(|c| c.keys == format!("a=d,d=I,i={old_image},q=1"))
            .expect("old image deletion");
        assert!(upload < places[0], "{new:?}");
        assert!(places.iter().all(|&i| i < delete), "{new:?}");
    }

    #[test]
    fn removing_graphics_deletes_placements_and_images_then_resends_when_shown() {
        let (_rex, pane) = art();
        let old = wait_graphics(&pane);
        let image = old.images[0].id;
        let placements: Vec<_> = old.placements.iter().map(|p| p.placement).collect();
        let before = pane.graphics_commands().len();
        pane.call("hide", json!({})).unwrap();
        pane.wait(|p| p.graphics().is_none());
        let commands = pane.graphics_commands();
        let new = &commands[before..];
        let deletes: Vec<_> = placements
            .iter()
            .map(|p| format!("a=d,d=i,i={image},p={p},q=1"))
            .collect();
        assert_eq!(new.len(), 3);
        assert_eq!(new[0].keys, deletes[0]);
        assert_eq!(new[1].keys, deletes[1]);
        assert_eq!(new[2].keys, format!("a=d,d=I,i={image},q=1"));

        let before = pane.graphics_commands().len();
        pane.call("reveal", json!({})).unwrap();
        pane.wait(|p| p.graphics().is_some());
        let again = pane.graphics().unwrap();
        let new_image = again.images[0].id;
        assert_ne!(new_image, image);
        let commands = pane.graphics_commands();
        let new = &commands[before..];
        assert!(new.iter().any(|c| c.keys.starts_with("a=t,")));
        assert!(new.iter().any(|c| c.keys.starts_with("a=p,")));
    }

    #[test]
    fn resizing_deletes_old_graphics_clears_and_resends() {
        let (_rex, pane) = art();
        let old = wait_graphics(&pane);
        let old_image = old.images[0].id;

        // Width-only resize.
        let before = pane.graphics_commands().len();
        let clears = pane.clears();
        pane.resize(40, 24);
        pane.wait(|p| {
            p.text().contains("art 40x24")
                && p.graphics().is_some_and(|g| {
                    g.images.len() == 1 && g.images[0].id != old_image
                })
        });
        assert!(pane.clears() > clears);
        let commands = pane.graphics_commands();
        let new = &commands[before..];
        let old_delete = new
            .iter()
            .position(|c| c.keys == format!("a=d,d=I,i={old_image},q=1"))
            .expect("old image deleted");
        let upload = new
            .iter()
            .position(|c| c.keys.starts_with("a=t,"))
            .expect("new image uploaded");
        assert!(old_delete < upload, "{new:?}");
        assert!(
            new[..old_delete]
                .iter()
                .any(|c| c.keys.starts_with(&format!("a=d,d=i,i={old_image},"))),
            "{new:?}"
        );
        let first = pane.graphics().unwrap();
        let first_image = first.images[0].id;
        assert_ne!(first_image, old_image);

        // Cell-size-only resize.
        let before = pane.graphics_commands().len();
        let clears = pane.clears();
        pane.resize_cells(10, 20);
        pane.wait(|p| {
            p.text().contains("cell 10x20")
                && p.graphics().is_some_and(|g| {
                    g.images.len() == 1 && g.images[0].id != first_image
                })
        });
        assert!(pane.clears() > clears);
        pane.wait(|p| {
            p.events().iter().any(|(name, payload)| {
                name == "resized"
                    && payload["cell_width"] == 10
                    && payload["cell_height"] == 20
            })
        });
        let commands = pane.graphics_commands();
        let new = &commands[before..];
        let old_delete = new
            .iter()
            .position(|c| c.keys == format!("a=d,d=I,i={first_image},q=1"))
            .expect("old image deleted");
        let upload = new
            .iter()
            .position(|c| c.keys.starts_with("a=t,"))
            .expect("new image uploaded");
        assert!(old_delete < upload, "{new:?}");
        assert!(new.iter().any(|c| c.keys.starts_with("a=d,d=i,")));
        let second_image = pane.graphics().unwrap().images[0].id;
        assert_ne!(second_image, first_image);

        // Row change too.
        let before = pane.graphics_commands().len();
        let clears = pane.clears();
        pane.resize(42, 8);
        pane.wait(|p| {
            p.text().contains("art 42x8 cell 10x20")
                && p.graphics().is_some_and(|g| {
                    g.images.len() == 1 && g.images[0].id != second_image
                })
        });
        assert!(pane.clears() > clears);
        let commands = pane.graphics_commands();
        let new = &commands[before..];
        assert!(new.iter().any(|c| c.keys == format!("a=d,d=I,i={second_image},q=1")));
        assert!(new.iter().any(|c| c.keys.starts_with("a=t,")));
    }

    #[test]
    fn resized_hook_fires_on_open_and_view_and_can_wake() {
        let (_rex, pane) = art();
        pane.wait(|p| {
            p.events().iter().any(|(name, payload)| {
                name == "resized"
                    && payload["columns"] == 80
                    && payload["rows"] == 24
                    && payload["cell_width"] == 8
                    && payload["cell_height"] == 16
                    && payload["count"] == 1
            })
        });
        pane.wait_for("resizes 1");
        pane.wait_for("woke 1");
        pane.view();
        pane.wait(|p| {
            p.events()
                .iter()
                .filter(|(name, _)| name == "resized")
                .count()
                == 2
        });
        pane.wait_for("resizes 2");
    }

    #[test]
    fn clicks_and_scrolls_still_report_cell_coordinates() {
        let (_rex, pane) = art();
        wait_graphics(&pane);
        pane.click(4, 3);
        pane.wait_for("Left 4,3");
        pane.wait_for("Release 4,3");
        pane.scroll(1, 5, 6);
        pane.wait_for("WheelDown 5,6");
        // The scroll moved the placement, and clicks are still cell based.
        pane.wait(|p| {
            p.graphics().is_some_and(|g| {
                g.placements
                    .iter()
                    .any(|p| p.area == Rect::new(2, 2, 2, 1))
            })
        });
    }

    struct Big;

    fn noise_rgba() -> Vec<u8> {
        let mut noise = 1u32;
        let mut rgba = vec![0u8; 64 * 64 * 4];
        rgba.fill_with(|| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        });
        rgba
    }

    impl Block for Big {
        type Options = Value;
        type State = Value;

        fn spec() -> Spec {
            Spec::new("test.big", "Big", "A big graphic.")
        }
        fn new(_: Value, _: Option<Value>, _: &mut Cx<'_>) -> Result<Self, Error> {
            Ok(Self)
        }
        fn state(&self) -> Value {
            Value::Null
        }
        fn draw(&self, buffer: &mut Buffer) {
            buffer.set_string(0, 0, "big", Style::new());
        }
        fn graphics(&self, _: Room) -> Option<Graphics> {
            Some(Graphics {
                images: vec![GraphicImage {
                    id: 3,
                    version: 1,
                    width: 64,
                    height: 64,
                    rgba: Arc::new(noise_rgba()),
                }],
                placements: vec![Placement {
                    image: 3,
                    placement: 9,
                    area: Rect::new(0, 1, 8, 8),
                    z: -1,
                }],
            })
        }
    }

    #[test]
    fn graphics_chunks_continue_with_only_m_and_q() {
        let rex = Rex::start(Plugin::new().block::<Big>());
        let pane = rex.open("test.big", json!({}));
        pane.wait(|p| p.graphics().is_some());
        let seen = pane.graphics().unwrap();
        assert_eq!(seen.images.len(), 1);
        let image = &seen.images[0];
        assert_eq!((image.width, image.height), (64, 64));
        assert_eq!(&image.rgba[..], &noise_rgba()[..]);
        assert_eq!(seen.placements.len(), 1);
        assert_eq!(seen.placements[0].image, image.id);
        assert_eq!(seen.placements[0].area, Rect::new(0, 1, 8, 8));
        assert_eq!(seen.placements[0].z, -1);

        let commands = pane.graphics_commands();
        let first = commands
            .iter()
            .position(|c| c.keys.starts_with("a=t,"))
            .expect("upload header");
        let placement = commands
            .iter()
            .position(|c| c.keys.starts_with("a=p,"))
            .expect("placement");
        assert!(first < placement);
        let keys: Vec<_> = commands[first]
            .keys
            .split(',')
            .filter_map(|k| k.split_once('='))
            .collect();
        assert!(keys.contains(&("a", "t")));
        assert!(keys.contains(&("f", "32")));
        assert!(keys.contains(&("o", "z")));
        assert!(keys.contains(&("q", "1")));
        assert!(keys.contains(&("m", "1")));
        assert!(commands[first].payload <= 4096);
        let mut chunks = 0;
        for (i, command) in commands[first..placement].iter().enumerate() {
            assert!(command.payload <= 4096, "{command:?}");
            if i == 0 {
                continue;
            }
            chunks += 1;
            let meta: Vec<_> = command
                .keys
                .split(',')
                .filter_map(|k| k.split_once('='))
                .collect();
            assert_eq!(meta.len(), 2, "{}", command.keys);
            assert_eq!(meta[0].0, "m");
            assert_eq!(meta[1], ("q", "1"));
            let last = &commands[placement - 1];
            if command.keys.contains("m=0") {
                assert!(std::ptr::eq(command, last));
            } else {
                assert!(command.keys.contains("m=1"));
                assert_eq!(command.payload % 4, 0);
            }
        }
        assert!(chunks > 1, "expected multiple chunks: {commands:?}");
        let last_header: Vec<_> = commands[placement - 1]
            .keys
            .split(',')
            .filter_map(|k| k.split_once('='))
            .collect();
        assert_eq!(last_header, [("m", "0"), ("q", "1")]);
        assert_eq!(
            commands[placement].keys,
            format!(
                "a=p,i={},p={},c=8,r=8,z=-1,C=1,q=1",
                image.id, seen.placements[0].placement
            )
        );
        assert!(
            commands[..placement]
                .iter()
                .all(|c| !c.keys.contains("a=T"))
        );
    }

    #[test]
    fn pictures_and_graphics_are_tracked_independently() {
        let rex = Rex::start(Plugin::new().block::<Art>());
        let pane = rex.open("test.art", json!({"picture": true}));
        pane.wait(|p| p.picture().is_some() && p.graphics().is_some());
        assert_eq!(pane.picture().unwrap().rgb[..], [7, 8, 9]);
        pane.call("hide", json!({})).unwrap();
        pane.wait(|p| p.graphics().is_none());
        assert!(pane.picture().is_some());
        pane.call("reveal", json!({})).unwrap();
        pane.wait(|p| p.graphics().is_some());
        assert!(pane.picture().is_some());
    }

    struct Screens;

    impl Block for Screens {
        type Options = Value;
        type State = Value;

        fn spec() -> Spec {
            Spec::new("test.screens", "Screens", "Uses draw_screen for text.")
        }
        fn new(_: Value, _: Option<Value>, _: &mut Cx<'_>) -> Result<Self, Error> {
            Ok(Self)
        }
        fn state(&self) -> Value {
            Value::Null
        }
        fn draw(&self, buffer: &mut Buffer) {
            buffer.set_string(0, 0, "terminal", Style::new());
        }
        fn draw_screen(&self, buffer: &mut Buffer) {
            buffer.set_string(0, 0, "screen-rpc", Style::new());
        }
    }

    #[test]
    fn screen_method_uses_draw_screen() {
        let rex = Rex::start(Plugin::new().block::<Screens>());
        let pane = rex.open("test.screens", json!({}));
        pane.wait_for("terminal");
        let reply = pane
            .call("screen", json!({"columns": 20, "rows": 1}))
            .unwrap();
        let lines: Vec<String> = serde_json::from_value(reply["lines"].clone()).unwrap();
        assert!(lines[0].contains("screen-rpc"), "{lines:?}");
        assert!(pane.text().contains("terminal"));
    }
}
