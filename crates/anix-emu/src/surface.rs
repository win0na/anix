//! Surface export bridge.
//!
//! The guest Wayland compositor exports every toplevel, popup, and subsurface
//! to the app as a surface. [`SurfaceRegistry`] is the host-side model of that
//! export: stable surface IDs map to [`SurfaceRecord`]s carrying the scene,
//! app ID, title, geometry, scale, window state, parent, and latest buffer.
//! Every mutation queues a typed [`SurfaceEvent`] for the app to apply to its
//! scenes.
//!
//! The bridge also models the side channels a real backend needs:
//!
//! - [`SurfaceRegistry::resize`] queues a [`SurfaceEvent::Configure`] with a
//!   fresh serial for the caller to send back to the guest.
//! - Input is routed to the focused surface ([`InputEvent`]) and rejected with
//!   a [`SurfaceError`] when the target is unknown or destroyed.
//! - [`SurfaceBuffer`]s are either IOSurface-like shared memory or CPU copies;
//!   replaced buffers are queued by [`SurfaceRegistry::take_released`] so the
//!   guest can recycle them.
//! - Clipboard and text-input messages ([`ClipboardEvent`],
//!   [`TextInputEvent`]) are scoped to the focused surface.
//!
//! Nothing here touches a platform API. The app layer maps events to SwiftUI
//! scenes and shared-memory identifiers to real IOSurfaces.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

/// Stable identifier of an exported guest surface.
///
/// The registry allocates IDs monotonically and never reuses one, so the app
/// can key a SwiftUI scene by the ID for the registry's lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceId(u64);

impl SurfaceId {
    /// Wraps a raw identifier, for example one the guest compositor assigned.
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw identifier.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identifier of the app scene that shows a surface.
///
/// The bridge treats it as opaque; the iOS app maps it to a SwiftUI scene.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SceneId(u64);

impl SceneId {
    /// Wraps a raw scene identifier.
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw scene identifier.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Identifier of a buffer exported by the guest compositor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BufferId(u64);

impl BufferId {
    /// Wraps a raw buffer identifier.
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw buffer identifier.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Surface geometry in host points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceGeometry {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in points.
    pub width: u32,
    /// Height in points.
    pub height: u32,
}

impl SurfaceGeometry {
    /// Creates a geometry from its position and size.
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Window state reported by foreign-toplevel metadata.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceState {
    /// The window is active.
    pub activated: bool,
    /// The window is maximized.
    pub maximized: bool,
    /// The window is fullscreen.
    pub fullscreen: bool,
    /// The window is minimized.
    pub minimized: bool,
}

/// Pixel layout of a surface buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// 32-bit BGRA, the native IOSurface layout on Apple platforms.
    Bgra8888,
    /// 32-bit RGBA.
    Rgba8888,
    /// 32-bit XRGB, a common Wayland shared-memory format.
    Xrgb8888,
}

/// A buffer the guest compositor exported for a surface.
///
/// [`SurfaceBuffer::SharedMemory`] is the IOSurface-like path: the app wraps
/// the identifier in an IOSurface and SwiftUI or Metal reads the pixels
/// without a copy. [`SurfaceBuffer::CpuCopy`] carries the pixels themselves
/// when shared memory is unavailable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceBuffer {
    /// Zero-copy shared memory identified by `id`.
    SharedMemory {
        /// Identifier the app maps to the shared allocation.
        id: BufferId,
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
        /// Bytes per row.
        stride: u32,
        /// Pixel layout.
        format: PixelFormat,
    },
    /// CPU copy of the pixels, the fallback transport.
    CpuCopy {
        /// Identifier the app maps to the copied allocation.
        id: BufferId,
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
        /// Bytes per row.
        stride: u32,
        /// Pixel layout.
        format: PixelFormat,
        /// Pixel bytes, `stride * height` long.
        pixels: Vec<u8>,
    },
}

impl SurfaceBuffer {
    /// Returns the buffer identifier.
    pub fn id(&self) -> BufferId {
        match self {
            Self::SharedMemory { id, .. } | Self::CpuCopy { id, .. } => *id,
        }
    }
}

/// Host window record for one exported guest surface.
///
/// The registry owns records; read them with [`SurfaceRegistry::record`] and
/// mutate them through the registry so the event stream stays in sync.
#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceRecord {
    /// Surface ID, the registry key.
    pub id: SurfaceId,
    /// App scene showing the surface.
    pub scene: SceneId,
    /// Wayland `app_id` (or X11 class) of the owning application.
    pub app_id: String,
    /// Window title.
    pub title: String,
    /// Geometry in host points.
    pub geometry: SurfaceGeometry,
    /// Output scale factor.
    pub scale: f64,
    /// Window state flags.
    pub state: SurfaceState,
    /// Parent for popups and subsurfaces.
    pub parent: Option<SurfaceId>,
    /// Latest buffer attached by the guest.
    pub buffer: Option<SurfaceBuffer>,
}

/// Facts known when a surface is first exported.
#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceSpec {
    /// App scene showing the surface.
    pub scene: SceneId,
    /// Wayland `app_id` (or X11 class) of the owning application.
    pub app_id: String,
    /// Initial window title.
    pub title: String,
    /// Initial geometry.
    pub geometry: SurfaceGeometry,
    /// Output scale factor.
    pub scale: f64,
    /// Parent for popups and subsurfaces.
    pub parent: Option<SurfaceId>,
}

