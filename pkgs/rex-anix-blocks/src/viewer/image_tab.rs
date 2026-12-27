//! Image tab state, view transforms, and layout helpers for the viewer.

use std::path::Path;
use std::time::{Duration, Instant};

use rex_block::Room;
use rex_block::ratatui::layout::Rect;
use serde::{Deserialize, Serialize};

use crate::imaging::{Meta, Rendered, ViewSpec};

/// Extension prefilter for image candidates. The imaging worker validates the
/// actual bytes (magic sniff) and returns a clear error for non-images.
pub fn is_image_path(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "jpe"
                | "jfif"
                | "gif"
                | "webp"
                | "bmp"
                | "tif"
                | "tiff"
                | "svg"
                | "svgz"
                | "heic"
                | "heif"
                | "avif"
                | "jxl"
                | "pdf"
                | "ps"
                | "eps"
        )
    )
}

pub const ZOOM_MIN: f32 = 0.1;
pub const ZOOM_MAX: f32 = 16.0;
pub const ZOOM_STEP: f32 = 1.25;
pub const PAN_STEP: f32 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageView {
    pub zoom: f32,
    pub center_x: f32,
    pub center_y: f32,
    pub angle: u16,
}

impl Default for ImageView {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            angle: 0,
        }
    }
}

impl ImageView {
    pub fn sanitized(mut self) -> Self {
        if !self.zoom.is_finite() {
            self.zoom = 1.0;
        }
        self.zoom = self.zoom.clamp(ZOOM_MIN, ZOOM_MAX);
        if !self.center_x.is_finite() {
            self.center_x = 0.5;
        }
        if !self.center_y.is_finite() {
            self.center_y = 0.5;
        }
        self.center_x = self.center_x.clamp(0.0, 1.0);
        self.center_y = self.center_y.clamp(0.0, 1.0);
        self.angle = normalize_angle(self.angle);
        self
    }

    pub fn zoom_by(&mut self, factor: f32) -> bool {
        let before = *self;
        if factor.is_finite() && factor > 0.0 {
            self.zoom = (self.zoom * factor).clamp(ZOOM_MIN, ZOOM_MAX);
        }
        *self != before
    }

    pub fn rotate(&mut self, degrees: u16) -> bool {
        let before = *self;
        self.angle = normalize_angle(self.angle.wrapping_add(degrees));
        *self != before
    }

    pub fn pan(&mut self, dx: f32, dy: f32) -> bool {
        let before = *self;
        let step = (PAN_STEP / self.zoom.max(ZOOM_MIN)).clamp(0.01, 0.5);
        self.center_x = (self.center_x + dx * step).clamp(0.0, 1.0);
        self.center_y = (self.center_y + dy * step).clamp(0.0, 1.0);
        *self != before
    }

    pub fn fit(&mut self) -> bool {
        let before = *self;
        *self = Self::default();
        *self != before
    }
}

fn normalize_angle(angle: u16) -> u16 {
    (((u32::from(angle) % 360 + 45) / 90) % 4 * 90) as u16
}

/// Serializable view transform persisted with tab state. No pixels or frame
/// indices are part of the saved state.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImageViewState {
    #[serde(default = "default_zoom")]
    pub zoom: f32,
    #[serde(default = "default_center")]
    pub center_x: f32,
    #[serde(default = "default_center")]
    pub center_y: f32,
    #[serde(default)]
    pub angle: u16,
}

fn default_zoom() -> f32 {
    1.0
}

fn default_center() -> f32 {
    0.5
}

impl Default for ImageViewState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            angle: 0,
        }
    }
}

impl From<ImageView> for ImageViewState {
    fn from(view: ImageView) -> Self {
        Self {
            zoom: view.zoom,
            center_x: view.center_x,
            center_y: view.center_y,
            angle: view.angle,
        }
    }
}

