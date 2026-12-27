use std::time::Duration;

use ratatui::buffer::Buffer;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Error, Event, Graphics, Picture, Room, Spec, log};

/// A block type. Each value is one open block.
///
/// The library calls a program's blocks one at a time, so a slow call delays all
/// of them. Do long-running work in a thread and pick up the result in `wake`.
pub trait Block: Sized + 'static {
    /// Options passed in when a block is created. Add
    /// `#[serde(deny_unknown_fields)]`, because Rex 1.0.1 does not validate options
    /// against the schema.
    type Options: DeserializeOwned;

    /// State that is saved across restarts of the program or the server.
    type State: Serialize + DeserializeOwned;

    fn spec() -> Spec;

    /// Creates a block, or restores an earlier one if `saved` is set.
    fn new(
        options: Self::Options,
        saved: Option<Self::State>,
        cx: &mut Cx<'_>,
    ) -> Result<Self, Error>;

    fn state(&self) -> Self::State;

    fn draw(&self, buffer: &mut Buffer);

    /// The same drawing for a terminal at a known room, used by the terminal
    /// stream so blocks can match the room given to [`Block::picture`].
    fn draw_room(&self, buffer: &mut Buffer, _room: Room) {
        self.draw(buffer);
    }

    /// The same drawing for the `screen` method, which asks for text. Blocks
    /// that show pixels to the user can return text here while [`Block::draw`]
    /// leaves room for an image.
    fn draw_screen(&self, buffer: &mut Buffer) {
        self.draw(buffer);
    }

    /// Pixel graphics drawn behind the text. Requires Rex 1.1. Older servers and
    /// the `screen` method show only the output of [`Block::draw`].
    fn picture(&self, _room: Room) -> Option<Picture> {
        None
    }

    /// Multiple RGBA images and their placements, drawn behind the text. Requires
    /// Rex 1.1. The library tracks them separately from [`Block::picture`].
    fn graphics(&self, _room: Room) -> Option<Graphics> {
        None
    }

    /// Called when a terminal opens or its room changes.
    fn resized(&mut self, _room: Room, _cx: &mut Cx<'_>) {}

    fn call(&mut self, method: &str, _args: Value, _cx: &mut Cx<'_>) -> Result<Value, Error> {
        Err(Error::method_not_found(method))
    }

    fn event(&mut self, _event: Event, _cx: &mut Cx<'_>) {}

    /// Called once after the delay passed to [`Cx::wake_in`].
    fn wake(&mut self, _cx: &mut Cx<'_>) {}
}

/// Lets a block request redraws, timers and events while it handles a call.
pub struct Cx<'a> {
    pub(crate) id: &'a str,
    pub(crate) session: &'a str,
    pub(crate) asked: Asked,
}

#[derive(Default)]
pub(crate) struct Asked {
    pub redraw: bool,
    pub wake: Option<Duration>,
    pub events: Vec<(String, Value)>,
}

impl<'a> Cx<'a> {
    pub(crate) fn new(id: &'a str, session: &'a str) -> Self {
        Self {
            id,
            session,
            asked: Asked::default(),
        }
    }

    pub fn id(&self) -> &str {
        self.id
    }

    pub fn session_id(&self) -> &str {
        self.session
    }

    /// Requests a redraw. On Rex 1.0 this emits a `changed` event instead.
    pub fn redraw(&mut self) {
        self.asked.redraw = true;
    }

    /// Schedules one call to [`Block::wake`], replacing any earlier schedule.
    pub fn wake_in(&mut self, time: Duration) {
        self.asked.wake = Some(time);
    }

    /// Emits an event declared in the [`Spec`].
    pub fn emit(&mut self, name: &str, payload: Value) {
        self.asked.events.push((name.into(), payload));
    }

    /// Writes a line to the file named by `REX_BLOCK_LOG`. Rex discards a plugin's
    /// standard output and standard error.
    pub fn log(&self, message: &str) {
        log::line(&format!("{} {message}", self.id));
    }
}