impl Default for SurfaceSpec {
    fn default() -> Self {
        Self {
            scene: SceneId::default(),
            app_id: String::new(),
            title: String::new(),
            geometry: SurfaceGeometry::default(),
            scale: 1.0,
            parent: None,
        }
    }
}

/// The change carried by [`SurfaceEvent::Updated`].
#[derive(Clone, Debug, PartialEq)]
pub enum SurfaceUpdate {
    /// The title changed to the given value.
    Title(String),
    /// The geometry changed.
    Geometry(SurfaceGeometry),
    /// The window state flags changed.
    State(SurfaceState),
}

/// A typed change emitted by the surface bridge.
#[derive(Clone, Debug, PartialEq)]
pub enum SurfaceEvent {
    /// A surface was created with the given record.
    Created {
        /// The new record.
        record: SurfaceRecord,
    },
    /// A surface's title, geometry, or state changed.
    Updated {
        /// The changed surface.
        id: SurfaceId,
        /// What changed.
        update: SurfaceUpdate,
    },
    /// A surface was destroyed; its ID is never reused.
    Destroyed {
        /// The destroyed surface.
        id: SurfaceId,
        /// Whether the surface had focus when it was destroyed.
        was_focused: bool,
    },
    /// A surface's parent changed.
    ParentChanged {
        /// The child surface.
        id: SurfaceId,
        /// The new parent, or `None` when the surface became a toplevel.
        parent: Option<SurfaceId>,
    },
    /// The host resized a surface; send the serial and size to the guest.
    Configure {
        /// The resized surface.
        id: SurfaceId,
        /// Configure serial the guest echoes back.
        serial: u32,
        /// Configured width in points.
        width: u32,
        /// Configured height in points.
        height: u32,
    },
}

/// A rejected surface operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceError {
    /// No live surface has this ID; it was never created or was destroyed.
    UnknownSurface(SurfaceId),
    /// No surface has focus, so focus-scoped input has nowhere to go.
    NoFocus,
    /// A parent must be a live surface, and it cannot be the surface itself
    /// or one of its descendants.
    InvalidParent(SurfaceId),
}

impl fmt::Display for SurfaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSurface(id) => write!(f, "unknown surface {}", id.raw()),
            Self::NoFocus => f.write_str("no surface has focus"),
            Self::InvalidParent(id) => write!(f, "invalid parent surface {}", id.raw()),
        }
    }
}

impl std::error::Error for SurfaceError {}

/// Modifier keys held during a keyboard event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// Shift.
    pub shift: bool,
    /// Control.
    pub control: bool,
    /// Alt or Option.
    pub alt: bool,
    /// Meta, Command, or the Windows key.
    pub meta: bool,
}

/// Keyboard input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyboardEvent {
    /// Linux evdev key code.
    pub key: u32,
    /// `true` for a press, `false` for a release.
    pub pressed: bool,
    /// Modifiers held at the time.
    pub modifiers: Modifiers,
}