impl From<ImageViewState> for ImageView {
    fn from(state: ImageViewState) -> Self {
        Self {
            zoom: state.zoom,
            center_x: state.center_x,
            center_y: state.center_y,
            angle: state.angle,
        }
        .sanitized()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageStatus {
    Loading,
    Ready,
    Error(String),
}

#[derive(Clone, Debug)]
pub struct ImageRequest {
    pub generation: u64,
    pub seq: u64,
    pub view: ViewSpec,
}

/// Runtime state for one image tab. The rendered frames stay in memory only.
pub struct ImageTab {
    pub status: ImageStatus,
    pub meta: Option<Meta>,
    pub generation: u64,
    pub view: ImageView,
    pub rendered: Option<std::sync::Arc<Rendered>>,
    pub rendered_view: Option<ViewSpec>,
    pub frame: usize,
    pub paused: bool,
    pub auto_hidden: bool,
    pub room: Option<Room>,
    pub requested: Option<ImageRequest>,
    pub next_frame_due: Option<Instant>,
    pub retry_due: Option<Instant>,
}

impl ImageTab {
    pub fn new(view: ImageView) -> Self {
        Self {
            status: ImageStatus::Loading,
            meta: None,
            generation: 0,
            view: view.sanitized(),
            rendered: None,
            rendered_view: None,
            frame: 0,
            paused: false,
            auto_hidden: false,
            room: None,
            requested: None,
            next_frame_due: None,
            retry_due: None,
        }
    }

    pub fn reset(&mut self, keep_view: bool, auto_hidden: bool, room: Option<Room>) {
        let view = if keep_view {
            self.view
        } else {
            ImageView::default()
        };
        *self = Self::new(view);
        self.auto_hidden = auto_hidden;
        self.room = room;
    }

    pub fn error(&self) -> Option<&str> {
        match &self.status {
            ImageStatus::Error(error) => Some(error),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.status, ImageStatus::Loading)
    }

    pub fn set_error(&mut self, message: String) {
        self.status = ImageStatus::Error(message);
        self.meta = None;
        self.rendered = None;
        self.rendered_view = None;
        self.frame = 0;
        self.requested = None;
        self.next_frame_due = None;
        self.retry_due = None;
    }

    pub fn set_retry(&mut self, due: Instant) {
        self.retry_due = Some(due);
    }

    pub fn set_rendered(&mut self, rendered: std::sync::Arc<Rendered>, view: ViewSpec) {
        self.meta = Some(rendered.meta.clone());
        self.rendered = Some(rendered);
        self.rendered_view = Some(view);
        self.status = ImageStatus::Ready;
        self.frame = 0;
        self.requested = None;
        self.next_frame_due = None;
        self.retry_due = None;
    }

    pub fn frame_delay(&self) -> Duration {
        let Some(rendered) = &self.rendered else {
            return Duration::from_millis(100);
        };
        let Some(frame) = rendered.frames.get(self.frame % rendered.frames.len().max(1)) else {
            return Duration::from_millis(100);
        };
        Duration::from_millis(u64::from(frame.delay_ms.max(1)))
    }

    pub fn current_frame(&self) -> Option<&crate::imaging::FrameRgb> {
        let rendered = self.rendered.as_ref()?;
        let frames = rendered.frames.as_ref();
        if frames.is_empty() {
            return None;
        }
        let frame = frames.get(self.frame % frames.len())?;
        if frame.width == 0 || frame.height == 0 {
            return None;
        }
        let expected = (frame.width as usize)
            .checked_mul(frame.height as usize)?
            .checked_mul(3)?;
        if frame.rgb.len() != expected {
            return None;
        }
        Some(frame)
    }

    pub fn status_line(&self) -> String {
        let mut text = format!(" zoom {:.2}x  angle {}°", self.view.zoom, self.view.angle);
        if let Some(meta) = &self.meta {
            text.push_str(&format!(
                "  {}x{} {}",
                meta.width, meta.height, meta.format
            ));
            if meta.frames > 1 {
                text.push_str(&format!("  {} frames", meta.frames));
            }
        }
        if let Some(rendered) = &self.rendered {
            let total = rendered.frames.len().max(1);
            text.push_str(&format!(
                "  frame {}/{}",
                (self.frame % total) + 1,
                total
            ));
        }
        if self.paused {
            text.push_str("  [paused]");
        }
        text.push_str("  f fit  +/- zoom  r/R rotate  arrows/hjkl pan  ");
        text.push_str(if self.paused { "space play" } else { "space pause" });
        text.push_str("  ctrl+r reload");
        text
    }
}

/// Layout of a viewer pane. The image tab reserves the bottom row for its
/// status/controls line and only uses the rows in between for the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewerLayout {
    pub show_tabbar: bool,
    pub content_start: u16,
    pub content: Option<Rect>,
    pub status_y: Option<u16>,
}

pub fn viewer_layout(columns: u16, rows: u16, tab_count: usize, image: bool) -> ViewerLayout {
    if image {
        // Keep one row for the header, one for the tab bar when needed, one
        // for the bottom status row, and the rest for image content.
        let show_tabbar = tab_count > 1 && rows > 2;
        let content_start = if show_tabbar { 2 } else { 1 };
        let status_y = (rows > content_start).then(|| rows - 1);
        let content_rows = if status_y.is_some() {
            rows.saturating_sub(content_start).saturating_sub(1)
        } else {
            0
        };
        let content = (columns > 0 && content_rows > 0)
            .then(|| Rect::new(0, content_start, columns, content_rows));
        ViewerLayout {
            show_tabbar,
            content_start,
            content,
            status_y,
        }
    } else {
        let show_tabbar = tab_count > 1 && rows > 1;
        let content_start = if show_tabbar { 2 } else { 1 };
        let content_rows = rows.saturating_sub(content_start);
        let content = (columns > 0 && content_rows > 0)
            .then(|| Rect::new(0, content_start, columns, content_rows));
        ViewerLayout {
            show_tabbar,
            content_start,
            content,
            status_y: None,
        }
    }
}

/// Fits a rendered image's aspect ratio inside the viewer content box. The
/// result is a centered cell rectangle covering x = 0..content.width when the
/// aspects match (letterboxed inside the content box otherwise).
pub fn fit_picture_area(
    content: Rect,
    cell_width: u16,
    cell_height: u16,
    pixel_width: u32,
    pixel_height: u32,
) -> Option<Rect> {
    if content.width == 0
        || content.height == 0
        || cell_width == 0
        || cell_height == 0
        || pixel_width == 0
        || pixel_height == 0
    {
        return None;
    }
    let max_w = f64::from(content.width);
    let max_h = f64::from(content.height);
    let aspect_cells = (f64::from(pixel_width) / f64::from(pixel_height))
        * (f64::from(cell_height) / f64::from(cell_width));
    if !aspect_cells.is_finite() || aspect_cells <= 0.0 {
        return None;
    }
    let box_aspect = max_w / max_h;
    let (w, h) = if box_aspect > aspect_cells {
        let h = max_h;
        let w = (h * aspect_cells).round().clamp(1.0, max_w);
        (w, h)
    } else {
        let w = max_w;
        let h = (w / aspect_cells).round().clamp(1.0, max_h);
        (w, h)
    };
    let w = (w as u16).clamp(1, content.width);
    let h = (h as u16).clamp(1, content.height);
    let x = content.x.saturating_add((content.width - w) / 2);
    let y = content.y.saturating_add((content.height - h) / 2);
    Some(Rect::new(x, y, w, h))
}
