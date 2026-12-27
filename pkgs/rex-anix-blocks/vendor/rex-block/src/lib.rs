//! Build custom blocks for the Rex terminal in Rust.
//!
//! A program that uses this crate is a Rex block plugin. The server starts it, asks
//! which block types it provides, and sends it method calls and events. See
//! `examples/hello.rs` for a minimal block, and the README for how to run and test
//! your own.

mod block;
mod error;
mod event;
pub mod files;
mod graphic;
mod host;
mod input;
mod job;
mod log;
mod picture;
mod pipes;
mod placed;
pub mod process;
pub mod screen;
mod serve;
mod spec;
mod store;
pub mod testing;
pub mod wire;

pub use block::{Block, Cx};
pub use error::Error;
pub use event::{Click, Event, Key, Mouse, Sibling};
pub use graphic::{GraphicImage, Graphics, Placement};
pub use host::Host;
pub use job::Job;
pub use picture::{Picture, Room, next_image_id};
pub use serve::{INFO_FD, Plugin};
pub use spec::{Method, Spec};
pub use store::Store;

pub use ratatui;
pub use serde_json;