/// Pointer input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerEvent {
    /// The pointer moved to a surface-local position.
    Motion {
        /// Horizontal position.
        x: f64,
        /// Vertical position.
        y: f64,
    },
    /// A button changed state; `button` is the Linux input code.
    Button {
        /// Button code.
        button: u32,
        /// `true` for a press, `false` for a release.
        pressed: bool,
    },
    /// The pointer scrolled by a surface-local delta.
    Scroll {
        /// Horizontal delta.
        dx: f64,
        /// Vertical delta.
        dy: f64,
    },
}

/// Touch input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchEvent {
    /// A contact began at a surface-local position.
    Down {
        /// Contact identifier.
        id: u32,
        /// Horizontal position.
        x: f64,
        /// Vertical position.
        y: f64,
    },
    /// A contact moved.
    Motion {
        /// Contact identifier.
        id: u32,
        /// Horizontal position.
        x: f64,
        /// Vertical position.
        y: f64,
    },
    /// A contact ended.
    Up {
        /// Contact identifier.
        id: u32,
    },
}

/// An IME message for the focused surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextInputEvent {
    /// The IME committed text.
    Commit(String),
    /// The IME is composing text.
    Preedit(String),
}

/// A clipboard transfer for the focused surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardEvent {
    /// The guest put text on the clipboard; the app should publish it.
    Set {
        /// Surface that had focus.
        surface: SurfaceId,
        /// Text to publish.
        text: String,
    },
    /// The guest asked for the clipboard contents; the app answers through
    /// its clipboard bridge.
    Request {
        /// Surface that had focus.
        surface: SurfaceId,
    },
}

/// An input event from the app.
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    /// Keyboard key state.
    Keyboard(KeyboardEvent),
    /// Pointer motion, buttons, or scrolling.
    Pointer(PointerEvent),
    /// Touch contact.
    Touch(TouchEvent),
    /// Text-input (IME) message.
    TextInput(TextInputEvent),
}

/// An input event routed to a surface.
#[derive(Clone, Debug, PartialEq)]
pub struct RoutedInput {
    /// Surface the event went to.
    pub surface: SurfaceId,
    /// The event. [`InputEvent::TextInput`] is routed to the text-input queue
    /// instead and never appears here.
    pub event: InputEvent,
}

/// A text-input message routed to a surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedTextInput {
    /// Surface the message went to.
    pub surface: SurfaceId,
    /// The message.
    pub event: TextInputEvent,
}

/// Host-side registry of exported guest surfaces.
///
/// The registry allocates surface IDs, keeps one [`SurfaceRecord`] per live
/// surface, and queues the events and messages exchanged with the app and the
/// guest. It is a plain data structure: no platform calls, no threads, and no
/// real shared memory.
#[derive(Debug, Default)]
pub struct SurfaceRegistry {
    next_surface: u64,
    next_serial: u32,
    surfaces: BTreeMap<SurfaceId, SurfaceRecord>,
    focused: Option<SurfaceId>,
    events: VecDeque<SurfaceEvent>,
    released: VecDeque<BufferId>,
    input: VecDeque<RoutedInput>,
    text_input: VecDeque<RoutedTextInput>,
    clipboard: VecDeque<ClipboardEvent>,
}

impl SurfaceRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Exports a new surface and queues [`SurfaceEvent::Created`].
    ///
    /// The parent, when given, must be a live surface.
    pub fn create(&mut self, spec: SurfaceSpec) -> Result<SurfaceId, SurfaceError> {
        if let Some(parent) = spec.parent {
            self.live(parent)?;
        }
        let raw = self
            .next_surface
            .checked_add(1)
            .expect("surface ID space exhausted");
        self.next_surface = raw;
        let id = SurfaceId(raw);
        let record = SurfaceRecord {
            id,
            scene: spec.scene,
            app_id: spec.app_id,
            title: spec.title,
            geometry: spec.geometry,
            scale: spec.scale,
            state: SurfaceState::default(),
            parent: spec.parent,
            buffer: None,
        };
        self.events.push_back(SurfaceEvent::Created {
            record: record.clone(),
        });
        self.surfaces.insert(id, record);
        Ok(id)
    }

    /// Returns the record for a live surface.
    pub fn record(&self, id: SurfaceId) -> Option<&SurfaceRecord> {
        self.surfaces.get(&id)
    }

    /// Renames a surface, queueing an update when the title changes.
    ///
    /// Returns whether an event was queued.
    pub fn set_title(
        &mut self,
        id: SurfaceId,
        title: impl Into<String>,
    ) -> Result<bool, SurfaceError> {
        let title = title.into();
        let record = self.live_mut(id)?;
        if record.title == title {
            return Ok(false);
        }
        record.title = title.clone();
        self.events.push_back(SurfaceEvent::Updated {
            id,
            update: SurfaceUpdate::Title(title),
        });
        Ok(true)
    }

    /// Moves or resizes a surface, queueing an update when it changes.
    ///
    /// Returns whether an event was queued.
    pub fn set_geometry(
        &mut self,
        id: SurfaceId,
        geometry: SurfaceGeometry,
    ) -> Result<bool, SurfaceError> {
        let record = self.live_mut(id)?;
        if record.geometry == geometry {
            return Ok(false);
        }
        record.geometry = geometry;
        self.events.push_back(SurfaceEvent::Updated {
            id,
            update: SurfaceUpdate::Geometry(geometry),
        });
        Ok(true)
    }

    /// Replaces the window state flags, queueing an update when they change.
    ///
    /// Returns whether an event was queued.
    pub fn set_state(&mut self, id: SurfaceId, state: SurfaceState) -> Result<bool, SurfaceError> {
        let record = self.live_mut(id)?;
        if record.state == state {
            return Ok(false);
        }
        record.state = state;
        self.events.push_back(SurfaceEvent::Updated {
            id,
            update: SurfaceUpdate::State(state),
        });
        Ok(true)
    }

    /// Reparents a surface, queueing [`SurfaceEvent::ParentChanged`] when it
    /// changes.
    ///
    /// A parent must be a live surface and cannot be the surface itself or
    /// one of its descendants. Passing `None` promotes the surface to a
    /// toplevel. Returns whether an event was queued.
    pub fn set_parent(
        &mut self,
        id: SurfaceId,
        parent: Option<SurfaceId>,
    ) -> Result<bool, SurfaceError> {
        self.live(id)?;
        if let Some(parent) = parent {
            self.live(parent)?;
            if self.is_ancestor(id, parent) {
                return Err(SurfaceError::InvalidParent(parent));
            }
        }
        let record = self.live_mut(id)?;
        if record.parent == parent {
            return Ok(false);
        }
        record.parent = parent;
        self.events
            .push_back(SurfaceEvent::ParentChanged { id, parent });
        Ok(true)
    }

    /// Destroys a surface and promotes its children to toplevels.
    ///
    /// The surface's buffer, if any, is queued for [`Self::take_released`].
    /// Children receive [`SurfaceEvent::ParentChanged`] before the
    /// [`SurfaceEvent::Destroyed`] of the parent. If the surface had focus,
    /// focus is cleared.
    pub fn destroy(&mut self, id: SurfaceId) -> Result<(), SurfaceError> {
        let record = self
            .surfaces
            .remove(&id)
            .ok_or(SurfaceError::UnknownSurface(id))?;
        if let Some(buffer) = record.buffer {
            self.released.push_back(buffer.id());
        }
        let was_focused = self.focused == Some(id);
        if was_focused {
            self.focused = None;
        }
        let children: Vec<SurfaceId> = self
            .surfaces
            .values()
            .filter(|child| child.parent == Some(id))
            .map(|child| child.id)
            .collect();
        for child in children {
            if let Some(record) = self.surfaces.get_mut(&child) {
                record.parent = None;
            }
            self.events.push_back(SurfaceEvent::ParentChanged {
                id: child,
                parent: None,
            });
        }
        self.events
            .push_back(SurfaceEvent::Destroyed { id, was_focused });
        Ok(())
    }

    /// Resizes a surface, queueing [`SurfaceEvent::Configure`].
    ///
    /// Returns the fresh serial. The caller sends the serial and size to the
    /// guest, which acknowledges by committing a new buffer and geometry. The
    /// record keeps the last geometry the guest committed.
    pub fn resize(&mut self, id: SurfaceId, width: u32, height: u32) -> Result<u32, SurfaceError> {
        self.live(id)?;
        self.next_serial = self.next_serial.wrapping_add(1);
        if self.next_serial == 0 {
            self.next_serial = 1;
        }
        let serial = self.next_serial;
        self.events.push_back(SurfaceEvent::Configure {
            id,
            serial,
            width,
            height,
        });
        Ok(serial)
    }

    /// Returns the focused surface, if any.
    pub fn focused(&self) -> Option<SurfaceId> {
        self.focused
    }

    /// Focuses a live surface, returning the previously focused one.
    ///
    /// Focus decides where keyboard, text-input, and clipboard messages go.
    /// It does not change [`SurfaceState::activated`]; the app sets that flag
    /// through [`Self::set_state`] when its scene activation changes.
    pub fn focus(&mut self, id: SurfaceId) -> Result<Option<SurfaceId>, SurfaceError> {
        self.live(id)?;
        Ok(self.focused.replace(id))
    }

    /// Routes an input event to the focused surface.
    ///
    /// Seat events queue on [`Self::take_input`]; text-input messages queue
    /// on [`Self::take_text_input`]. Returns the surface the event went to.
    pub fn route_input(&mut self, event: InputEvent) -> Result<SurfaceId, SurfaceError> {
        let surface = self.focused_surface()?;
        self.deliver(surface, event)?;
        Ok(surface)
    }

    /// Routes an input event to an explicit surface.
    ///
    /// Use this for pointer or touch input that targets the surface under the
    /// pointer instead of the keyboard focus.
    pub fn route_input_to(
        &mut self,
        surface: SurfaceId,
        event: InputEvent,
    ) -> Result<(), SurfaceError> {
        self.deliver(surface, event)
    }

    /// Queues committed text for the focused surface.
    pub fn commit_text(&mut self, text: impl Into<String>) -> Result<SurfaceId, SurfaceError> {
        self.route_text_input(TextInputEvent::Commit(text.into()))
    }

    /// Queues preedit (composing) text for the focused surface.
    pub fn preedit_text(&mut self, text: impl Into<String>) -> Result<SurfaceId, SurfaceError> {
        self.route_text_input(TextInputEvent::Preedit(text.into()))
    }

    /// Records that the focused guest surface set the clipboard.
    pub fn set_clipboard(&mut self, text: impl Into<String>) -> Result<SurfaceId, SurfaceError> {
        let surface = self.focused_surface()?;
        self.clipboard.push_back(ClipboardEvent::Set {
            surface,
            text: text.into(),
        });
        Ok(surface)
    }

    /// Records that the focused guest surface requested the clipboard.
    pub fn request_clipboard(&mut self) -> Result<SurfaceId, SurfaceError> {
        let surface = self.focused_surface()?;
        self.clipboard
            .push_back(ClipboardEvent::Request { surface });
        Ok(surface)
    }

    /// Attaches the surface's latest buffer.
    ///
    /// A buffer that was already attached is queued for
    /// [`Self::take_released`] so the guest can recycle it.
    pub fn attach_buffer(
        &mut self,
        id: SurfaceId,
        buffer: SurfaceBuffer,
    ) -> Result<(), SurfaceError> {
        let previous = self.live_mut(id)?.buffer.replace(buffer);
        if let Some(previous) = previous {
            self.released.push_back(previous.id());
        }
        Ok(())
    }

    /// Releases the surface's current buffer back to the guest.
    ///
    /// The buffer ID is queued for [`Self::take_released`] and the record's
    /// buffer becomes `None`. Returns the released ID, or `None` when no
    /// buffer was attached.
    pub fn release_buffer(&mut self, id: SurfaceId) -> Result<Option<BufferId>, SurfaceError> {
        let buffer = self.live_mut(id)?.buffer.take();
        let Some(buffer) = buffer else {
            return Ok(None);
        };
        let buffer_id = buffer.id();
        self.released.push_back(buffer_id);
        Ok(Some(buffer_id))
    }

    /// Drains the queued surface events.
    pub fn take_events(&mut self) -> Vec<SurfaceEvent> {
        self.events.drain(..).collect()
    }

    /// Drains the buffer IDs released back to the guest.
    pub fn take_released(&mut self) -> Vec<BufferId> {
        self.released.drain(..).collect()
    }

    /// Drains routed seat input.
    pub fn take_input(&mut self) -> Vec<RoutedInput> {
        self.input.drain(..).collect()
    }

    /// Drains text-input messages routed to the focused surface.
    pub fn take_text_input(&mut self) -> Vec<RoutedTextInput> {
        self.text_input.drain(..).collect()
    }

    /// Drains clipboard transfers.
    pub fn take_clipboard(&mut self) -> Vec<ClipboardEvent> {
        self.clipboard.drain(..).collect()
    }

    fn live(&self, id: SurfaceId) -> Result<&SurfaceRecord, SurfaceError> {
        self.surfaces
            .get(&id)
            .ok_or(SurfaceError::UnknownSurface(id))
    }

    fn live_mut(&mut self, id: SurfaceId) -> Result<&mut SurfaceRecord, SurfaceError> {
        self.surfaces
            .get_mut(&id)
            .ok_or(SurfaceError::UnknownSurface(id))
    }

    fn focused_surface(&self) -> Result<SurfaceId, SurfaceError> {
        let surface = self.focused.ok_or(SurfaceError::NoFocus)?;
        self.live(surface)?;
        Ok(surface)
    }

    fn deliver(&mut self, surface: SurfaceId, event: InputEvent) -> Result<(), SurfaceError> {
        self.live(surface)?;
        match event {
            InputEvent::TextInput(event) => {
                self.text_input
                    .push_back(RoutedTextInput { surface, event });
            }
            event => self.input.push_back(RoutedInput { surface, event }),
        }
        Ok(())
    }

    fn route_text_input(&mut self, event: TextInputEvent) -> Result<SurfaceId, SurfaceError> {
        self.route_input(InputEvent::TextInput(event))
    }

    /// Returns whether `candidate` is `of` or one of its ancestors.
    fn is_ancestor(&self, candidate: SurfaceId, of: SurfaceId) -> bool {
        let mut current = Some(of);
        while let Some(id) = current {
            if id == candidate {
                return true;
            }
            current = self.surfaces.get(&id).and_then(|record| record.parent);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(app_id: &str) -> SurfaceSpec {
        SurfaceSpec {
            scene: SceneId::from_raw(1),
            app_id: app_id.to_owned(),
            title: "window".to_owned(),
            geometry: SurfaceGeometry::new(0, 0, 800, 600),
            scale: 2.0,
            parent: None,
        }
    }

    #[test]
    fn create_update_destroy_lifecycle() {
        let mut registry = SurfaceRegistry::new();
        let id = registry.create(spec("org.example.app")).unwrap();
        assert_eq!(id.raw(), 1);

        let created = registry.record(id).unwrap().clone();
        assert_eq!(created.app_id, "org.example.app");
        assert_eq!(created.title, "window");
        assert_eq!(created.geometry, SurfaceGeometry::new(0, 0, 800, 600));
        assert_eq!(created.scale, 2.0);
        assert_eq!(created.state, SurfaceState::default());
        assert_eq!(created.parent, None);
        assert_eq!(created.buffer, None);
        assert_eq!(
            registry.take_events(),
            vec![SurfaceEvent::Created { record: created }]
        );

        assert!(registry.set_title(id, "renamed").unwrap());
        assert!(!registry.set_title(id, "renamed").unwrap());
        let geometry = SurfaceGeometry::new(10, 20, 640, 480);
        assert!(registry.set_geometry(id, geometry).unwrap());
        assert!(!registry.set_geometry(id, geometry).unwrap());
        let state = SurfaceState {
            activated: true,
            ..SurfaceState::default()
        };
        assert!(registry.set_state(id, state).unwrap());
        assert!(!registry.set_state(id, state).unwrap());

        assert_eq!(
            registry.take_events(),
            vec![
                SurfaceEvent::Updated {
                    id,
                    update: SurfaceUpdate::Title("renamed".into()),
                },
                SurfaceEvent::Updated {
                    id,
                    update: SurfaceUpdate::Geometry(geometry),
                },
                SurfaceEvent::Updated {
                    id,
                    update: SurfaceUpdate::State(state),
                },
            ]
        );
        let record = registry.record(id).unwrap();
        assert_eq!(record.title, "renamed");
        assert_eq!(record.geometry, geometry);
        assert_eq!(record.state, state);

        registry.destroy(id).unwrap();
        assert!(registry.record(id).is_none());
        assert_eq!(
            registry.take_events(),
            vec![SurfaceEvent::Destroyed {
                id,
                was_focused: false,
            }]
        );
        assert_eq!(registry.destroy(id), Err(SurfaceError::UnknownSurface(id)));

        // IDs are never reused.
        let next = registry.create(spec("org.example.app")).unwrap();
        assert_ne!(next, id);
    }

    #[test]
    fn popup_parent_tracking() {
        let mut registry = SurfaceRegistry::new();
        let parent = registry.create(spec("org.example.app")).unwrap();
        let popup = registry
            .create(SurfaceSpec {
                parent: Some(parent),
                title: "menu".into(),
                ..spec("org.example.app")
            })
            .unwrap();
        assert_eq!(registry.record(popup).unwrap().parent, Some(parent));
        registry.take_events();

        let sibling = registry.create(spec("org.example.app")).unwrap();
        registry.take_events();

        assert!(registry.set_parent(popup, Some(sibling)).unwrap());
        assert_eq!(
            registry.take_events(),
            vec![SurfaceEvent::ParentChanged {
                id: popup,
                parent: Some(sibling),
            }]
        );
        assert!(!registry.set_parent(popup, Some(sibling)).unwrap());

        // A parent cannot be the surface itself or its descendant.
        assert_eq!(
            registry.set_parent(sibling, Some(popup)),
            Err(SurfaceError::InvalidParent(popup))
        );
        // An unknown parent is rejected before anything changes.
        let ghost = SurfaceId::from_raw(999);
        assert_eq!(
            registry.set_parent(popup, Some(ghost)),
            Err(SurfaceError::UnknownSurface(ghost))
        );
        assert_eq!(
            registry.create(SurfaceSpec {
                parent: Some(ghost),
                ..spec("x")
            }),
            Err(SurfaceError::UnknownSurface(ghost))
        );

        // Destroying the parent promotes the popup instead of leaving it
        // pointing at a dead surface.
        registry.destroy(sibling).unwrap();
        assert_eq!(
            registry.take_events(),
            vec![
                SurfaceEvent::ParentChanged {
                    id: popup,
                    parent: None,
                },
                SurfaceEvent::Destroyed {
                    id: sibling,
                    was_focused: false,
                },
            ]
        );
        assert_eq!(registry.record(popup).unwrap().parent, None);
    }

    #[test]
    fn resize_queues_configure_serials() {
        let mut registry = SurfaceRegistry::new();
        let id = registry.create(spec("app")).unwrap();
        registry.take_events();

        assert_eq!(registry.resize(id, 1024, 768).unwrap(), 1);
        assert_eq!(registry.resize(id, 800, 600).unwrap(), 2);
        assert_eq!(
            registry.take_events(),
            vec![
                SurfaceEvent::Configure {
                    id,
                    serial: 1,
                    width: 1024,
                    height: 768,
                },
                SurfaceEvent::Configure {
                    id,
                    serial: 2,
                    width: 800,
                    height: 600,
                },
            ]
        );

        let unknown = SurfaceId::from_raw(42);
        assert_eq!(
            registry.resize(unknown, 1, 1),
            Err(SurfaceError::UnknownSurface(unknown))
        );
    }

    #[test]
    fn focus_routes_input_and_rejects_dead_surfaces() {
        let mut registry = SurfaceRegistry::new();
        let first = registry.create(spec("one")).unwrap();
        let second = registry.create(spec("two")).unwrap();
        registry.take_events();

        let key = InputEvent::Keyboard(KeyboardEvent {
            key: 30,
            pressed: true,
            modifiers: Modifiers::default(),
        });
        assert_eq!(
            registry.route_input(key.clone()),
            Err(SurfaceError::NoFocus)
        );

        assert_eq!(registry.focus(first).unwrap(), None);
        assert_eq!(registry.route_input(key.clone()).unwrap(), first);
        assert_eq!(registry.focus(second).unwrap(), Some(first));
        assert_eq!(registry.focused(), Some(second));
        assert_eq!(registry.route_input(key.clone()).unwrap(), second);

        let touch = InputEvent::Touch(TouchEvent::Down {
            id: 1,
            x: 10.0,
            y: 20.0,
        });
        registry.route_input_to(first, touch.clone()).unwrap();

        assert_eq!(
            registry.take_input(),
            vec![
                RoutedInput {
                    surface: first,
                    event: key.clone(),
                },
                RoutedInput {
                    surface: second,
                    event: key.clone(),
                },
                RoutedInput {
                    surface: first,
                    event: touch,
                },
            ]
        );

        registry.destroy(second).unwrap();
        assert_eq!(registry.focused(), None);
        assert_eq!(
            registry.take_events(),
            vec![SurfaceEvent::Destroyed {
                id: second,
                was_focused: true,
            }]
        );
        assert_eq!(
            registry.route_input(key.clone()),
            Err(SurfaceError::NoFocus)
        );
        assert_eq!(
            registry.focus(second),
            Err(SurfaceError::UnknownSurface(second))
        );
        assert_eq!(
            registry.route_input_to(second, key),
            Err(SurfaceError::UnknownSurface(second))
        );
    }

    #[test]
    fn buffers_are_replaced_and_released() {
        let mut registry = SurfaceRegistry::new();
        let id = registry.create(spec("app")).unwrap();
        registry.take_events();

        let shared = SurfaceBuffer::SharedMemory {
            id: BufferId::from_raw(7),
            width: 800,
            height: 600,
            stride: 3200,
            format: PixelFormat::Bgra8888,
        };
        registry.attach_buffer(id, shared.clone()).unwrap();
        assert_eq!(registry.record(id).unwrap().buffer.as_ref(), Some(&shared));
        assert!(registry.take_released().is_empty());

        let copy = SurfaceBuffer::CpuCopy {
            id: BufferId::from_raw(8),
            width: 800,
            height: 600,
            stride: 3200,
            format: PixelFormat::Rgba8888,
            pixels: vec![0xab; 16],
        };
        registry.attach_buffer(id, copy.clone()).unwrap();
        assert_eq!(registry.record(id).unwrap().buffer.as_ref(), Some(&copy));
        assert_eq!(registry.take_released(), vec![BufferId::from_raw(7)]);

        assert_eq!(
            registry.release_buffer(id).unwrap(),
            Some(BufferId::from_raw(8))
        );
        assert_eq!(registry.record(id).unwrap().buffer, None);
        assert_eq!(registry.release_buffer(id).unwrap(), None);
        assert_eq!(registry.take_released(), vec![BufferId::from_raw(8)]);

        let last = SurfaceBuffer::SharedMemory {
            id: BufferId::from_raw(9),
            width: 1,
            height: 1,
            stride: 4,
            format: PixelFormat::Xrgb8888,
        };
        registry.attach_buffer(id, last).unwrap();
        registry.destroy(id).unwrap();
        assert_eq!(registry.take_released(), vec![BufferId::from_raw(9)]);
        assert_eq!(
            registry.attach_buffer(id, shared),
            Err(SurfaceError::UnknownSurface(id))
        );
    }

    #[test]
    fn clipboard_and_text_input_follow_focus() {
        let mut registry = SurfaceRegistry::new();
        let first = registry.create(spec("one")).unwrap();
        let second = registry.create(spec("two")).unwrap();
        registry.take_events();

        assert_eq!(registry.set_clipboard("lost"), Err(SurfaceError::NoFocus));
        assert_eq!(registry.request_clipboard(), Err(SurfaceError::NoFocus));
        assert_eq!(registry.commit_text("lost"), Err(SurfaceError::NoFocus));

        registry.focus(first).unwrap();
        assert_eq!(registry.set_clipboard("first").unwrap(), first);
        assert_eq!(registry.commit_text("hi").unwrap(), first);
        assert_eq!(registry.preedit_text("h").unwrap(), first);

        registry.focus(second).unwrap();
        assert_eq!(registry.request_clipboard().unwrap(), second);
        assert_eq!(
            registry
                .route_input(InputEvent::TextInput(TextInputEvent::Commit(
                    "routed".into()
                )))
                .unwrap(),
            second
        );

        assert_eq!(
            registry.take_clipboard(),
            vec![
                ClipboardEvent::Set {
                    surface: first,
                    text: "first".into(),
                },
                ClipboardEvent::Request { surface: second },
            ]
        );
        assert_eq!(
            registry.take_text_input(),
            vec![
                RoutedTextInput {
                    surface: first,
                    event: TextInputEvent::Commit("hi".into()),
                },
                RoutedTextInput {
                    surface: first,
                    event: TextInputEvent::Preedit("h".into()),
                },
                RoutedTextInput {
                    surface: second,
                    event: TextInputEvent::Commit("routed".into()),
                },
            ]
        );
        assert!(registry.take_input().is_empty());
    }
}
