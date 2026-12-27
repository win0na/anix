//! com.winona.anix.viewer: line-numbered text viewer with tabs, markdown
//! preview, syntax highlighting, and git diff views.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::{Color, Modifier, Style};
use rex_block::ratatui::text::Span;
use rex_block::{
    Block, Click, Cx, Error, Event, GraphicImage, Graphics, Method, Mouse, Picture, Placement,
    Room, Spec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::git::{self, DiffStats};
use crate::handoff::{self, HandoffOutcome};
use crate::imaging::fetch::{self, FetchJobs};
use crate::imaging::{self, Background, Jobs as ImageJobs, ViewSpec};
use crate::jobs::Jobs;
use crate::{jobs, layout, log, proc};

mod diff;
mod highlight;
pub(crate) mod image_tab;
mod markdown;
mod markdown_images;
mod style;

pub use image_tab::{ImageView, ImageViewState};

pub const CREATOR: &str = "com.winona.anix.viewer";
pub const OPENER_FLAVOR: &str = "com.winona.anix.opener.default";
pub const MAX_VIEW_BYTES: usize = 2 << 20;

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewerOptions {
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default = "default_true")]
    pub images: bool,
    #[serde(default = "default_true")]
    pub remote_images: bool,
}

impl Default for ViewerOptions {
    fn default() -> Self {
        Self {
            root: None,
            path: None,
            images: true,
            remote_images: true,
        }
    }
}

fn disabled_env_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Pure option and environment parser for inline Markdown images. The option
/// `false` always disables; an environment value of `0`, `false`, `no` or
/// `off` (trimmed, case-insensitive) disables; any other value leaves images
/// enabled.
pub fn images_enabled_with(option: bool, env_value: Option<&str>) -> bool {
    if !option {
        return false;
    }
    !env_value.is_some_and(disabled_env_value)
}

/// Pure option and environment parser for remote Markdown images.
pub fn remote_images_enabled_with(option: bool, env_value: Option<&str>) -> bool {
    if !option {
        return false;
    }
    !env_value.is_some_and(disabled_env_value)
}

/// Whether inline Markdown images are enabled for `option`, honoring
/// `REX_ANIX_IMAGES`.
pub fn images_enabled(option: bool) -> bool {
    let value = std::env::var("REX_ANIX_IMAGES").ok();
    images_enabled_with(option, value.as_deref())
}

/// Whether remote Markdown images are enabled for `option`, honoring
/// `REX_ANIX_REMOTE_IMAGES`.
pub fn remote_images_enabled(option: bool) -> bool {
    let value = std::env::var("REX_ANIX_REMOTE_IMAGES").ok();
    remote_images_enabled_with(option, value.as_deref())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TabState {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub scroll: usize,
    #[serde(default)]
    pub diff: bool,
    #[serde(default)]
    pub markdown: bool,
    #[serde(default)]
    pub preview: bool,
    #[serde(default)]
    pub diff_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_view: Option<ImageViewState>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ViewerState {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub scroll: usize,
    #[serde(default)]
    pub diff: bool,
    #[serde(default)]
    pub tabs: Vec<TabState>,
    #[serde(default, alias = "active")]
    pub active_tab: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FileRead {
    pub lines: Vec<String>,
    pub truncated: bool,
    pub bytes: usize,
}

pub fn split_lines(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
        .collect()
}

pub fn read_file_capped(path: &str, cap: usize) -> Result<FileRead, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
    if meta.is_dir() {
        return Err(format!("{path} is a directory"));
    }
    let file = File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut bytes = Vec::new();
    file.take((cap as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{path}: {e}"))?;
    let truncated = bytes.len() > cap;
    if truncated {
        bytes.truncate(cap);
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok(FileRead {
        lines: split_lines(&text),
        truncated,
        bytes: bytes.len(),
    })
}

fn resolve_path(root: Option<&str>, raw: &str) -> String {
    let path = Path::new(raw);
    if path.is_absolute() {
        return raw.to_owned();
    }
    match root.filter(|r| !r.is_empty()) {
        Some(root) => Path::new(root).join(path).to_string_lossy().into_owned(),
        None => raw.to_owned(),
    }
}

fn is_markdown_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdown" | "mkd" | "mkdn"
            )
        })
        .unwrap_or(false)
}

fn normalize_kind(kind: &str, path: &str) -> String {
    if !kind.is_empty() {
        return kind.to_owned();
    }
    if Path::new(path).is_dir() {
        "directory".into()
    } else {
        "file".into()
    }
}

/// Parses an item's optional 1-based `line` into a 0-based scroll target.
/// Non-negative values below 1 clamp to the first line. Negative and
/// non-integer values are ignored. The target is silently clamped to the
/// loaded content length when applied.
fn parse_item_line(object: &serde_json::Map<String, Value>) -> Option<usize> {
    let raw = object.get("line")?;
    let line = match raw {
        Value::Number(number) => number.as_u64()?,
        Value::String(text) => text.trim().parse::<u64>().ok()?,
        _ => return None,
    };
    let zero_based = line.max(1).saturating_sub(1);
    Some(usize::try_from(zero_based).unwrap_or(usize::MAX))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenMode {
    Tabs,
    Open,
    Preview,
}

enum DiffBaseArg {
    Absent,
    Clear,
    Set(String),
}

struct OpenItemIn {
    item_index: usize,
    path: String,
    name: String,
    kind: String,
    line: Option<usize>,
}

struct Tab {
    id: u64,
    path: String,
    name: String,
    kind: String,
    scroll: usize,
    pending_line: Option<usize>,
    diff: bool,
    diff_base: Option<String>,
    markdown: bool,
    preview: bool,
    image: Option<image_tab::ImageTab>,
    lines: Vec<String>,
    loaded: bool,
    load_error: Option<String>,
    truncated: bool,
    bytes: usize,
    diff_text: Option<String>,
    diff_doc: Option<diff::DiffDoc>,
    diff_error: Option<String>,
    diff_truncated: bool,
    diff_loading: bool,
    diff_stats: Option<DiffStats>,
    highlight: Option<highlight::Highlighted>,
    markdown_doc: Option<markdown::MarkdownDoc>,
    markdown_images: Option<markdown_images::MarkdownImagesState>,
    message: Option<String>,
    handoff: Option<String>,
    handoff_seq: u64,
    load_wanted: u64,
    diff_wanted: u64,
}

impl Tab {
    #[allow(clippy::too_many_arguments)]
    fn fresh(
        id: u64,
        path: String,
        name: String,
        kind: String,
        scroll: usize,
        diff: bool,
        markdown: bool,
        preview: bool,
    ) -> Self {
        let image_candidate = kind == "image" || image_tab::is_image_path(&path);
        let mut tab = Self {
            id,
            path,
            name,
            kind,
            scroll,
            pending_line: None,
            diff,
            diff_base: None,
            markdown,
            preview,
            image: None,
            lines: Vec::new(),
            loaded: false,
            load_error: None,
            truncated: false,
            bytes: 0,
            diff_text: None,
            diff_doc: None,
            diff_error: None,
            diff_truncated: false,
            diff_loading: false,
            diff_stats: None,
            highlight: None,
            markdown_doc: None,
            markdown_images: None,
            message: None,
            handoff: None,
            handoff_seq: 0,
            load_wanted: 0,
            diff_wanted: 0,
        };
        if image_candidate {
            tab.install_image(ImageView::default(), false, None);
        }
        tab
    }

    #[allow(clippy::too_many_arguments)]
    fn replace(
        &mut self,
        id: u64,
        path: String,
        name: String,
        kind: String,
        diff: bool,
        markdown: bool,
        preview: bool,
    ) {
        self.id = id;
        self.path = path.clone();
        self.name = name;
        self.kind = kind;
        self.scroll = 0;
        self.pending_line = None;
        self.diff = diff;
        self.diff_base = None;
        self.markdown = markdown;
        self.preview = preview;
        self.image = None;
        self.lines.clear();
        self.loaded = false;
        self.load_error = None;
        self.truncated = false;
        self.bytes = 0;
        self.highlight = None;
        self.markdown_doc = None;
        self.markdown_images = None;
        self.message = None;
        self.handoff = None;
        self.handoff_seq = 0;
        self.load_wanted = 0;
        self.clear_diff();
        if image_tab::is_image_path(&path) {
            self.install_image(ImageView::default(), false, None);
        }
    }

    fn install_image(&mut self, view: ImageView, auto_hidden: bool, room: Option<Room>) {
        self.kind = "image".to_owned();
        self.scroll = 0;
        self.pending_line = None;
        self.diff = false;
        self.diff_base = None;
        self.markdown = false;
        self.message = None;
        self.handoff = None;
        self.handoff_seq = 0;
        self.lines.clear();
        self.loaded = false;
        self.load_error = None;
        self.truncated = false;
        self.bytes = 0;
        self.highlight = None;
        self.markdown_doc = None;
        self.markdown_images = None;
        self.load_wanted = 0;
        self.clear_diff();
        let mut image = image_tab::ImageTab::new(view);
        image.auto_hidden = auto_hidden;
        image.room = room;
        self.image = Some(image);
    }

    fn is_image(&self) -> bool {
        self.image.is_some()
    }

    fn clear_diff(&mut self) {
        self.diff_text = None;
        self.diff_doc = None;
        self.diff_error = None;
        self.diff_truncated = false;
        self.diff_loading = false;
        self.diff_stats = None;
        self.diff_wanted = 0;
    }

    fn set_diff_flag(&mut self, on: bool) {
        if self.is_image() {
            if self.diff || on {
                self.diff = false;
                self.clear_diff();
            }
            return;
        }
        if self.diff == on {
            return;
        }
        self.diff = on;
        self.clear_diff();
    }

    fn set_diff_base(&mut self, base: Option<String>) {
        if self.is_image() {
            self.diff_base = None;
            return;
        }
        if self.diff_base == base {
            return;
        }
        self.diff_base = base;
        self.clear_diff();
    }

    fn is_markdown(&self) -> bool {
        !self.is_image() && is_markdown_path(&self.path)
    }
}

#[derive(Clone, Debug)]
struct HandoffTarget {
    tab_id: u64,
    tab_index: usize,
    path: String,
}

pub struct Viewer {
    id: String,
    session_id: String,
    root: Option<String>,
    tabs: Vec<Tab>,
    active: usize,
    message: Option<String>,
    handoff: Option<String>,
    next_tab_id: u64,
    pending_handoffs: BTreeMap<u64, HandoffTarget>,
    jobs: Jobs,
    text_jobs_pending: usize,
    epoch: u64,
    image_jobs: ImageJobs,
    next_image_generation: u64,
    fetch_epoch: u64,
    fetch_jobs: FetchJobs,
    next_image_stream: u64,
    images_enabled: bool,
    remote_images_enabled: bool,
    room: Option<Room>,
    shown: bool,
    closed: bool,
    image_drag: Option<(u16, u16)>,
}

impl Viewer {
    fn tab_label(tab: &Tab, index: usize, active: bool) -> (String, Style) {
        let marker = if active { '*' } else { ' ' };
        let mut label = format!(" [{}]{marker}{}", index + 1, tab.name);
        if tab.preview {
            label.push_str(" (preview)");
        }
        label.push(' ');
        let style = if active {
            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else if tab.preview {
            Style::default().add_modifier(Modifier::ITALIC | Modifier::DIM)
        } else {
            Style::default()
        };
        (label, style)
    }

    /// Visible tab bar hit areas matching the drawn labels, clipped to `width`.
    fn tab_bar_slots(tabs: &[Tab], active: usize, width: u16) -> Vec<(usize, u16, u16)> {
        let mut slots = Vec::new();
        let mut x = 0u16;
        for (index, tab) in tabs.iter().enumerate() {
            if x >= width {
                break;
            }
            let (label, _) = Self::tab_label(tab, index, index == active);
            let label_width = u16::try_from(Span::raw(label.as_str()).width()).unwrap_or(u16::MAX);
            let next = x.saturating_add(label_width).min(width);
            slots.push((index, x, next));
            x = next;
        }
        slots
    }

    fn handle_mouse(&mut self, mouse: Mouse, cx: &mut Cx<'_>) {
        if mouse.what == Click::Release {
            self.image_drag = None;
            return;
        }
        let Some(room) = self.room else {
            return;
        };
        if room.columns == 0
            || room.rows == 0
            || mouse.column >= room.columns
            || mouse.row >= room.rows
        {
            return;
        }
        let active_is_image = self.active_tab().is_some_and(Tab::is_image);
        let layout =
            image_tab::viewer_layout(room.columns, room.rows, self.tabs.len(), active_is_image);
        match mouse.what {
            Click::Left => {
                self.image_drag = None;
                if layout.show_tabbar && mouse.row == 1 {
                    if let Some((index, _, _)) =
                        Self::tab_bar_slots(&self.tabs, self.active, room.columns)
                            .into_iter()
                            .find(|(_, start, end)| {
                                mouse.column >= *start && mouse.column < *end
                            })
                    {
                        self.select_and_emit(index, cx);
                    }
                    return;
                }
                if active_is_image
                    && let Some(content) = layout.content
                    && mouse.column >= content.x
                    && mouse.column < content.right()
                    && mouse.row >= content.y
                    && mouse.row < content.bottom()
                {
                    self.image_drag = Some((mouse.column, mouse.row));
                }
            }
            Click::WheelUp | Click::WheelDown => {
                if active_is_image {
                    let factor = if matches!(mouse.what, Click::WheelUp) {
                        1.0 / image_tab::ZOOM_STEP
                    } else {
                        image_tab::ZOOM_STEP
                    };
                    self.image_zoom(factor, cx);
                } else {
                    let delta = if matches!(mouse.what, Click::WheelUp) {
                        -3
                    } else {
                        3
                    };
                    self.scroll_by(delta, cx);
                }
            }
            Click::Move => {
                let Some((last_col, last_row)) = self.image_drag else {
                    return;
                };
                if !active_is_image {
                    self.image_drag = None;
                    return;
                }
                let dx = i32::from(mouse.column) - i32::from(last_col);
                let dy = i32::from(mouse.row) - i32::from(last_row);
                if dx != 0 || dy != 0 {
                    self.image_drag = Some((mouse.column, mouse.row));
                    self.image_pan(-(dx as f32), -(dy as f32), cx);
                }
            }
            Click::Release | Click::Middle | Click::Right => {}
        }
    }

    fn active_index(&self) -> Option<usize> {
        (!self.tabs.is_empty()).then(|| self.active.min(self.tabs.len() - 1))
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    fn active_path(&self) -> Option<String> {
        self.active_tab().map(|tab| tab.path.clone())
    }

    fn content_len_for_tab(tab: &Tab) -> usize {
        if tab.is_image() {
            0
        } else if tab.diff {
            tab.diff_doc
                .as_ref()
                .map(|doc| doc.rows.len())
                .or_else(|| tab.diff_text.as_ref().map(|text| text.lines().count()))
                .unwrap_or(0)
        } else if tab.markdown && tab.is_markdown() {
            tab.markdown_doc
                .as_ref()
                .map(|doc| {
                    markdown_images::MarkdownLayout::compute(doc, tab.markdown_images.as_ref())
                        .content_len
                })
                .unwrap_or(tab.lines.len())
        } else {
            tab.lines.len()
        }
    }

    fn content_len(&self) -> usize {
        self.active_tab()
            .map(Self::content_len_for_tab)
            .unwrap_or(0)
    }

    fn active_image_index(&self) -> Option<usize> {
        let index = self.active_index()?;
        self.tabs.get(index).is_some_and(Tab::is_image).then_some(index)
    }

    fn auto_hidden_now(&self) -> bool {
        !self.shown || self.closed
    }

    /// The desired worker `ViewSpec` for an image tab at the current room.
    fn desired_image_view(&self, index: usize) -> Option<ViewSpec> {
        let tab = self.tabs.get(index)?;
        let img = tab.image.as_ref()?;
        let room = self.room.or(img.room)?;
        let layout =
            image_tab::viewer_layout(room.columns, room.rows, self.tabs.len(), true);
        let content = layout.content?;
        if room.cell_width == 0 || room.cell_height == 0 {
            return None;
        }
        let width = u32::from(content.width).saturating_mul(u32::from(room.cell_width));
        let height = u32::from(content.height).saturating_mul(u32::from(room.cell_height));
        if width == 0 || height == 0 {
            return None;
        }
        Some(ViewSpec {
            width,
            height,
            zoom: img.view.zoom,
            center_x: img.view.center_x,
            center_y: img.view.center_y,
            angle: img.view.angle,
            background: Background::Checkerboard,
        })
    }

    fn image_should_animate(&self, index: usize) -> bool {
        if index != self.active || self.auto_hidden_now() {
            return false;
        }
        let Some(img) = self
            .tabs
            .get(index)
            .and_then(|tab| tab.image.as_ref())
        else {
            return false;
        };
        if img.paused || img.auto_hidden || img.requested.is_some() {
            return false;
        }
        let Some(rendered) = &img.rendered else {
            return false;
        };
        if rendered.frames.len() <= 1 {
            return false;
        }
        self.desired_image_view(index).is_some()
    }

    fn ensure_image_render(&mut self, index: usize, cx: &mut Cx<'_>, force: bool) {
        if index != self.active {
            return;
        }
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let Some(img) = tab.image.as_ref() else {
            return;
        };
        if tab.path.is_empty() {
            return;
        }
        let path = tab.path.clone();
        let Some(desired) = self.desired_image_view(index) else {
            return;
        };
        if !force {
            if let Some(requested) = &img.requested {
                if requested.view == desired {
                    return;
                }
            } else if img.retry_due.is_none()
                && img.rendered.is_some()
                && img.rendered_view == Some(desired)
                && matches!(img.status, image_tab::ImageStatus::Ready)
            {
                return;
            }
            if matches!(img.status, image_tab::ImageStatus::Error(_)) {
                match img.retry_due {
                    None => return,
                    Some(due) if due > Instant::now() => return,
                    Some(_) => {}
                }
            }
        }
        let candidate = match self.next_image_generation.wrapping_add(1) {
            0 => 1,
            generation => generation,
        };
        match self.image_jobs.render(cx, candidate, &path, desired) {
            Some(seq) => {
                self.next_image_generation = candidate;
                if let Some(tab) = self.tabs.get_mut(index) {
                    if let Some(img) = tab.image.as_mut() {
                        img.generation = candidate;
                        img.requested = Some(image_tab::ImageRequest {
                            generation: candidate,
                            seq,
                            view: desired,
                        });
                        img.retry_due = None;
                        if img.rendered.is_none() {
                            img.status = image_tab::ImageStatus::Loading;
                            img.next_frame_due = None;
                            tab.loaded = false;
                            tab.load_error = None;
                            tab.bytes = 0;
                        }
                    }
                }
                cx.redraw();
            }
            None => {
                self.next_image_generation = candidate;
                self.defer_image_render_retry(index, candidate, Instant::now() + imaging::POLL);
                cx.redraw();
            }
        }
    }

    /// Handles a full imaging queue as a transient retry: keep any old
    /// rendered frame and Ready status, otherwise stay in Loading without
    /// surfacing a user-visible error, and retry after `retry_due`.
    fn defer_image_render_retry(&mut self, index: usize, generation: u64, retry_due: Instant) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let keeps_rendered = tab
            .image
            .as_ref()
            .is_some_and(|img| img.rendered.is_some());
        if let Some(img) = tab.image.as_mut() {
            img.generation = generation;
            img.requested = None;
            img.set_retry(retry_due);
            if !keeps_rendered {
                img.status = image_tab::ImageStatus::Loading;
                img.next_frame_due = None;
            }
        }
        if !keeps_rendered {
            tab.loaded = false;
            tab.load_error = None;
            tab.bytes = 0;
            tab.lines.clear();
            tab.highlight = None;
            tab.markdown_doc = None;
            tab.truncated = false;
            tab.scroll = 0;
            tab.pending_line = None;
        }
    }

    /// Pauses image work that is not focused and schedules animation or
    /// rendering work for the active image tab.
    fn sync_image_focus(&mut self, cx: &mut Cx<'_>) {
        let active = self.active_index();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if let Some(img) = tab.image.as_mut()
                && Some(index) != active
            {
                deactivate_image_tab(img);
            }
        }
        let Some(index) = active else {
            return;
        };
        if !self.tabs[index].is_image() {
            return;
        }
        if let Some(room) = self.room
            && let Some(img) = self.tabs[index].image.as_mut()
        {
            img.room = Some(room);
        }
        self.ensure_image_render(index, cx, false);
        let should_animate = self.image_should_animate(index);
        let now = Instant::now();
        if let Some(img) = self.tabs[index].image.as_mut() {
            if should_animate {
                if img.next_frame_due.is_none() {
                    img.next_frame_due = Some(now + img.frame_delay());
                }
            } else {
                img.next_frame_due = None;
            }
        }
    }

    fn process_image_retry(&mut self, now: Instant, cx: &mut Cx<'_>) {
        let Some(index) = self.active_image_index() else {
            return;
        };
        let due = self.tabs[index]
            .image
            .as_ref()
            .and_then(|img| img.retry_due)
            .is_some_and(|due| due <= now);
        if !due {
            return;
        }
        if let Some(img) = self.tabs[index].image.as_mut() {
            img.retry_due = None;
        }
        self.ensure_image_render(index, cx, true);
    }

    fn advance_image_animation(&mut self, now: Instant, cx: &mut Cx<'_>) {
        let Some(index) = self.active_image_index() else {
            return;
        };
        if !self.image_should_animate(index) {
            return;
        }
        let mut advanced = false;
        if let Some(img) = self.tabs[index].image.as_mut() {
            let Some(mut due) = img.next_frame_due else {
                return;
            };
            if due > now {
                return;
            }
            let Some(rendered) = img.rendered.clone() else {
                return;
            };
            let frames = &rendered.frames;
            let len = frames.len();
            if len <= 1 {
                img.next_frame_due = None;
                return;
            }
            let mut frame = img.frame % len;
            let mut steps = 0usize;
            while due <= now && steps < 1000 {
                frame = (frame + 1) % len;
                let delay = Duration::from_millis(u64::from(frames[frame].delay_ms.max(1)));
                due = due + delay;
                steps += 1;
            }
            if due <= now {
                let delay = Duration::from_millis(u64::from(frames[frame].delay_ms.max(1)));
                due = now + delay;
            }
            img.frame = frame;
            img.next_frame_due = Some(due);
            advanced = true;
        }
        if advanced {
            cx.redraw();
        }
    }

    fn schedule_wake(&mut self, cx: &mut Cx<'_>) {
        let now = Instant::now();
        let mut due: Option<Instant> = None;
        let mut consider = |at: Instant| {
            due = Some(match due {
                Some(current) => current.min(at),
                None => at,
            });
        };
        if self.text_jobs_pending > 0
            || self.image_jobs.pending() > 0
            || self.fetch_jobs.pending() > 0
        {
            consider(now + imaging::POLL);
        }
        if let Some(tab) = self.active_tab()
            && Self::markdown_tab_eligible(tab)
            && let Some(state) = tab.markdown_images.as_ref()
        {
            let animations_enabled = self.images_enabled && !self.auto_hidden_now();
            for slot in state.slots.values() {
                if let Some(retry) = slot.retry_due {
                    consider(retry);
                }
            }
            if animations_enabled
                && let Some(frame_due) = state.earliest_frame_due()
            {
                consider(frame_due);
            }
        }
        if let Some(index) = self.active_image_index()
            && let Some(img) = self.tabs[index].image.as_ref()
        {
            if let Some(retry) = img.retry_due {
                consider(retry);
            }
            if self.image_should_animate(index)
                && let Some(next) = img.next_frame_due
            {
                consider(next);
            }
        }
        if let Some(at) = due {
            cx.wake_in(at.saturating_duration_since(now));
        }
    }

    fn apply_image_outcome(&mut self, outcome: imaging::Outcome, cx: &mut Cx<'_>) {
        if outcome.epoch != self.epoch {
            return;
        }
        let Some(index) = self.tabs.iter().position(|tab| {
            tab.image
                .as_ref()
                .is_some_and(|img| img.generation == outcome.generation)
        }) else {
            return;
        };
        // Late outcomes must not repopulate an inactive image tab; its
        // rendered data and request were dropped when it lost focus.
        if index != self.active {
            return;
        }
        let active = true;
        match outcome.result {
            Ok(rendered) => {
                let view = self.tabs[index].image.as_ref().and_then(|img| {
                    img.requested
                        .as_ref()
                        .filter(|request| {
                            request.generation == outcome.generation
                                && request.seq == outcome.seq
                        })
                        .map(|request| request.view)
                });
                let Some(view) = view else {
                    return;
                };
                if let Some(tab) = self.tabs.get_mut(index) {
                    let bytes = rendered.meta.bytes as usize;
                    if let Some(img) = tab.image.as_mut() {
                        img.set_rendered(rendered, view);
                    }
                    tab.loaded = true;
                    tab.load_error = None;
                    tab.bytes = bytes;
                    tab.truncated = false;
                    tab.lines.clear();
                    tab.highlight = None;
                    tab.markdown_doc = None;
                }
                if active {
                    self.emit_file_changed(cx);
                    cx.redraw();
                }
            }
            Err(error) if error == "superseded" => {
                if let Some(img) = self.tabs[index].image.as_mut()
                    && img.generation == outcome.generation
                    && img.requested.as_ref().is_some_and(|request| {
                        request.generation == outcome.generation && request.seq == outcome.seq
                    })
                {
                    img.requested = None;
                }
            }
            Err(error) => {
                let matches = self.tabs[index].image.as_ref().is_some_and(|img| {
                    img.requested.as_ref().is_some_and(|request| {
                        request.generation == outcome.generation && request.seq == outcome.seq
                    })
                });
                if !matches {
                    return;
                }
                if let Some(tab) = self.tabs.get_mut(index) {
                    if let Some(img) = tab.image.as_mut() {
                        img.set_error(error.clone());
                    }
                    tab.loaded = true;
                    tab.load_error = Some(error);
                    tab.bytes = 0;
                    tab.truncated = false;
                    tab.lines.clear();
                    tab.highlight = None;
                    tab.markdown_doc = None;
                    tab.scroll = 0;
                    tab.pending_line = None;
                }
                if active {
                    self.emit_file_changed(cx);
                    cx.redraw();
                }
            }
        }
    }

    fn convert_tab_to_image(&mut self, index: usize, view: ImageView, cx: &mut Cx<'_>) {
        self.image_drag = None;
        let auto_hidden = self.auto_hidden_now();
        let room = self.room;
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.install_image(view, auto_hidden, room);
        }
        self.ensure_image_render(index, cx, false);
        self.sync_image_focus(cx);
    }

    fn reset_image_tab(&mut self, index: usize, cx: &mut Cx<'_>) {
        self.image_drag = None;
        let auto_hidden = self.auto_hidden_now();
        let room = self.room;
        if let Some(tab) = self.tabs.get_mut(index) {
            let view = tab
                .image
                .as_ref()
                .map(|img| img.view)
                .unwrap_or_default();
            if let Some(img) = tab.image.as_mut() {
                img.reset(true, auto_hidden, room);
            } else {
                tab.install_image(view, auto_hidden, room);
            }
            tab.loaded = false;
            tab.load_error = None;
            tab.bytes = 0;
            tab.truncated = false;
            tab.lines.clear();
            tab.highlight = None;
            tab.markdown_doc = None;
            tab.diff = false;
            tab.diff_base = None;
            tab.clear_diff();
            tab.scroll = 0;
            tab.pending_line = None;
            tab.load_wanted = 0;
        }
        self.ensure_image_render(index, cx, false);
        self.sync_image_focus(cx);
    }

    fn after_image_view_changed(&mut self, index: usize, cx: &mut Cx<'_>) {
        if let Some(img) = self.tabs[index].image.as_mut() {
            img.next_frame_due = None;
        }
        self.ensure_image_render(index, cx, false);
        self.sync_image_focus(cx);
        cx.redraw();
    }

    fn image_fit(&mut self, cx: &mut Cx<'_>) {
        let Some(index) = self.active_image_index() else {
            return;
        };
        let changed = self.tabs[index]
            .image
            .as_mut()
            .is_some_and(|img| img.view.fit());
        if changed {
            self.after_image_view_changed(index, cx);
        }
    }

    fn image_zoom(&mut self, factor: f32, cx: &mut Cx<'_>) {
        let Some(index) = self.active_image_index() else {
            return;
        };
        let changed = self.tabs[index]
            .image
            .as_mut()
            .is_some_and(|img| img.view.zoom_by(factor));
        if changed {
            self.after_image_view_changed(index, cx);
        }
    }

    fn image_rotate(&mut self, degrees: u16, cx: &mut Cx<'_>) {
        let Some(index) = self.active_image_index() else {
            return;
        };
        let changed = self.tabs[index]
            .image
            .as_mut()
            .is_some_and(|img| img.view.rotate(degrees));
        if changed {
            self.after_image_view_changed(index, cx);
        }
    }

    fn image_pan(&mut self, dx: f32, dy: f32, cx: &mut Cx<'_>) {
        let Some(index) = self.active_image_index() else {
            return;
        };
        let changed = self.tabs[index]
            .image
            .as_mut()
            .is_some_and(|img| img.view.pan(dx, dy));
        if changed {
            self.after_image_view_changed(index, cx);
        }
    }

    fn image_toggle_pause(&mut self, cx: &mut Cx<'_>) {
        let Some(index) = self.active_image_index() else {
            return;
        };
        if let Some(img) = self.tabs[index].image.as_mut() {
            img.paused = !img.paused;
            if img.paused {
                img.next_frame_due = None;
            } else if !img.auto_hidden && img.requested.is_none() {
                let delay = img.frame_delay();
                img.next_frame_due = Some(Instant::now() + delay);
            }
        }
        self.sync_image_focus(cx);
        cx.redraw();
    }

    fn update_auto_hidden(&mut self, cx: &mut Cx<'_>) {
        let hidden = self.auto_hidden_now();
        for tab in &mut self.tabs {
            if let Some(img) = tab.image.as_mut() {
                img.auto_hidden = hidden;
                if hidden {
                    img.next_frame_due = None;
                }
            }
        }
        self.sync_image_focus(cx);
        self.sync_markdown_images(cx);
        if hidden {
            for tab in &mut self.tabs {
                if let Some(state) = tab.markdown_images.as_mut() {
                    state.pause_animations();
                }
            }
        }
        self.schedule_wake(cx);
    }

    fn markdown_tab_eligible(tab: &Tab) -> bool {
        !tab.is_image() && tab.is_markdown() && tab.markdown && !tab.diff
    }

    fn advance_markdown_animation(&mut self, now: Instant, cx: &mut Cx<'_>) {
        if !self.images_enabled
            || self.auto_hidden_now()
            || self.markdown_geometry().is_none()
        {
            return;
        }
        let Some(index) = self.active_index() else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if !Self::markdown_tab_eligible(tab) {
            return;
        }
        let Some(state) = tab.markdown_images.as_mut() else {
            return;
        };
        if state.advance_animation(now) {
            cx.redraw();
        }
    }

    fn markdown_geometry(&self) -> Option<markdown_images::MarkdownGeometry> {
        let room = self.room?;
        if room.columns == 0
            || room.rows == 0
            || room.cell_width == 0
            || room.cell_height == 0
        {
            return None;
        }
        let layout = image_tab::viewer_layout(room.columns, room.rows, self.tabs.len(), false);
        let content_rows = room.rows.saturating_sub(layout.content_start);
        if content_rows == 0 {
            return None;
        }
        Some(markdown_images::MarkdownGeometry {
            content_start: layout.content_start,
            content_cols: room.columns,
            content_rows,
            cell_width: room.cell_width,
            cell_height: room.cell_height,
        })
    }

    fn sync_markdown_images(&mut self, cx: &mut Cx<'_>) {
        let active = self.active_index();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let eligible = Some(index) == active && Self::markdown_tab_eligible(tab);
            if !eligible
                && let Some(state) = tab.markdown_images.as_mut()
            {
                state.deactivate();
            }
        }
        if !self.images_enabled {
            return;
        }
        let Some(index) = active else {
            return;
        };
        let room = self.room;
        let root = self.root.clone();
        let tab_count = self.tabs.len();
        let geometry = room.and_then(|room| {
            if room.columns == 0
                || room.rows == 0
                || room.cell_width == 0
                || room.cell_height == 0
            {
                return None;
            }
            let layout = image_tab::viewer_layout(room.columns, room.rows, tab_count, false);
            let content_rows = room.rows.saturating_sub(layout.content_start);
            if content_rows == 0 {
                return None;
            }
            Some(markdown_images::MarkdownGeometry {
                content_start: layout.content_start,
                content_cols: room.columns,
                content_rows,
                cell_width: room.cell_width,
                cell_height: room.cell_height,
            })
        });
        let animations_enabled = !self.auto_hidden_now();
        let tab = &mut self.tabs[index];
        if !Self::markdown_tab_eligible(tab) {
            return;
        }
        let Some(doc) = tab.markdown_doc.as_ref() else {
            if let Some(state) = tab.markdown_images.as_mut() {
                state.deactivate();
            }
            return;
        };
        if doc.images.is_empty() {
            if let Some(state) = tab.markdown_images.as_mut() {
                state.deactivate();
            }
            return;
        }
        let mut state = tab
            .markdown_images
            .take()
            .unwrap_or_else(markdown_images::MarkdownImagesState::new);
        let old_scroll = tab.scroll;
        let mut scroll = old_scroll;
        let now = Instant::now();
        let changed = markdown_images::sync_markdown_images(
            &mut state,
            cx,
            markdown_images::MarkdownSync {
                doc,
                geometry,
                tab_path: &tab.path,
                root: root.as_deref(),
                remote_enabled: self.remote_images_enabled,
                scroll: &mut scroll,
                next_stream: &mut self.next_image_stream,
                image_jobs: &mut self.image_jobs,
                fetch_jobs: &mut self.fetch_jobs,
                animations_enabled,
                now,
            },
        );
        tab.scroll = scroll;
        tab.markdown_images = Some(state);
        if changed || scroll != old_scroll {
            cx.redraw();
        }
    }

    fn enforce_markdown_budget(&mut self) -> bool {
        if !self.images_enabled {
            return false;
        }
        let Some(index) = self.active_index() else {
            return false;
        };
        let tab = &mut self.tabs[index];
        if !Self::markdown_tab_eligible(tab) {
            return false;
        }
        let Some(state) = tab.markdown_images.as_mut() else {
            return false;
        };
        state.enforce_budget()
    }

    fn apply_markdown_fetch_outcome(&mut self, outcome: &fetch::FetchOutcome) -> bool {
        if outcome.epoch != self.fetch_epoch || !self.images_enabled {
            return false;
        }
        let Some(index) = self.active_index() else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        if !Self::markdown_tab_eligible(tab) {
            return false;
        }
        let Some(state) = tab.markdown_images.as_mut() else {
            return false;
        };
        state.apply_fetch_outcome(outcome)
    }

    fn apply_markdown_graphic_outcome(&mut self, outcome: &imaging::GraphicOutcome) -> bool {
        if outcome.epoch != self.epoch || !self.images_enabled {
            return false;
        }
        let geometry = self.markdown_geometry();
        let Some(index) = self.active_index() else {
            return false;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        if !Self::markdown_tab_eligible(tab) {
            return false;
        }
        let Some(state) = tab.markdown_images.as_mut() else {
            return false;
        };
        state.apply_graphic_outcome(outcome, geometry)
    }

    fn apply_pending_line(tab: &mut Tab) {
        let Some(line) = tab.pending_line.take() else {
            return;
        };
        let len = Self::content_len_for_tab(tab);
        tab.scroll = line.min(len.saturating_sub(1));
    }

    fn set_item_line(&mut self, tab_index: usize, line: Option<usize>) {
        let Some(line) = line else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(tab_index) else {
            return;
        };
        tab.pending_line = Some(line);
        if tab.loaded {
            Self::apply_pending_line(tab);
        }
    }

    fn sync_active_status(&mut self) {
        let Some(index) = self.active_index() else {
            self.message = None;
            self.handoff = None;
            return;
        };
        let tab = &self.tabs[index];
        self.message = tab.message.clone();
        self.handoff = tab.handoff.clone();
    }

    fn scroll_by(&mut self, delta: isize, cx: &mut Cx<'_>) {
        let len = self.content_len();
        if len == 0 {
            return;
        }
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let current = tab.scroll as isize;
        let next = (current + delta).clamp(0, len.saturating_sub(1) as isize) as usize;
        if tab.scroll != next {
            tab.scroll = next;
            cx.redraw();
        }
        self.sync_markdown_images(cx);
    }

    fn scroll_to(&mut self, target: usize, cx: &mut Cx<'_>) {
        let len = self.content_len();
        if len == 0 {
            return;
        }
        let target = target.min(len.saturating_sub(1));
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if tab.scroll != target {
            tab.scroll = target;
            cx.redraw();
        }
        self.sync_markdown_images(cx);
    }

    fn line_range(&self, args: &Value) -> Value {
        let start = args
            .get("start")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1);
        let end_arg = args.get("end").and_then(Value::as_u64);
        let count_arg = args.get("count").and_then(Value::as_u64);
        let lines = self
            .active_tab()
            .map(|tab| tab.lines.as_slice())
            .unwrap_or(&[]);
        let total = lines.len();
        let start0 = (start.saturating_sub(1) as usize).min(total);
        let end = match (end_arg, count_arg) {
            (Some(end), _) => (end.min(usize::MAX as u64) as usize).min(total),
            (None, Some(count)) => start0
                .saturating_add((count.clamp(1, 1000)) as usize)
                .min(total),
            (None, None) => start0.saturating_add(100).min(total),
        }
        .max(start0);
        let items: Vec<Value> = (start0..end)
            .map(|i| json!({"number": i + 1, "text": lines[i]}))
            .collect();
        let last = if end > start0 {
            end as u64
        } else {
            start.saturating_sub(1)
        };
        json!({
            "path": self.active_path().unwrap_or_default(),
            "start": start,
            "end": last,
            "total": total,
            "lines": items,
        })
    }

    fn selection_payload(&self) -> Value {
        let tab = self.active_tab();
        let tab_index = if self.tabs.is_empty() {
            -1i64
        } else {
            self.active as i64
        };
        let img = tab.and_then(|tab| tab.image.as_ref());
        let meta = img.and_then(|img| img.meta.as_ref());
        let loading = tab.is_some_and(|tab| match &tab.image {
            Some(img) => img.is_loading(),
            None => !tab.path.is_empty() && !tab.loaded,
        });
        json!({
            "path": tab.map(|t| t.path.clone()).unwrap_or_default(),
            "name": tab.map(|t| t.name.clone()).unwrap_or_default(),
            "kind": tab.map(|t| t.kind.clone()).unwrap_or_default(),
            "index": tab_index,
            "loaded": tab.is_some_and(|t| t.loaded),
            "loading": loading,
            "lines": tab.map(|t| t.lines.len()).unwrap_or(0),
            "scroll": tab.map(|t| t.scroll).unwrap_or(0),
            "diff": tab.is_some_and(|t| t.diff),
            "diff_loading": tab.is_some_and(|t| t.diff_loading),
            "truncated": tab.is_some_and(|t| t.truncated),
            "error": tab.and_then(|t| t.load_error.clone()).unwrap_or_default(),
            "bytes": tab.map(|t| t.bytes).unwrap_or(0),
            "tab_count": self.tabs.len(),
            "tab_index": tab_index,
            "preview": tab.is_some_and(|t| t.preview),
            "markdown": tab.is_some_and(|t| t.markdown),
            "is_markdown": tab.is_some_and(Tab::is_markdown),
            "image": img.is_some(),
            "width": meta.map(|meta| meta.width).unwrap_or(0),
            "height": meta.map(|meta| meta.height).unwrap_or(0),
            "format": meta.map(|meta| meta.format.clone()).unwrap_or_default(),
            "frames": meta.map(|meta| meta.frames).unwrap_or(0),
            "animated": meta.is_some_and(|meta| meta.animated),
            "zoom": img.map(|img| img.view.zoom).unwrap_or(1.0),
            "angle": img.map(|img| img.view.angle).unwrap_or(0),
            "center_x": img.map(|img| img.view.center_x).unwrap_or(0.5),
            "center_y": img.map(|img| img.view.center_y).unwrap_or(0.5),
            "frame": img.map(|img| img.frame).unwrap_or(0),
            "paused": img.is_some_and(|img| img.paused),
            "auto_hidden": img.map_or_else(|| self.auto_hidden_now(), |img| img.auto_hidden),
            "rendered": img.is_some_and(|img| img.rendered.is_some()),
            "markdown_lines": tab
                .and_then(|t| t.markdown_doc.as_ref().map(|doc| doc.lines.len()))
                .unwrap_or(0),
            "markdown_truncated": tab.is_some_and(|t| {
                t.markdown_doc.as_ref().is_some_and(|doc| doc.truncated)
            }),
            "syntax": tab
                .and_then(|t| t.highlight.as_ref().map(|hl| hl.syntax.clone()))
                .unwrap_or_default(),
            "highlighted_lines": tab
                .and_then(|t| t.highlight.as_ref().map(|hl| hl.lines.len()))
                .unwrap_or(0),
            "highlight_truncated": tab.is_some_and(|t| {
                t.highlight.as_ref().is_some_and(|hl| hl.truncated)
            }),
            "diff_error": tab
                .and_then(|t| t.diff_error.clone())
                .unwrap_or_default(),
            "handoff": self
                .handoff
                .clone()
                .or_else(|| tab.and_then(|t| t.handoff.clone()))
                .unwrap_or_default(),
            "message": self
                .message
                .clone()
                .or_else(|| tab.and_then(|t| t.message.clone()))
                .unwrap_or_default(),
        })
    }

    fn emit_file_changed(&self, cx: &mut Cx<'_>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let mut payload = json!({
            "path": tab.path,
            "loaded": tab.loaded && tab.load_error.is_none(),
            "lines": tab.lines.len(),
            "truncated": tab.truncated,
            "error": tab.load_error.clone().unwrap_or_default(),
        });
        if let Some(img) = tab.image.as_ref()
            && let Some(object) = payload.as_object_mut()
        {
            let meta = img.meta.as_ref();
            object.insert("image".into(), Value::Bool(true));
            object.insert("kind".into(), Value::String("image".into()));
            object.insert(
                "width".into(),
                json!(meta.map(|meta| meta.width).unwrap_or(0)),
            );
            object.insert(
                "height".into(),
                json!(meta.map(|meta| meta.height).unwrap_or(0)),
            );
            object.insert(
                "format".into(),
                json!(meta.map(|meta| meta.format.clone()).unwrap_or_default()),
            );
            object.insert(
                "frames".into(),
                json!(meta.map(|meta| meta.frames).unwrap_or(0)),
            );
            object.insert(
                "animated".into(),
                json!(meta.is_some_and(|meta| meta.animated)),
            );
        }
        cx.emit("file_changed", payload);
    }

    fn emit_tabs_changed(&self, cx: &mut Cx<'_>) {
        let active = self.active_tab();
        let tab_index = if self.tabs.is_empty() {
            -1i64
        } else {
            self.active as i64
        };
        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                json!({
                    "index": index,
                    "path": tab.path,
                    "name": tab.name,
                    "preview": tab.preview,
                    "markdown": tab.markdown,
                    "diff": tab.diff,
                    "image": tab.is_image(),
                    "kind": tab.kind,
                    "active": index == self.active,
                })
            })
            .collect();
        let payload = json!({
            "tab_count": self.tabs.len(),
            "tab_index": tab_index,
            "path": active.map(|tab| tab.path.clone()).unwrap_or_default(),
            "name": active.map(|tab| tab.name.clone()).unwrap_or_default(),
            "preview": active.is_some_and(|tab| tab.preview),
            "markdown": active.is_some_and(|tab| tab.markdown),
            "image": active.is_some_and(Tab::is_image),
            "kind": active.map(|tab| tab.kind.clone()).unwrap_or_default(),
            "tabs": tabs,
        });
        cx.emit("tabs_changed", payload);
    }

    fn find_tab_by_path(&self, path: &str) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.path == path)
    }

    fn next_tab_id(&mut self) -> u64 {
        self.next_tab_id = self.next_tab_id.wrapping_add(1);
        self.next_tab_id
    }

    fn parse_open_items(
        args: &Value,
    ) -> Result<
        (
            OpenMode,
            Vec<OpenItemIn>,
            Option<usize>,
            Option<bool>,
            DiffBaseArg,
        ),
        Error,
    > {
        let items = args
            .get("items")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::bad_request("items must be an array"))?;
        if items.is_empty() {
            return Err(Error::bad_request("index 0 is outside items"));
        }
        let mode = match args.get("mode").and_then(Value::as_str).unwrap_or("tabs") {
            "tabs" | "default" => OpenMode::Tabs,
            "open" => OpenMode::Open,
            "preview" => OpenMode::Preview,
            other => {
                return Err(Error::bad_request(format!("unknown open mode {other:?}")));
            }
        };
        let diff_arg = match args.get("diff") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(value)) => Some(*value),
            Some(_) => return Err(Error::bad_request("diff must be a boolean")),
        };
        let diff_base = match args.get("diff_base") {
            None => DiffBaseArg::Absent,
            Some(Value::Null) => DiffBaseArg::Clear,
            Some(Value::String(text)) => {
                let base = text.trim();
                if base.is_empty() {
                    DiffBaseArg::Clear
                } else if base.starts_with('-') {
                    return Err(Error::bad_request(format!("invalid diff base {base:?}")));
                } else {
                    DiffBaseArg::Set(base.to_owned())
                }
            }
            Some(_) => return Err(Error::bad_request("diff_base must be a string")),
        };
        let force_global = args.get("force").and_then(Value::as_bool).unwrap_or(false);
        let requested_index = match args.get("index") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .ok_or_else(|| Error::bad_request("index must be a non-negative integer"))?
                    as usize,
            ),
        };
        if let Some(index) = requested_index
            && index >= items.len()
        {
            return Err(Error::bad_request(format!(
                "index {index} is outside items"
            )));
        }
        Ok((mode, Vec::new(), requested_index, diff_arg, diff_base)).map(
            |(mode, mut accepted, requested_index, diff_arg, diff_base)| {
                for (item_index, item) in items.iter().enumerate() {
                    let Some(object) = item.as_object() else {
                        continue;
                    };
                    let Some(raw_path) = object
                        .get("path")
                        .and_then(Value::as_str)
                        .filter(|path| !path.is_empty())
                    else {
                        continue;
                    };
                    let kind_raw = object
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !matches!(kind_raw, "" | "file" | "directory" | "image") {
                        continue;
                    }
                    let force = force_global
                        || object
                            .get("force")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                    let path = resolve_path(None, raw_path);
                    let declared_dir = kind_raw == "directory";
                    let actual_dir = std::fs::metadata(&path)
                        .map(|meta| meta.is_dir())
                        .unwrap_or(false);
                    if (declared_dir || actual_dir) && !force {
                        continue;
                    }
                    let kind = if declared_dir || actual_dir {
                        "directory".to_owned()
                    } else if kind_raw.is_empty() {
                        "file".to_owned()
                    } else {
                        kind_raw.to_owned()
                    };
                    let name = object
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| layout::basename(raw_path));
                    let line = parse_item_line(object);
                    accepted.push(OpenItemIn {
                        item_index,
                        path,
                        name,
                        kind,
                        line,
                    });
                }
                (mode, accepted, requested_index, diff_arg, diff_base)
            },
        )
    }

    fn parse_open_items_with_root(
        &self,
        args: &Value,
    ) -> Result<
        (
            OpenMode,
            Vec<OpenItemIn>,
            Option<usize>,
            Option<bool>,
            DiffBaseArg,
        ),
        Error,
    > {
        let (mode, items, index, diff, diff_base) = Self::parse_open_items(args)?;
        let items = items
            .into_iter()
            .map(|mut item| {
                item.path = resolve_path(self.root.as_deref(), &item.path);
                item
            })
            .collect();
        Ok((mode, items, index, diff, diff_base))
    }

    fn apply_open(&mut self, args: &Value) -> Result<Option<usize>, Error> {
        self.image_drag = None;
        let (mode, accepted, requested_index, diff_arg, diff_base) =
            self.parse_open_items_with_root(args)?;
        if accepted.is_empty() {
            return Ok(None);
        }
        let primary_item_index = requested_index.unwrap_or(accepted[0].item_index);
        if requested_index.is_some()
            && !accepted
                .iter()
                .any(|item| item.item_index == primary_item_index)
        {
            return Ok(None);
        }
        let primary_pos = accepted
            .iter()
            .position(|item| item.item_index == primary_item_index)
            .unwrap_or(0);
        let mut mapping: Vec<(usize, usize, bool)> = Vec::new();

        match mode {
            OpenMode::Tabs => {
                for item in &accepted {
                    let (tab_index, is_new) = match self.find_tab_by_path(&item.path) {
                        Some(index) => (index, false),
                        None => {
                            let id = self.next_tab_id();
                            let tab = Tab::fresh(
                                id,
                                item.path.clone(),
                                item.name.clone(),
                                item.kind.clone(),
                                0,
                                diff_arg.unwrap_or(false),
                                is_markdown_path(&item.path),
                                false,
                            );
                            self.tabs.push(tab);
                            (self.tabs.len() - 1, true)
                        }
                    };
                    if let Some(tab) = self.tabs.get_mut(tab_index)
                        && !is_new
                        && let Some(on) = diff_arg
                    {
                        tab.set_diff_flag(on);
                    }
                    mapping.push((item.item_index, tab_index, is_new));
                }
            }
            OpenMode::Open => {
                let mut used_preview = false;
                for item in &accepted {
                    let (tab_index, fresh) = if let Some(index) = self.find_tab_by_path(&item.path)
                    {
                        if let Some(tab) = self.tabs.get_mut(index) {
                            if tab.preview {
                                tab.preview = false;
                            }
                            tab.name = item.name.clone();
                            if !tab.is_image() {
                                tab.kind = item.kind.clone();
                            }
                            if let Some(on) = diff_arg {
                                tab.set_diff_flag(on);
                            }
                        }
                        (index, false)
                    } else {
                        let preview_index = if !used_preview {
                            self.tabs.iter().position(|tab| tab.preview)
                        } else {
                            None
                        };
                        if let Some(index) = preview_index {
                            used_preview = true;
                            let id = self.next_tab_id();
                            let old_diff = self.tabs[index].diff;
                            let tab = &mut self.tabs[index];
                            tab.replace(
                                id,
                                item.path.clone(),
                                item.name.clone(),
                                item.kind.clone(),
                                diff_arg.unwrap_or(old_diff),
                                is_markdown_path(&item.path),
                                false,
                            );
                            (index, true)
                        } else {
                            let id = self.next_tab_id();
                            let tab = Tab::fresh(
                                id,
                                item.path.clone(),
                                item.name.clone(),
                                item.kind.clone(),
                                0,
                                diff_arg.unwrap_or(false),
                                is_markdown_path(&item.path),
                                false,
                            );
                            self.tabs.push(tab);
                            (self.tabs.len() - 1, true)
                        }
                    };
                    mapping.push((item.item_index, tab_index, fresh));
                }
            }
            OpenMode::Preview => {
                let item = &accepted[primary_pos];
                let (tab_index, fresh) =
                    if let Some(index) = self.tabs.iter().position(|tab| tab.preview) {
                        if self.tabs[index].path == item.path {
                            if let Some(tab) = self.tabs.get_mut(index) {
                                tab.name = item.name.clone();
                                if !tab.is_image() {
                                    tab.kind = item.kind.clone();
                                }
                                if let Some(on) = diff_arg {
                                    tab.set_diff_flag(on);
                                }
                            }
                            (index, false)
                        } else {
                            let id = self.next_tab_id();
                            let old_diff = self.tabs[index].diff;
                            self.tabs[index].replace(
                                id,
                                item.path.clone(),
                                item.name.clone(),
                                item.kind.clone(),
                                diff_arg.unwrap_or(old_diff),
                                is_markdown_path(&item.path),
                                true,
                            );
                            (index, true)
                        }
                    } else if let Some(index) = self.find_tab_by_path(&item.path) {
                        if let Some(tab) = self.tabs.get_mut(index)
                            && let Some(on) = diff_arg
                        {
                            tab.set_diff_flag(on);
                        }
                        (index, false)
                    } else {
                        let id = self.next_tab_id();
                        let tab = Tab::fresh(
                            id,
                            item.path.clone(),
                            item.name.clone(),
                            item.kind.clone(),
                            0,
                            diff_arg.unwrap_or(false),
                            is_markdown_path(&item.path),
                            true,
                        );
                        self.tabs.push(tab);
                        (self.tabs.len() - 1, true)
                    };
                mapping.push((item.item_index, tab_index, fresh));
            }
        }
        for (_, tab_index, fresh) in &mapping {
            if let Some(tab) = self.tabs.get_mut(*tab_index) {
                match &diff_base {
                    DiffBaseArg::Absent => {
                        if *fresh {
                            tab.set_diff_base(None);
                        }
                    }
                    DiffBaseArg::Clear => tab.set_diff_base(None),
                    DiffBaseArg::Set(base) => tab.set_diff_base(Some(base.clone())),
                }
            }
        }
        for (item_index, tab_index, _) in &mapping {
            if let Some(item) = accepted.iter().find(|item| item.item_index == *item_index) {
                self.set_item_line(*tab_index, item.line);
            }
        }
        let selected = mapping
            .iter()
            .find(|(item_index, _, _)| *item_index == primary_item_index)
            .map(|(_, tab_index, _)| *tab_index)
            .or_else(|| mapping.first().map(|(_, tab_index, _)| *tab_index))
            .unwrap_or(self.active);
        if selected < self.tabs.len() {
            self.active = selected;
        }
        Ok(Some(self.active))
    }

    fn ensure_load(&mut self, index: usize, cx: &mut Cx<'_>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if tab.is_image() {
            self.ensure_image_render(index, cx, false);
            return;
        }
        if image_tab::is_image_path(&tab.path) || tab.kind == "image" {
            self.convert_tab_to_image(index, ImageView::default(), cx);
            return;
        }
        let needs = !tab.loaded && tab.load_wanted == 0;
        if needs {
            self.request_load(index, cx);
        }
    }

    fn ensure_diff(&mut self, index: usize, cx: &mut Cx<'_>) {
        let needs = self.tabs.get(index).is_some_and(|tab| {
            !tab.is_image()
                && tab.kind != "image"
                && tab.diff
                && tab.diff_text.is_none()
                && tab.diff_doc.is_none()
                && tab.diff_error.is_none()
                && !tab.diff_loading
                && tab.diff_wanted == 0
        });
        if needs {
            self.request_diff(index, cx);
        }
    }

    fn request_load(&mut self, index: usize, cx: &mut Cx<'_>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if tab.is_image() || image_tab::is_image_path(&tab.path) || tab.kind == "image" {
            self.ensure_load(index, cx);
            return;
        }
        if tab.loaded || tab.load_wanted != 0 || tab.path.is_empty() {
            return;
        }
        let path = tab.path.clone();
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.loaded = false;
            tab.load_error = None;
        }
        let started = self.jobs.start(cx, "viewer_load", move || {
            let read = read_file_capped(&path, MAX_VIEW_BYTES)?;
            let markdown = if is_markdown_path(&path) {
                let text = read.lines.join("\n");
                Some(markdown::render_markdown(&text))
            } else {
                None
            };
            let highlight = if markdown.is_none() {
                highlight::highlight_lines(&path, &read.lines)
            } else {
                None
            };
            Ok(json!({
                "path": path,
                "lines": read.lines,
                "truncated": read.truncated,
                "bytes": read.bytes,
                "markdown": markdown,
                "highlight": highlight,
            }))
        });
        match started {
            Some(seq) => {
                self.text_jobs_pending = self.text_jobs_pending.saturating_add(1);
                if let Some(tab) = self.tabs.get_mut(index) {
                    tab.load_wanted = seq;
                }
            }
            None => {
                if let Some(tab) = self.tabs.get_mut(index) {
                    tab.loaded = true;
                    tab.load_error = Some("the worker is not running".into());
                    tab.pending_line = None;
                }
            }
        }
    }

    fn request_diff(&mut self, index: usize, cx: &mut Cx<'_>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if tab.path.is_empty() || tab.diff_loading || tab.diff_wanted != 0 {
            return;
        }
        let path = tab.path.clone();
        let base = tab.diff_base.clone();
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.diff_loading = true;
            tab.diff_error = None;
        }
        let started = self
            .jobs
            .start(cx, "viewer_diff", move || load_diff(&path, base.as_deref()));
        match started {
            Some(seq) => {
                self.text_jobs_pending = self.text_jobs_pending.saturating_add(1);
                if let Some(tab) = self.tabs.get_mut(index) {
                    tab.diff_wanted = seq;
                }
            }
            None => {
                if let Some(tab) = self.tabs.get_mut(index) {
                    tab.diff_loading = false;
                    tab.diff_error = Some("the worker is not running".into());
                }
            }
        }
    }

    fn set_diff(&mut self, index: usize, on: bool, cx: &mut Cx<'_>) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if tab.is_image() || tab.kind == "image" {
            tab.diff = false;
            tab.clear_diff();
            cx.redraw();
            return;
        }
        tab.diff = on;
        tab.clear_diff();
        if on {
            self.request_diff(index, cx);
        }
        self.sync_markdown_images(cx);
        cx.redraw();
    }

    fn toggle_diff(&mut self, cx: &mut Cx<'_>) {
        let Some(index) = self.active_index() else {
            return;
        };
        if self.tabs[index].is_image() {
            return;
        }
        let on = !self.tabs[index].diff;
        self.set_diff(index, on, cx);
    }

    fn toggle_markdown(&mut self, cx: &mut Cx<'_>) {
        let Some(index) = self.active_index() else {
            return;
        };
        if let Some(tab) = self.tabs.get_mut(index) {
            if !tab.is_markdown() {
                return;
            }
            tab.markdown = !tab.markdown;
        }
        let max = self.content_len().saturating_sub(1);
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.scroll = tab.scroll.min(max);
        }
        self.sync_markdown_images(cx);
        cx.redraw();
    }

    fn reload_active(&mut self, cx: &mut Cx<'_>) {
        self.image_drag = None;
        let Some(index) = self.active_index() else {
            return;
        };
        let path = self.tabs[index].path.clone();
        if image_tab::is_image_path(&path) || self.tabs[index].kind == "image" {
            self.reset_image_tab(index, cx);
            cx.redraw();
            return;
        }
        // A saved or previously detected image tab whose path no longer looks
        // like an image is re-detected as text on reload.
        if self.tabs[index].is_image() {
            if let Some(tab) = self.tabs.get_mut(index) {
                tab.image = None;
                tab.kind = normalize_kind("", &path);
            }
        }
        let diff_on = self.tabs[index].diff;
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.loaded = false;
            tab.load_error = None;
            tab.load_wanted = 0;
            tab.lines.clear();
            tab.highlight = None;
            tab.markdown_doc = None;
            tab.markdown_images = None;
            tab.truncated = false;
            tab.bytes = 0;
            if tab.diff {
                tab.clear_diff();
            }
        }
        self.request_load(index, cx);
        if diff_on {
            self.request_diff(index, cx);
        }
        self.sync_image_focus(cx);
        self.sync_markdown_images(cx);
        cx.redraw();
    }

    fn step_index(&self, delta: isize) -> Option<usize> {
        let count = self.tabs.len();
        if count == 0 {
            return None;
        }
        let current = self.active.min(count - 1) as isize;
        Some((current + delta).rem_euclid(count as isize) as usize)
    }

    #[cfg(test)]
    fn select_tab_plain(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() {
            return false;
        }
        self.image_drag = None;
        let changed = self.active != index;
        self.active = index;
        if changed {
            self.sync_active_status();
            let active = self.active;
            let now = Instant::now();
            for (i, tab) in self.tabs.iter_mut().enumerate() {
                if let Some(img) = tab.image.as_mut() {
                    if i != active {
                        img.next_frame_due = None;
                    } else if !img.paused
                        && !img.auto_hidden
                        && img.requested.is_none()
                        && img.rendered.as_ref().is_some_and(|r| r.frames.len() > 1)
                    {
                        let delay = img.frame_delay();
                        img.next_frame_due = Some(now + delay);
                    }
                }
            }
        }
        true
    }

    fn select_and_emit(&mut self, index: usize, cx: &mut Cx<'_>) {
        if index >= self.tabs.len() {
            return;
        }
        self.image_drag = None;
        let changed = self.active != index;
        self.active = index;
        if changed {
            self.sync_active_status();
        }
        self.ensure_load(index, cx);
        self.ensure_diff(index, cx);
        self.sync_image_focus(cx);
        self.sync_markdown_images(cx);
        self.emit_tabs_changed(cx);
        if changed || self.tabs[index].loaded {
            self.emit_file_changed(cx);
        }
        cx.redraw();
    }

    fn close_preview(&mut self, cx: &mut Cx<'_>) -> Value {
        let Some(index) = self.tabs.iter().position(|tab| tab.preview) else {
            return json!({"closed": false, "tab_count": self.tabs.len()});
        };
        self.image_drag = None;
        self.tabs.remove(index);
        let len = self.tabs.len();
        if len == 0 {
            self.active = 0;
        } else {
            if index < self.active {
                self.active -= 1;
            }
            if self.active >= len {
                self.active = len - 1;
            }
        }
        self.sync_active_status();
        if let Some(active) = self.active_index() {
            self.ensure_load(active, cx);
            self.ensure_diff(active, cx);
        }
        self.sync_image_focus(cx);
        self.sync_markdown_images(cx);
        self.emit_tabs_changed(cx);
        if self.active_tab().is_some_and(|tab| tab.loaded) {
            self.emit_file_changed(cx);
        }
        cx.redraw();
        json!({"closed": true, "tab_count": len})
    }

    fn open_in_opener(&mut self, cx: &mut Cx<'_>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let path = tab.path.clone();
        let name = layout::basename(&path);
        let session_id = self.session_id.clone();
        let opener = self.id.clone();
        if let Some(index) = self.active_index()
            && let Some(tab) = self.tabs.get_mut(index)
        {
            tab.message = None;
        }
        self.message = None;
        let started = self.jobs.start(cx, "viewer_open_opener", move || {
            let items = json!([layout::file_item(&path, Some(&name))]);
            proc::open_items(&session_id, &opener, OPENER_FLAVOR, &items)?;
            Ok(json!({}))
        });
        if started.is_some() {
            self.text_jobs_pending = self.text_jobs_pending.saturating_add(1);
        }
    }

    fn force_diff_on(&mut self, index: usize) -> bool {
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        if !tab.diff {
            tab.diff = true;
            tab.clear_diff();
            return true;
        }
        if tab.diff_text.is_none()
            && tab.diff_doc.is_none()
            && tab.diff_error.is_none()
            && !tab.diff_loading
            && tab.diff_wanted == 0
        {
            tab.clear_diff();
            return true;
        }
        false
    }

    fn handle_handoff_outcome(&mut self, tab_index: usize, outcome: &Value) -> bool {
        let kind = outcome["kind"].as_str().unwrap_or("failed");
        let reason = proc::truncate_chars(outcome["reason"].as_str().unwrap_or_default(), 80);
        let (handoff, message, need_diff) = match kind {
            "sent" => (
                Some("sent".to_owned()),
                Some("Sent diff to ttt".to_owned()),
                false,
            ),
            "no_receiver" => (
                Some("no_receiver".to_owned()),
                Some("No ttt receiver; showing diff".to_owned()),
                true,
            ),
            "failed" => {
                let message = if reason.is_empty() {
                    "Handoff failed; showing diff".to_owned()
                } else {
                    format!("Handoff failed: {reason}; showing diff")
                };
                (Some("failed".to_owned()), Some(message), true)
            }
            "no_diff" => (None, Some("No diff hunks; showing diff".to_owned()), true),
            "too_large" => (None, Some("Diff too large".to_owned()), false),
            "invalid" => {
                let message = if reason.is_empty() {
                    "Invalid diff".to_owned()
                } else {
                    format!("Invalid diff: {reason}")
                };
                (None, Some(message), false)
            }
            _ => (None, Some("Handoff failed".to_owned()), false),
        };
        if let Some(tab) = self.tabs.get_mut(tab_index) {
            tab.handoff = handoff.clone();
            tab.message = message.clone();
        }
        if self.active_index() == Some(tab_index) {
            self.handoff = handoff;
            self.message = message;
        }
        if need_diff {
            self.force_diff_on(tab_index)
        } else {
            false
        }
    }

    fn queue_handoff(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        let Some(index) = self.active_index() else {
            return Err(Error::bad_request("no file is open"));
        };
        let tab = &self.tabs[index];
        if tab.is_image() {
            return Err(Error::bad_request("image tabs have no text diff"));
        }
        let path = tab.path.clone();
        let title = if tab.name.is_empty() {
            layout::basename(&path)
        } else {
            tab.name.clone()
        };
        let diff_base = tab.diff_base.clone();
        let target = HandoffTarget {
            tab_id: tab.id,
            tab_index: index,
            path: path.clone(),
        };
        let session_id = self.session_id.clone();
        let block_id = self.id.clone();
        let request_target = target.clone();
        let started = self.jobs.start(cx, "viewer_handoff", move || {
            let outcome = run_handoff(
                &session_id,
                &block_id,
                &title,
                &request_target.path,
                diff_base.as_deref(),
            );
            Ok(json!({
                "tab_id": request_target.tab_id,
                "tab_index": request_target.tab_index,
                "path": request_target.path,
                "outcome": outcome,
            }))
        });
        match started {
            Some(seq) => {
                self.text_jobs_pending = self.text_jobs_pending.saturating_add(1);
                self.pending_handoffs.insert(seq, target);
                if let Some(tab) = self.tabs.get_mut(index) {
                    tab.message = None;
                    tab.handoff = Some("queued".to_owned());
                }
                self.message = None;
                self.handoff = Some("queued".to_owned());
                cx.redraw();
                Ok(())
            }
            None => {
                if let Some(tab) = self.tabs.get_mut(index) {
                    tab.handoff = None;
                    tab.message = Some("Handoff failed: the worker is not running".to_owned());
                }
                self.handoff = None;
                self.message = Some("Handoff failed: the worker is not running".to_owned());
                cx.redraw();
                Err(Error::bad_request("the worker is not running"))
            }
        }
    }

    fn apply_load_result(&mut self, result: jobs::JobResult) -> Option<usize> {
        let index = self
            .tabs
            .iter()
            .position(|tab| tab.load_wanted == result.seq)?;
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.load_wanted = 0;
        }
        let path = self.tabs[index].path.clone();
        let active = index == self.active;
        let redraw = match result.result {
            Ok(value) if value["path"].as_str() == Some(path.as_str()) => {
                let lines: Vec<String> =
                    serde_json::from_value(value["lines"].clone()).unwrap_or_default();
                let truncated = value["truncated"].as_bool().unwrap_or(false);
                let bytes = value["bytes"].as_u64().unwrap_or(0) as usize;
                let markdown_doc = if value["markdown"].is_object() {
                    serde_json::from_value::<markdown::MarkdownDoc>(value["markdown"].clone()).ok()
                } else {
                    None
                };
                let highlight = if value["highlight"].is_object() {
                    serde_json::from_value::<highlight::Highlighted>(value["highlight"].clone())
                        .ok()
                } else {
                    None
                };
                {
                    let tab = &mut self.tabs[index];
                    tab.lines = lines;
                    tab.truncated = truncated;
                    tab.bytes = bytes;
                    tab.loaded = true;
                    tab.load_error = None;
                    tab.markdown_doc = markdown_doc;
                    tab.markdown_images = None;
                    tab.highlight = highlight;
                    let len = Self::content_len_for_tab(tab);
                    tab.scroll = tab.scroll.min(len.saturating_sub(1));
                    Self::apply_pending_line(tab);
                }
                active
            }
            Ok(_) => {
                if let Some(tab) = self.tabs.get_mut(index) {
                    tab.loaded = false;
                }
                false
            }
            Err(error) => {
                {
                    let tab = &mut self.tabs[index];
                    tab.lines.clear();
                    tab.highlight = None;
                    tab.markdown_doc = None;
                    tab.markdown_images = None;
                    tab.loaded = true;
                    tab.load_error = Some(error);
                    tab.truncated = false;
                    tab.bytes = 0;
                    tab.scroll = 0;
                    tab.pending_line = None;
                }
                active
            }
        };
        redraw.then_some(index)
    }

    fn apply_load(&mut self, result: jobs::JobResult, cx: &mut Cx<'_>) {
        let applied = self.apply_load_result(result).is_some();
        self.sync_markdown_images(cx);
        if applied {
            self.emit_file_changed(cx);
            cx.redraw();
        }
    }

    fn apply_diff(&mut self, result: jobs::JobResult, cx: &mut Cx<'_>) {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.diff_wanted == result.seq)
        else {
            return;
        };
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.diff_wanted = 0;
        }
        let path = self.tabs[index].path.clone();
        let active = index == self.active;
        if !self.tabs[index].diff {
            if let Some(tab) = self.tabs.get_mut(index) {
                tab.diff_loading = false;
            }
            return;
        }
        match result.result {
            Ok(value) if value["path"].as_str() == Some(path.as_str()) => {
                let text = value["text"].as_str().unwrap_or_default().to_owned();
                let truncated = value["truncated"].as_bool().unwrap_or(false);
                let stats = DiffStats {
                    files: value["files"].as_u64().unwrap_or(0) as usize,
                    added: value["added"].as_u64().unwrap_or(0) as usize,
                    removed: value["removed"].as_u64().unwrap_or(0) as usize,
                };
                let bytes = text.len();
                let doc = serde_json::from_value::<diff::DiffDoc>(value["parsed"].clone())
                    .ok()
                    .unwrap_or_else(|| diff::parse_diff(&text));
                {
                    let tab = &mut self.tabs[index];
                    tab.diff_text = Some(text);
                    tab.diff_doc = Some(doc);
                    tab.diff_error = None;
                    tab.diff_truncated = truncated;
                    tab.diff_loading = false;
                    tab.diff_stats = Some(stats);
                    let len = Self::content_len_for_tab(tab);
                    tab.scroll = tab.scroll.min(len.saturating_sub(1));
                }
                if active {
                    let payload = json!({
                        "path": path,
                        "ok": true,
                        "bytes": bytes,
                        "truncated": truncated,
                        "added": stats.added,
                        "removed": stats.removed,
                        "error": "",
                    });
                    cx.emit("diff_changed", payload);
                    cx.redraw();
                }
            }
            Ok(_) => {
                if let Some(tab) = self.tabs.get_mut(index) {
                    tab.diff_loading = false;
                }
            }
            Err(error) => {
                {
                    let tab = &mut self.tabs[index];
                    tab.diff_text = None;
                    tab.diff_doc = None;
                    tab.diff_error = Some(error.clone());
                    tab.diff_loading = false;
                    tab.diff_truncated = false;
                    tab.diff_stats = None;
                    tab.scroll = 0;
                }
                if active {
                    let payload = json!({
                        "path": path,
                        "ok": false,
                        "error": error,
                    });
                    cx.emit("diff_changed", payload);
                    cx.redraw();
                }
            }
        }
    }

    fn handoff_target_from_value(value: &Value) -> Option<HandoffTarget> {
        Some(HandoffTarget {
            tab_id: value.get("tab_id")?.as_u64()?,
            tab_index: value.get("tab_index").and_then(Value::as_u64).unwrap_or(0) as usize,
            path: value.get("path")?.as_str()?.to_owned(),
        })
    }

    fn find_handoff_tab(&self, target: &HandoffTarget) -> Option<usize> {
        let _ = target.tab_index;
        self.tabs
            .iter()
            .position(|tab| tab.id == target.tab_id && tab.path == target.path)
    }

    fn clear_queued_for_tab(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get_mut(index)
            && tab.handoff.as_deref() == Some("queued")
        {
            tab.handoff = None;
            tab.message = None;
        }
        if self.active_index() == Some(index) && self.handoff.as_deref() == Some("queued") {
            self.handoff = None;
            self.message = None;
        }
    }

    /// Applies a handoff job result only to the tab captured when its job
    /// started. Returns `None` when no target is known, or
    /// `Some(Some(index))` when the fallback needs a diff requested for that
    /// tab. `tab_index` is diagnostic only; id and path must still match.
    fn apply_handoff_result(&mut self, result: jobs::JobResult) -> Option<Option<usize>> {
        let captured = self.pending_handoffs.remove(&result.seq);
        let value_target = match &result.result {
            Ok(value) => Self::handoff_target_from_value(value),
            Err(_) => None,
        };
        let target = captured.or(value_target)?;
        let Some(index) = self.find_handoff_tab(&target) else {
            return Some(None);
        };
        let superseded_by_newer = self.pending_handoffs.iter().any(|(seq, pending)| {
            *seq > result.seq && pending.tab_id == target.tab_id && pending.path == target.path
        });
        if superseded_by_newer {
            return Some(None);
        }
        if result.seq < self.tabs[index].handoff_seq {
            self.clear_queued_for_tab(index);
            return Some(None);
        }
        self.tabs[index].handoff_seq = result.seq;
        self.clear_queued_for_tab(index);
        match result.result {
            Ok(value) => {
                let outcome = value.get("outcome").cloned().unwrap_or(Value::Null);
                let need_diff = self.handle_handoff_outcome(index, &outcome);
                Some(need_diff.then_some(index))
            }
            Err(error) => {
                let outcome = json!({"kind": "failed", "reason": error});
                let need_diff = self.handle_handoff_outcome(index, &outcome);
                Some(need_diff.then_some(index))
            }
        }
    }

    fn apply_handoff(&mut self, result: jobs::JobResult, cx: &mut Cx<'_>) {
        let Some(need_diff) = self.apply_handoff_result(result) else {
            return;
        };
        if let Some(index) = need_diff {
            self.request_diff(index, cx);
        }
        cx.redraw();
    }
}

fn load_diff(path: &str, base: Option<&str>) -> Result<Value, String> {
    let mut value = git::diff_for_path_with_base(path, base, git::MAX_DIFF_BYTES)?;
    let parsed = value
        .get("text")
        .and_then(Value::as_str)
        .map(diff::parse_diff);
    if let Some(doc) = parsed {
        value["parsed"] = serde_json::to_value(doc).unwrap_or(Value::Null);
    }
    Ok(value)
}

fn run_handoff(
    session_id: &str,
    block_id: &str,
    title: &str,
    path: &str,
    base: Option<&str>,
) -> Value {
    match git::handoff_patch(path, base, git::MAX_HANDOFF_PATCH_BYTES) {
        Ok(git::HandoffPatch::Patch(patch)) => {
            match handoff::try_handoff(session_id, block_id, title, path, &patch) {
                HandoffOutcome::Sent => json!({"kind": "sent"}),
                HandoffOutcome::NoReceiver => json!({"kind": "no_receiver"}),
                HandoffOutcome::TooLarge => json!({"kind": "too_large"}),
                HandoffOutcome::Invalid(reason) => {
                    json!({"kind": "invalid", "reason": reason})
                }
                HandoffOutcome::Failed(reason) => {
                    json!({"kind": "failed", "reason": reason})
                }
            }
        }
        Ok(git::HandoffPatch::NoDiff) => json!({"kind": "no_diff"}),
        Ok(git::HandoffPatch::TooLarge) => json!({"kind": "too_large"}),
        Err(error) => json!({"kind": "failed", "reason": error}),
    }
}

impl Block for Viewer {
    type Options = ViewerOptions;
    type State = ViewerState;

    fn spec() -> Spec {
        Spec::new(
            CREATOR,
            "Viewer",
            "Read text files and images in tabs with markdown preview, syntax highlighting, and git diffs.",
        )
        .options(json!({
            "root": {"type": "string", "description": "Base directory for relative paths."},
            "path": {"type": "string", "description": "File to open first."},
            "images": {
                "type": "boolean",
                "default": true,
                "description": "Render inline Markdown images. REX_ANIX_IMAGES=0 disables them."
            },
            "remote_images": {
                "type": "boolean",
                "default": true,
                "description": "Allow remote HTTP(S) Markdown images. REX_ANIX_REMOTE_IMAGES=0 disables them."
            },
        }))
        .open(json!([
            {"types": ["text/*"], "rank": "default", "many": true},
            {"types": ["image/*"], "rank": "default", "many": true}
        ]))
        .closing()
        .mouse_movement()
        .method(
            Method::new(
                "open",
                "Open items in tabs, or as a normal/preview tab. Item line is 1-based and clamped to the file.",
            )
                .args(json!({
                    "items": {"type": "array"},
                    "index": {"type": "integer"},
                    "mode": {"type": "string", "enum": ["tabs", "open", "preview"]},
                    "diff": {"type": "boolean"},
                    "diff_base": {"type": "string"},
                    "force": {"type": "boolean"},
                }))
                .returns_anything(),
        )
        .method(Method::new("current_file", "Describe the active tab.").returns_anything())
        .method(
            Method::new("show_diff", "Show or hide the git diff for the active tab.")
                .args(json!({"on": {"type": "boolean"}}))
                .returns_anything(),
        )
        .method(
            Method::new("line_range", "Return a range of loaded source lines.")
                .args(json!({
                    "start": {"type": "integer"},
                    "end": {"type": "integer"},
                    "count": {"type": "integer"},
                }))
                .returns_anything(),
        )
        .method(
            Method::new("select_tab", "Select a tab by index.")
                .args(json!({"index": {"type": "integer"}}))
                .returns_anything(),
        )
        .method(Method::new("close_preview", "Close the preview tab, if any.").returns_anything())
        .method(Method::new("next_tab", "Select the next tab.").returns_anything())
        .method(Method::new("prev_tab", "Select the previous tab.").returns_anything())
        .method(
            Method::new(
                "handoff_diff",
                "Send the active file's diff to ttt through the structured handoff.",
            )
            .returns_anything(),
        )
        .event(
            "file_changed",
            json!({
                "path": {"type": "string"},
                "loaded": {"type": "boolean"},
                "lines": {"type": "integer"},
                "truncated": {"type": "boolean"},
                "error": {"type": "string"},
                "image": {"type": "boolean"},
                "kind": {"type": "string"},
                "width": {"type": "integer"},
                "height": {"type": "integer"},
                "format": {"type": "string"},
                "frames": {"type": "integer"},
                "animated": {"type": "boolean"},
            }),
        )
        .event(
            "diff_changed",
            json!({
                "path": {"type": "string"},
                "ok": {"type": "boolean"},
                "bytes": {"type": "integer"},
                "truncated": {"type": "boolean"},
                "added": {"type": "integer"},
                "removed": {"type": "integer"},
                "error": {"type": "string"},
            }),
        )
        .event(
            "tabs_changed",
            json!({
                "tab_count": {"type": "integer"},
                "tab_index": {"type": "integer"},
                "path": {"type": "string"},
                "name": {"type": "string"},
                "preview": {"type": "boolean"},
                "markdown": {"type": "boolean"},
                "image": {"type": "boolean"},
                "kind": {"type": "string"},
                "tabs": {"type": "array"},
            }),
        )
    }

    fn new(
        options: ViewerOptions,
        saved: Option<ViewerState>,
        cx: &mut Cx<'_>,
    ) -> Result<Self, Error> {
        let ViewerOptions {
            root,
            path,
            images,
            remote_images,
        } = options;
        let images_on = images_enabled(images);
        let remote_on = images_on && remote_images_enabled(remote_images);
        let ViewerState {
            path: saved_path,
            scroll: saved_scroll,
            diff: saved_diff,
            tabs: saved_tabs,
            active_tab,
        } = saved.unwrap_or_default();
        let id = cx.id().to_owned();
        jobs::register(&id);
        let epoch = imaging::register(&id);
        let fetch_epoch = fetch::register(&id);
        let mut tabs = Vec::new();
        let mut next_id = 0u64;
        let resolved_root = root.clone();
        for state in saved_tabs {
            let TabState {
                path: tab_path,
                name: tab_name,
                kind: tab_kind,
                scroll,
                diff,
                markdown,
                preview,
                diff_base,
                image_view,
            } = state;
            if tab_path.trim().is_empty() {
                continue;
            }
            next_id = next_id.wrapping_add(1);
            let resolved = resolve_path(resolved_root.as_deref(), &tab_path);
            let name = if tab_name.trim().is_empty() {
                layout::basename(&resolved)
            } else {
                tab_name
            };
            let kind = normalize_kind(&tab_kind, &resolved);
            let mut tab = Tab::fresh(
                next_id, resolved, name, kind, scroll, diff, markdown, preview,
            );
            if !tab.is_image() {
                tab.diff_base = diff_base;
            }
            if tab.is_image()
                && let Some(view) = image_view
                && let Some(image) = tab.image.as_mut()
            {
                image.view = ImageView::from(view);
            }
            tabs.push(tab);
        }
        if tabs.is_empty()
            && let Some(raw) = path.or(saved_path)
        {
            next_id = next_id.wrapping_add(1);
            let resolved = resolve_path(resolved_root.as_deref(), &raw);
            let name = layout::basename(&resolved);
            let kind = normalize_kind("", &resolved);
            let markdown = is_markdown_path(&resolved);
            tabs.push(Tab::fresh(
                next_id,
                resolved,
                name,
                kind,
                saved_scroll,
                saved_diff,
                markdown,
                false,
            ));
        }
        let active = if tabs.is_empty() {
            0
        } else {
            active_tab.min(tabs.len() - 1)
        };
        let mut viewer = Self {
            id,
            session_id: cx.session_id().to_owned(),
            root,
            tabs,
            active,
            message: None,
            handoff: None,
            next_tab_id: next_id,
            pending_handoffs: BTreeMap::new(),
            jobs: Jobs::default(),
            text_jobs_pending: 0,
            epoch,
            image_jobs: ImageJobs::new(epoch),
            next_image_generation: 0,
            fetch_epoch,
            fetch_jobs: FetchJobs::new(fetch_epoch),
            next_image_stream: 0,
            images_enabled: images_on,
            remote_images_enabled: remote_on,
            room: None,
            shown: true,
            closed: false,
            image_drag: None,
        };
        if let Some(index) = viewer.active_index() {
            viewer.ensure_load(index, cx);
            if viewer.tabs[index].diff && !viewer.tabs[index].is_image() {
                viewer.ensure_diff(index, cx);
            }
        }
        viewer.sync_image_focus(cx);
        viewer.schedule_wake(cx);
        Ok(viewer)
    }

    fn state(&self) -> ViewerState {
        let active = self.active_tab();
        ViewerState {
            path: active.map(|tab| tab.path.clone()),
            scroll: active.map(|tab| tab.scroll).unwrap_or(0),
            diff: active.is_some_and(|tab| tab.diff),
            tabs: self
                .tabs
                .iter()
                .map(|tab| TabState {
                    path: tab.path.clone(),
                    name: tab.name.clone(),
                    kind: tab.kind.clone(),
                    scroll: tab.scroll,
                    diff: tab.diff,
                    markdown: tab.markdown,
                    preview: tab.preview,
                    diff_base: tab.diff_base.clone(),
                    image_view: tab.image.as_ref().map(|img| ImageViewState::from(img.view)),
                })
                .collect(),
            active_tab: if self.tabs.is_empty() { 0 } else { self.active },
        }
    }

    fn draw(&self, buffer: &mut Buffer) {
        self.draw_impl(buffer, false, self.room);
    }

    fn draw_room(&self, buffer: &mut Buffer, room: Room) {
        self.draw_impl(buffer, false, Some(room));
    }

    fn draw_screen(&self, buffer: &mut Buffer) {
        self.draw_impl(buffer, true, self.room);
    }

    /// The rendered pixels come from the latest `resized` room; the placement
    /// area is fitted to the aspect of this room's content rect.
    fn picture(&self, room: Room) -> Option<Picture> {
        let tab = self.active_tab()?;
        let img = tab.image.as_ref()?;
        if !matches!(img.status, image_tab::ImageStatus::Ready) {
            return None;
        }
        let frame = img.current_frame()?;
        let layout = image_tab::viewer_layout(room.columns, room.rows, self.tabs.len(), true);
        let content = layout.content?;
        let area = image_tab::fit_picture_area(
            content,
            room.cell_width,
            room.cell_height,
            frame.width,
            frame.height,
        )?;
        Some(Picture::from_rgb(
            area,
            frame.width,
            frame.height,
            frame.rgb.clone(),
        ))
    }

    fn graphics(&self, room: Room) -> Option<Graphics> {
        if !self.images_enabled {
            return None;
        }
        let tab = self.active_tab()?;
        if !Self::markdown_tab_eligible(tab) {
            return None;
        }
        let doc = tab.markdown_doc.as_ref()?;
        let states = tab.markdown_images.as_ref()?;
        if room.columns == 0
            || room.rows == 0
            || room.cell_width == 0
            || room.cell_height == 0
        {
            return None;
        }
        let viewer_layout =
            image_tab::viewer_layout(room.columns, room.rows, self.tabs.len(), false);
        let content_start = viewer_layout.content_start;
        let content_rows = room.rows.saturating_sub(content_start);
        if content_rows == 0 {
            return None;
        }
        let layout = markdown_images::MarkdownLayout::compute(doc, Some(states));
        let mut images = Vec::new();
        let mut placements = Vec::new();
        for slot in states.slots.values() {
            if !matches!(slot.status, markdown_images::InlineStatus::Ready) {
                continue;
            }
            let Some(rendered) = slot.rendered.as_ref() else {
                continue;
            };
            let Some(rgba) = slot.rendered_frame() else {
                continue;
            };
            if rendered.width == 0 || rendered.height == 0 {
                continue;
            }
            let expected = (rendered.width as usize)
                .checked_mul(rendered.height as usize)
                .and_then(|pixels| pixels.checked_mul(4));
            if expected != Some(rgba.len()) {
                continue;
            }
            let Ok(image_id) = u32::try_from(slot.id.saturating_add(1)) else {
                continue;
            };
            images.push(GraphicImage {
                id: image_id,
                version: slot.rendered_version,
                width: rendered.width,
                height: rendered.height,
                rgba: rgba.clone(),
            });
            if let Some(slot_layout) = slot.layout
                && rendered.width == slot_layout.width_px
                && rendered.height == slot_layout.height_px
                && let Some(area) = layout.placement_area(
                    slot.id,
                    tab.scroll,
                    content_start,
                    room.columns,
                    content_rows,
                )
            {
                placements.push(Placement {
                    image: image_id,
                    placement: image_id,
                    area,
                    z: -1,
                });
            }
        }
        if images.is_empty() {
            return None;
        }
        Some(Graphics { images, placements })
    }

    fn resized(&mut self, room: Room, cx: &mut Cx<'_>) {
        self.room = Some(room);
        for tab in &mut self.tabs {
            if let Some(img) = tab.image.as_mut() {
                img.room = Some(room);
            }
        }
        self.sync_image_focus(cx);
        self.sync_markdown_images(cx);
        self.schedule_wake(cx);
    }

    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        let result = self.call_inner(method, args, cx);
        // Read-only inspection calls must not postpone an already armed wake
        // timer; polling `current_file` while a fetch/render is pending would
        // otherwise keep pushing the POLL timer forward.
        if !matches!(method, "current_file" | "line_range") {
            self.schedule_wake(cx);
        }
        result
    }

    fn wake(&mut self, cx: &mut Cx<'_>) {
        let now = Instant::now();
        let results = jobs::take_results(&self.id);
        for result in results {
            self.jobs.finish();
            self.text_jobs_pending = self.text_jobs_pending.saturating_sub(1);
            match result.tag {
                "viewer_load" => self.apply_load(result, cx),
                "viewer_diff" => self.apply_diff(result, cx),
                "viewer_handoff" => self.apply_handoff(result, cx),
                "viewer_open_opener" => match result.result {
                    Ok(_) => {
                        if self.message.take().is_some() {
                            cx.redraw();
                        }
                    }
                    Err(error) => {
                        log::line(&format!("{}: open opener: {error}", self.id));
                        self.message = Some(format!(
                            "open failed: {}",
                            proc::truncate_chars(&error, 120)
                        ));
                        cx.redraw();
                    }
                },
                _ => {}
            }
        }
        let mut markdown_changed = self.enforce_markdown_budget();
        let fetch_outcomes = fetch::take_results(&self.id, self.fetch_epoch);
        for outcome in fetch_outcomes {
            self.fetch_jobs.finish();
            if self.apply_markdown_fetch_outcome(&outcome) {
                markdown_changed = true;
            }
        }
        enum ImageOutcome {
            Image(imaging::Outcome),
            Graphic(imaging::GraphicOutcome),
        }
        let mut combined: Vec<(u64, ImageOutcome)> =
            imaging::take_results(&self.id, self.epoch)
                .into_iter()
                .map(|outcome| (outcome.seq, ImageOutcome::Image(outcome)))
                .collect();
        combined.extend(
            imaging::take_graphic_results(&self.id, self.epoch)
                .into_iter()
                .map(|outcome| (outcome.seq, ImageOutcome::Graphic(outcome))),
        );

        combined.sort_by_key(|(seq, _)| *seq);
        for (_, outcome) in combined {
            self.image_jobs.finish();
            match outcome {
                ImageOutcome::Image(outcome) => self.apply_image_outcome(outcome, cx),
                ImageOutcome::Graphic(outcome) => {
                    if self.apply_markdown_graphic_outcome(&outcome) {
                        markdown_changed = true;
                    }
                }
            }
        }
        markdown_changed |= self.enforce_markdown_budget();
        self.process_image_retry(now, cx);
        self.sync_image_focus(cx);
        self.advance_image_animation(now, cx);
        self.advance_markdown_animation(now, cx);
        self.sync_markdown_images(cx);
        if markdown_changed {
            cx.redraw();
        }
        self.schedule_wake(cx);
    }

    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        self.handle_event(event, cx);
        self.schedule_wake(cx);
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        jobs::unregister(&self.id);
        imaging::unregister(&self.id);
        fetch::unregister(&self.id);
    }
}

impl Viewer {
    fn draw_impl(&self, buffer: &mut Buffer, screen: bool, terminal_room: Option<Room>) {
        let area = buffer.area;
        if area.height == 0 {
            return;
        }
        let tab_count = self.tabs.len();
        let active_is_image = self.active_tab().is_some_and(Tab::is_image);
        let layout = image_tab::viewer_layout(area.width, area.height, tab_count, active_is_image);
        let show_tabbar = layout.show_tabbar;
        let mut header = match self.active_tab() {
            Some(tab) => {
                let mut header = format!(" Viewer  {}", tab.name);
                if tab.preview {
                    header.push_str("  (preview)");
                }
                if tab_count > 1 {
                    header.push_str(&format!("  {}/{}", self.active + 1, tab_count));
                }
                if let Some(img) = &tab.image {
                    if let Some(meta) = &img.meta {
                        header.push_str(&format!(
                            "  [image {} {}x{}",
                            meta.format, meta.width, meta.height
                        ));
                        if meta.frames > 1 {
                            header.push_str(&format!(", {} frames", meta.frames));
                        }
                        if meta.animated {
                            header.push_str(" animated");
                        }
                        header.push(']');
                    } else if img.error().is_some() {
                        header.push_str("  [image error]");
                    } else {
                        header.push_str("  [image loading…]");
                    }
                } else {
                    if tab.is_markdown() {
                        if tab.markdown {
                            header.push_str("  [markdown]");
                            if let Some(summary) = tab
                                .markdown_images
                                .as_ref()
                                .and_then(|state| state.summary())
                            {
                                header.push_str(&format!("  [{summary}]"));
                            }
                        } else {
                            header.push_str("  [markdown source]");
                        }
                    }
                    if !tab.loaded && tab.load_error.is_none() {
                        header.push_str("  (loading…)");
                    }
                    if tab.truncated {
                        header.push_str("  (truncated)");
                    }
                    if tab.diff {
                        header.push_str("  [diff");
                        if tab.diff_loading {
                            header.push_str(" loading…");
                        } else if let Some(stats) = tab.diff_stats {
                            header.push_str(&format!(" +{} -{}", stats.added, stats.removed));
                        } else if tab.diff_error.is_some() {
                            header.push_str(" error");
                        }
                        if tab.diff_truncated {
                            header.push_str(" truncated");
                        }
                        header.push(']');
                    }
                }
                header
            }
            None => " Viewer — no file".to_owned(),
        };
        if let Some(message) = &self.message {
            header.push_str(&format!("  {message}"));
        }
        buffer.set_string(0, 0, &header, Style::default().add_modifier(Modifier::BOLD));

        if show_tabbar {
            let width = area.width;
            let mut x = 0u16;
            for (index, tab) in self.tabs.iter().enumerate() {
                if x >= width {
                    break;
                }
                let (label, style) = Self::tab_label(tab, index, index == self.active);
                let (next, _) =
                    buffer.set_stringn(x, 1, &label, width.saturating_sub(x) as usize, style);
                x = next;
            }
        }
        let content_start = layout.content_start;

        if let Some(tab) = self.active_tab()
            && let Some(img) = &tab.image
        {
            if let Some(y) = layout.status_y
                && y < area.height
            {
                let status = img.status_line();
                buffer.set_stringn(
                    0,
                    y,
                    &status,
                    usize::from(area.width),
                    Style::default().add_modifier(Modifier::DIM),
                );
            }
            let Some(content) = layout.content else {
                return;
            };
            let ready = matches!(img.status, image_tab::ImageStatus::Ready)
                && terminal_room
                    .or(self.room)
                    .or(img.room)
                    .is_some_and(|room| room.cell_width > 0 && room.cell_height > 0)
                && img.current_frame().is_some();
            if ready && !screen {
                // The terminal paints the Picture behind these cells. Leave them
                // with the default style and no background.
                return;
            }
            draw_image_fallback(buffer, content, tab, img, screen);
            return;
        }

        if area.height <= content_start {
            return;
        }
        let visible = usize::from(area.height - content_start);
        let row = |line: usize| content_start + line as u16;

        if self.tabs.is_empty() {
            buffer.set_string(
                0,
                content_start,
                " No file open",
                Style::default().add_modifier(Modifier::DIM),
            );
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };

        if tab.diff {
            if tab.diff_loading && tab.diff_doc.is_none() && tab.diff_text.is_none() {
                buffer.set_string(
                    0,
                    content_start,
                    " Loading diff…",
                    Style::default().add_modifier(Modifier::DIM),
                );
                return;
            }
            if let Some(error) = &tab.diff_error {
                buffer.set_string(
                    0,
                    content_start,
                    &format!(" Diff error: {error}"),
                    Style::default().fg(Color::Red),
                );
                return;
            }
            let Some(doc) = &tab.diff_doc else {
                buffer.set_string(
                    0,
                    content_start,
                    if tab.diff_text.is_some() {
                        " No changes"
                    } else {
                        " No diff"
                    },
                    Style::default().add_modifier(Modifier::DIM),
                );
                return;
            };
            if doc.rows.is_empty() {
                buffer.set_string(
                    0,
                    content_start,
                    if tab.diff_text.is_some() {
                        " No changes"
                    } else {
                        " No diff"
                    },
                    Style::default().add_modifier(Modifier::DIM),
                );
                return;
            }
            let number_width = doc.max_line.max(1).to_string().len().max(3);
            let offset = tab.scroll.min(doc.rows.len().saturating_sub(1));
            for line in 0..visible {
                let index = offset + line;
                let Some(gutter) = doc.rows.get(index) else {
                    break;
                };
                let y = row(line);
                match gutter.kind {
                    diff::DiffKind::FileHeader
                    | diff::DiffKind::Hunk
                    | diff::DiffKind::Meta
                    | diff::DiffKind::Truncated => {
                        let style = diff::row_style(gutter.kind, &gutter.text).to_ratatui();
                        buffer.set_string(0, y, &gutter.text, style);
                    }
                    _ => {
                        let old = gutter
                            .old
                            .map(|value| value.to_string())
                            .unwrap_or_default();
                        let new = gutter
                            .new
                            .map(|value| value.to_string())
                            .unwrap_or_default();
                        let prefix =
                            format!("{:>width$} {:>width$} │ ", old, new, width = number_width);
                        buffer.set_string(
                            0,
                            y,
                            &prefix,
                            Style::default().add_modifier(Modifier::DIM),
                        );
                        let x = prefix.chars().count() as u16;
                        if x < area.width {
                            let style = diff::row_style(gutter.kind, &gutter.text).to_ratatui();
                            buffer.set_stringn(
                                x,
                                y,
                                &gutter.text,
                                usize::from(area.width - x),
                                style,
                            );
                        }
                    }
                }
            }
            return;
        }

        if let Some(error) = &tab.load_error {
            buffer.set_string(
                0,
                content_start,
                &format!(" Cannot open: {error}"),
                Style::default().fg(Color::Red),
            );
            return;
        }
        if !tab.loaded {
            buffer.set_string(
                0,
                content_start,
                " Loading…",
                Style::default().add_modifier(Modifier::DIM),
            );
            return;
        }
        if tab.markdown
            && tab.is_markdown()
            && let Some(doc) = &tab.markdown_doc
        {
            if doc.lines.is_empty() {
                buffer.set_string(
                    0,
                    content_start,
                    " (empty)",
                    Style::default().add_modifier(Modifier::DIM),
                );
                return;
            }
            let states = tab.markdown_images.as_ref();
            let layout = markdown_images::MarkdownLayout::compute(doc, states);
            let offset = tab.scroll.min(layout.content_len.saturating_sub(1));
            for line in 0..visible {
                let index = offset + line;
                let Some(display) = layout.rows.get(index) else {
                    break;
                };
                let y = row(line);
                match display {
                    markdown_images::LayoutRow::Doc { line: doc_line } => {
                        if area.width > 1
                            && let Some(styled) = doc.lines.get(*doc_line)
                        {
                            style::draw_line(buffer, 1, y, styled, area.width - 1);
                        }
                    }
                    markdown_images::LayoutRow::Placeholder { text, .. } => {
                        draw_dim_markdown_text(
                            buffer,
                            1,
                            y,
                            text,
                            area.width.saturating_sub(1),
                        );
                    }
                    markdown_images::LayoutRow::Reserved { id, row: row_offset } => {
                        let Some(slot) = states.and_then(|states| states.slots.get(id)) else {
                            continue;
                        };
                        if screen {
                            if *row_offset == 0 {
                                let caption = slot.caption_text();
                                draw_dim_markdown_text(
                                    buffer,
                                    1,
                                    y,
                                    &caption,
                                    area.width.saturating_sub(1),
                                );
                            }
                        } else if !layout.slot_fully_visible(*id, offset, visible) {
                            let first_visible_row = layout
                                .slot_display_lines
                                .get(id)
                                .map(|slot| slot.display_line.max(offset));
                            if first_visible_row == Some(index) {
                                let text = format!("[image: {}]", slot.alt);
                                draw_dim_markdown_text(
                                    buffer,
                                    1,
                                    y,
                                    &text,
                                    area.width.saturating_sub(1),
                                );
                            }
                        }
                    }
                }
            }
            return;
        }
        if tab.lines.is_empty() {
            buffer.set_string(
                0,
                content_start,
                " (empty)",
                Style::default().add_modifier(Modifier::DIM),
            );
            return;
        }
        let width = tab.lines.len().max(1).to_string().len();
        let offset = tab.scroll.min(tab.lines.len().saturating_sub(1));
        for line in 0..visible {
            let index = offset + line;
            let Some(text) = tab.lines.get(index) else {
                break;
            };
            let y = row(line);
            let number = format!("{:>width$}", index + 1);
            buffer.set_string(0, y, &number, Style::default().add_modifier(Modifier::DIM));
            let x = (width + 2) as u16;
            if x < area.width {
                if let Some(highlighted) = &tab.highlight
                    && let Some(styled) = highlighted.lines.get(index)
                {
                    style::draw_line(buffer, x, y, styled, area.width - x);
                } else {
                    buffer.set_string(x, y, text, Style::default());
                }
            }
        }
    }

    fn call_inner(
        &mut self,
        method: &str,
        args: Value,
        cx: &mut Cx<'_>,
    ) -> Result<Value, Error> {
        match method {
            "open" => {
                let Some(index) = self.apply_open(&args)? else {
                    return Ok(json!({"declined": true}));
                };
                if let Some(tab) = self.tabs.get_mut(index) {
                    tab.message = None;
                    tab.handoff = None;
                }
                self.message = None;
                self.handoff = None;
                self.ensure_load(index, cx);
                self.ensure_diff(index, cx);
                self.sync_image_focus(cx);
                self.sync_markdown_images(cx);
                self.emit_tabs_changed(cx);
                if self.tabs.get(index).is_some_and(|tab| tab.loaded) {
                    self.emit_file_changed(cx);
                }
                cx.redraw();
                Ok(json!({}))
            }
            "current_file" => Ok(self.selection_payload()),
            "show_diff" => {
                let Some(index) = self.active_index() else {
                    return Err(Error::bad_request("no file is open"));
                };
                let on = args.get("on").and_then(Value::as_bool).unwrap_or(true);
                self.set_diff(index, on, cx);
                let path = self.active_path().unwrap_or_default();
                let pending = self
                    .tabs
                    .get(index)
                    .is_some_and(|tab| tab.diff && tab.diff_loading);
                Ok(json!({
                    "path": path,
                    "diff": on,
                    "pending": pending,
                }))
            }
            "line_range" => Ok(self.line_range(&args)),
            "select_tab" => {
                let index = args
                    .get("index")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| Error::bad_request("index must be a non-negative integer"))?
                    as usize;
                if index >= self.tabs.len() {
                    return Err(Error::bad_request(format!("index {index} is outside tabs")));
                }
                self.select_and_emit(index, cx);
                Ok(self.selection_payload())
            }
            "close_preview" => Ok(self.close_preview(cx)),
            "next_tab" => {
                if self.tabs.is_empty() {
                    return Err(Error::bad_request("no tabs are open"));
                }
                let next = self.step_index(1).unwrap_or(0);
                self.select_and_emit(next, cx);
                Ok(self.selection_payload())
            }
            "prev_tab" => {
                if self.tabs.is_empty() {
                    return Err(Error::bad_request("no tabs are open"));
                }
                let prev = self.step_index(-1).unwrap_or(0);
                self.select_and_emit(prev, cx);
                Ok(self.selection_payload())
            }
            "handoff_diff" => {
                self.queue_handoff(cx)?;
                Ok(json!({"queued": true}))
            }
            _ => Err(Error::method_not_found(method)),
        }
    }

    fn handle_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        match event {
            Event::Shown(shown) => {
                self.shown = shown;
                if !shown {
                    self.image_drag = None;
                }
                self.update_auto_hidden(cx);
                cx.redraw();
                return;
            }
            Event::Closed(closed) => {
                self.closed = closed;
                self.image_drag = None;
                self.update_auto_hidden(cx);
                cx.redraw();
                return;
            }
            Event::Mouse(mouse) => {
                self.handle_mouse(mouse, cx);
                return;
            }
            Event::Key(key) => {
                if !key.is_down() {
                    return;
                }
                let name = key.name();
                if name.len() == 1
                    && let Some(digit) = name
                        .chars()
                        .next()
                        .and_then(|ch| ch.to_digit(10))
                        .filter(|digit| (1..=9).contains(digit))
                {
                    let index = digit as usize - 1;
                    if index < self.tabs.len() {
                        self.select_and_emit(index, cx);
                    }
                    return;
                }
                match name.as_str() {
                    "e" | "enter" => {
                        self.open_in_opener(cx);
                        return;
                    }
                    "]" | "tab" => {
                        if let Some(index) = self.step_index(1) {
                            self.select_and_emit(index, cx);
                        }
                        return;
                    }
                    "[" | "shift+tab" => {
                        if let Some(index) = self.step_index(-1) {
                            self.select_and_emit(index, cx);
                        }
                        return;
                    }
                    "}" => {
                        if let Some(index) = self.tabs.len().checked_sub(1) {
                            self.select_and_emit(index, cx);
                        }
                        return;
                    }
                    "{" => {
                        self.select_and_emit(0, cx);
                        return;
                    }
                    _ => {}
                }
                if self.active_index().is_some_and(|index| self.tabs[index].is_image()) {
                    match name.as_str() {
                        "f" => self.image_fit(cx),
                        "+" | "=" => self.image_zoom(image_tab::ZOOM_STEP, cx),
                        "-" | "_" => self.image_zoom(1.0 / image_tab::ZOOM_STEP, cx),
                        "r" => self.image_rotate(90, cx),
                        "R" | "shift+r" | "shift+key_r" => self.image_rotate(270, cx),
                        "arrow_left" | "h" => self.image_pan(-1.0, 0.0, cx),
                        "arrow_right" | "l" => self.image_pan(1.0, 0.0, cx),
                        "arrow_up" | "k" => self.image_pan(0.0, -1.0, cx),
                        "arrow_down" | "j" => self.image_pan(0.0, 1.0, cx),
                        "space" | " " => self.image_toggle_pause(cx),
                        "ctrl+key_r" | "ctrl+r" => self.reload_active(cx),
                        _ => {}
                    }
                    return;
                }
                match name.as_str() {
                    "j" | "arrow_down" => self.scroll_by(1, cx),
                    "k" | "arrow_up" => self.scroll_by(-1, cx),
                    "page_down" | "space" | " " => self.scroll_by(10, cx),
                    "page_up" => self.scroll_by(-10, cx),
                    "g" | "home" => self.scroll_to(0, cx),
                    "G" | "end" => {
                        let target = self.content_len().saturating_sub(1);
                        self.scroll_to(target, cx);
                    }
                    "d" => self.toggle_diff(cx),
                    "D" | "shift+d" | "shift+key_d" => {
                        let _ = self.queue_handoff(cx);
                    }
                    "m" => self.toggle_markdown(cx),
                    "r" | "ctrl+key_r" | "ctrl+r" => self.reload_active(cx),
                    "]" | "tab" => {
                        if let Some(index) = self.step_index(1) {
                            self.select_and_emit(index, cx);
                        }
                    }
                    "[" | "shift+tab" => {
                        if let Some(index) = self.step_index(-1) {
                            self.select_and_emit(index, cx);
                        }
                    }
                    "}" => {
                        if let Some(index) = self.tabs.len().checked_sub(1) {
                            self.select_and_emit(index, cx);
                        }
                    }
                    "{" => self.select_and_emit(0, cx),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn draw_dim_markdown_text(buffer: &mut Buffer, x: u16, y: u16, text: &str, width: u16) {
    if width == 0 {
        return;
    }
    buffer.set_stringn(
        x,
        y,
        text,
        usize::from(width),
        Style::default().add_modifier(Modifier::DIM),
    );
}

/// Drops pixels, metadata and in-flight requests for an Image tab that is not
/// focused. The view transform and pause flag are kept; switching back
/// submits a fresh render.
fn deactivate_image_tab(img: &mut image_tab::ImageTab) {
    if img.rendered.is_none()
        && img.rendered_view.is_none()
        && img.requested.is_none()
        && img.meta.is_none()
        && matches!(img.status, image_tab::ImageStatus::Loading)
        && img.next_frame_due.is_none()
        && img.retry_due.is_none()
    {
        return;
    }
    img.rendered = None;
    img.rendered_view = None;
    img.requested = None;
    img.meta = None;
    img.frame = 0;
    img.next_frame_due = None;
    img.retry_due = None;
    img.status = image_tab::ImageStatus::Loading;
}

fn draw_image_fallback(
    buffer: &mut Buffer,
    content: rex_block::ratatui::layout::Rect,
    tab: &Tab,
    img: &image_tab::ImageTab,
    screen: bool,
) {
    let dim = Style::default().add_modifier(Modifier::DIM);
    let red = Style::default().fg(Color::Red);
    let mut lines: Vec<(String, Style)> = Vec::new();
    match &img.status {
        image_tab::ImageStatus::Error(error) => {
            lines.push((format!(" Image error: {error}"), red));
            lines.push((format!(" File: {}", tab.path), dim));
            lines.push((
                " Controls: ctrl+r reload  f fit  +/- zoom  r/R rotate  arrows/hjkl pan".to_owned(),
                dim,
            ));
        }
        image_tab::ImageStatus::Loading => {
            lines.push((" Loading image…".to_owned(), dim));
            lines.push((format!(" File: {}", tab.path), dim));
            if screen {
                lines.push((
                    " Controls: ctrl+r reload  f fit  +/- zoom  r/R rotate  arrows/hjkl pan"
                        .to_owned(),
                    dim,
                ));
            }
        }
        image_tab::ImageStatus::Ready => {
            if let Some(meta) = &img.meta {
                let mut summary = format!(
                    " Image: {}  {}x{}  {}",
                    tab.name, meta.width, meta.height, meta.format
                );
                if meta.frames > 1 {
                    summary.push_str(&format!("  {} frames", meta.frames));
                }
                if meta.animated {
                    summary.push_str("  animated");
                }
                lines.push((summary, Style::default()));
            } else {
                lines.push((format!(" Image: {}", tab.name), Style::default()));
            }
            lines.push((format!(" File: {}", tab.path), dim));
            let total = img
                .rendered
                .as_ref()
                .map(|rendered| rendered.frames.len().max(1))
                .unwrap_or(1);
            lines.push((
                format!(
                    " View: zoom {:.2}x  angle {}°  center ({:.2}, {:.2})  frame {}/{}",
                    img.view.zoom,
                    img.view.angle,
                    img.view.center_x,
                    img.view.center_y,
                    (img.frame % total) + 1,
                    total
                ),
                dim,
            ));
            if screen {
                lines.push((format!(" Status: {}", img.status_line()), dim));
                lines.push((
                    " Controls: ctrl+r reload  f fit  +/- zoom  r/R rotate  arrows/hjkl pan  space pause"
                        .to_owned(),
                    dim,
                ));
            }
        }
    }
    for (index, (text, style)) in lines.into_iter().enumerate() {
        if index >= usize::from(content.height) {
            break;
        }
        let y = content.y.saturating_add(index as u16);
        if y >= buffer.area.height {
            break;
        }
        buffer.set_stringn(
            content.x,
            y,
            &text,
            usize::from(content.width),
            style,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;
    use rex_block::Plugin;
    use rex_block::testing::{Pane, Rex};

    // The testing harness gives every Rex instance the same block ids; the
    // plugin worker registries are process-global, so image tests serialize.
    static IMAGE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn write_png(
        path: &std::path::Path,
        width: u32,
        height: u32,
        color: impl Fn(u32, u32) -> [u8; 3],
    ) {
        use image::ImageEncoder as _;
        let mut image = image::RgbImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = image::Rgb(color(x, y));
        }
        let file = File::create(path).unwrap();
        image::codecs::png::PngEncoder::new(file)
            .write_image(
                image.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
    }

    fn write_rgba_png(
        path: &std::path::Path,
        width: u32,
        height: u32,
        color: impl Fn(u32, u32) -> [u8; 4],
    ) {
        use image::ImageEncoder as _;
        let mut image = image::RgbaImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = image::Rgba(color(x, y));
        }
        let file = File::create(path).unwrap();
        image::codecs::png::PngEncoder::new(file)
            .write_image(
                image.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
    }

    fn open_markdown_pane(
        rex: &Rex,
        dir: &std::path::Path,
        markdown: &std::path::Path,
    ) -> Pane {
        rex.open(
            CREATOR,
            json!({
                "root": dir.to_str().unwrap(),
                "path": markdown.to_str().unwrap(),
            }),
        )
    }

    fn upload_count(pane: &Pane) -> usize {
        pane.graphics_commands()
            .into_iter()
            .filter(|command| command.keys.contains("a=t"))
            .count()
    }

    fn placement_count(pane: &Pane) -> usize {
        pane.graphics().map_or(0, |graphics| graphics.placements.len())
    }

    fn first_graphics_pixel(pane: &Pane) -> Option<[u8; 4]> {
        let graphics = pane.graphics()?;
        let image = graphics.images.first()?;
        let bytes = image.rgba.get(0..4)?;
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    fn wait_auto_hidden(pane: &Pane, hidden: bool) {
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let current = pane.call("current_file", json!({})).unwrap();
            if current["auto_hidden"] == hidden {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "auto_hidden never became {hidden}: {current}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn screen_lines(pane: &Pane) -> Vec<String> {
        let screen = pane
            .call("screen", json!({"columns": 80, "rows": 24}))
            .unwrap();
        serde_json::from_value(screen["lines"].clone()).unwrap()
    }

    fn write_gif_sized(
        path: &std::path::Path,
        width: u32,
        height: u32,
        frames: &[([u8; 3], u32)],
    ) {
        let file = File::create(path).unwrap();
        let mut encoder = image::codecs::gif::GifEncoder::new(file);
        encoder.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
        for (rgb, delay_ms) in frames {
            let image = image::RgbaImage::from_pixel(
                width,
                height,
                image::Rgba([rgb[0], rgb[1], rgb[2], 255]),
            );
            let frame = image::Frame::from_parts(
                image,
                0,
                0,
                image::Delay::from_numer_denom_ms(*delay_ms, 1),
            );
            encoder.encode_frame(frame).unwrap();
        }
    }

    fn write_gif(path: &std::path::Path, frames: &[([u8; 3], u32)]) {
        write_gif_sized(path, 4, 4, frames);
    }

    fn start_viewer() -> Rex {
        Rex::start(Plugin::new().block::<Viewer>())
    }

    fn open_image_pane(rex: &Rex, path: &std::path::Path) -> Pane {
        rex.open(CREATOR, json!({"path": path.to_str().unwrap()}))
    }

    fn picture_pixel(picture: &Picture, x: u32, y: u32) -> [u8; 3] {
        let index = (y as usize * picture.width as usize + x as usize) * 3;
        [
            picture.rgb[index],
            picture.rgb[index + 1],
            picture.rgb[index + 2],
        ]
    }

    fn center_pixel(picture: &Picture) -> [u8; 3] {
        picture_pixel(picture, picture.width / 2, picture.height / 2)
    }

    fn wait_current(pane: &Pane, check: impl Fn(&Value) -> bool) -> Value {
        let mut value = Value::Null;
        pane.wait(|_| {
            if let Ok(reply) = pane.call("current_file", json!({})) {
                value = reply;
                check(&value)
            } else {
                false
            }
        });
        value
    }

    fn test_viewer(root: Option<&str>) -> Viewer {
        Viewer {
            id: format!("block:viewer-test-{}", std::process::id()),
            session_id: "session:test".into(),
            root: root.map(str::to_owned),
            tabs: Vec::new(),
            active: 0,
            message: None,
            handoff: None,
            next_tab_id: 0,
            pending_handoffs: BTreeMap::new(),
            jobs: Jobs::default(),
            text_jobs_pending: 0,
            epoch: 0,
            image_jobs: ImageJobs::new(0),
            next_image_generation: 0,
            fetch_epoch: 0,
            fetch_jobs: FetchJobs::new(0),
            next_image_stream: 0,
            images_enabled: true,
            remote_images_enabled: true,
            room: None,
            shown: true,
            closed: false,
            image_drag: None,
        }
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = env::temp_dir().join(format!(
            "rex-anix-viewer-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git_run(dir: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_repo(tag: &str) -> std::path::PathBuf {
        let dir = temp_dir(tag);
        git_run(&dir, &["init", "-q", "-b", "main"]);
        git_run(&dir, &["config", "user.email", "test@example.com"]);
        git_run(&dir, &["config", "user.name", "Test"]);
        git_run(&dir, &["config", "commit.gpgsign", "false"]);
        dir
    }

    fn commit_all(dir: &std::path::Path, message: &str) {
        git_run(dir, &["add", "-A"]);
        git_run(dir, &["commit", "-q", "-m", message]);
    }

    fn mark_handoff_queued(viewer: &mut Viewer, seq: u64, index: usize) {
        let tab = &mut viewer.tabs[index];
        tab.message = None;
        tab.handoff = Some("queued".to_owned());
        let target = HandoffTarget {
            tab_id: tab.id,
            tab_index: index,
            path: tab.path.clone(),
        };
        if viewer.active == index {
            viewer.message = None;
            viewer.handoff = Some("queued".to_owned());
        }
        viewer.pending_handoffs.insert(seq, target);
    }

    #[test]
    fn reads_options_strictly() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let options: ViewerOptions =
            serde_json::from_value(json!({"root": "/work", "path": "a.txt"})).unwrap();
        assert_eq!(options.root.as_deref(), Some("/work"));
        assert_eq!(options.path.as_deref(), Some("a.txt"));
        assert!(serde_json::from_value::<ViewerOptions>(json!({"extra": true})).is_err());
    }

    #[test]
    fn advertises_viewer_claims_and_methods() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let json = <Viewer as Block>::spec().to_json();
        assert_eq!(json["name"], CREATOR);
        assert_eq!(
            json["flavors"][0]["open"],
            json!([
                {"types": ["text/*"], "rank": "default", "many": true},
                {"types": ["image/*"], "rank": "default", "many": true}
            ])
        );
        for method in [
            "open",
            "current_file",
            "show_diff",
            "line_range",
            "select_tab",
            "close_preview",
            "next_tab",
            "prev_tab",
            "handoff_diff",
        ] {
            assert!(json["api"]["methods"][method].is_object(), "{method}");
        }
        for event in ["file_changed", "diff_changed", "tabs_changed"] {
            assert!(json["api"]["events"][event].is_object(), "{event}");
        }
    }

    #[test]
    fn reads_capped_lossy_text() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("cap");
        let file = dir.join("a.txt");
        std::fs::write(&file, "héllo\r\nworld\n").unwrap();
        let read = read_file_capped(file.to_str().unwrap(), 1000).unwrap();
        assert_eq!(read.lines, ["héllo", "world", ""]);
        assert!(!read.truncated);

        let cut = read_file_capped(file.to_str().unwrap(), 2).unwrap();
        assert!(cut.truncated);
        assert_eq!(cut.bytes, 2);
        assert!(read_file_capped(dir.to_str().unwrap(), 1000).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resolves_relative_paths_under_root() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        assert_eq!(resolve_path(Some("/r"), "a.txt"), "/r/a.txt");
        assert_eq!(resolve_path(Some("/r"), "/tmp/a.txt"), "/tmp/a.txt");
        assert_eq!(resolve_path(None, "a.txt"), "a.txt");
    }

    #[test]
    fn opens_tabs_and_dedupes_paths() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("tabs");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("md").join("notes.md");
        std::fs::create_dir_all(c.parent().unwrap()).unwrap();
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "beta\n").unwrap();
        std::fs::write(&c, "# Notes\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let args = json!({
            "items": [
                {"kind": "file", "path": "a.txt"},
                {"kind": "file", "path": "b.txt"},
                {"kind": "file", "path": "a.txt", "name": "again"},
                {"kind": "file", "path": c.to_str().unwrap()},
            ],
            "index": 1,
        });
        let selected = viewer.apply_open(&args).unwrap().unwrap();
        assert_eq!(selected, 1);
        assert_eq!(viewer.tabs.len(), 3);
        assert_eq!(viewer.tabs[0].name, "a.txt");
        assert_eq!(viewer.tabs[1].name, "b.txt");
        assert_eq!(viewer.tabs[1].path, b.to_str().unwrap());
        assert!(viewer.tabs[2].is_markdown());
        assert!(viewer.tabs[2].markdown);
        assert!(!viewer.tabs[0].preview);
        let payload = viewer.selection_payload();
        assert_eq!(payload["path"], b.to_str().unwrap());
        assert_eq!(payload["name"], "b.txt");
        assert_eq!(payload["kind"], "file");
        assert_eq!(payload["index"], 1);
        assert_eq!(payload["tab_count"], 3);
        assert_eq!(payload["tab_index"], 1);
        assert_eq!(payload["preview"], false);
        assert!(viewer.select_tab_plain(0));
        assert_eq!(viewer.selection_payload()["path"], a.to_str().unwrap());
        assert_eq!(viewer.step_index(1), Some(1));
        assert_eq!(viewer.step_index(-1), Some(2));
        assert!(!viewer.select_tab_plain(99));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preview_replaces_promotes_and_open_promotes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("preview");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("c.txt");
        for (path, text) in [(&a, "a\n"), (&b, "b\n"), (&c, "c\n")] {
            std::fs::write(path, text).unwrap();
        }
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let item =
            |path: &std::path::Path| json!([{"kind": "file", "path": path.to_str().unwrap()}]);

        viewer
            .apply_open(&json!({"items": item(&a), "index": 0, "mode": "open"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert!(!viewer.tabs[0].preview);

        viewer
            .apply_open(&json!({"items": item(&b), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert!(viewer.tabs[1].preview);
        assert_eq!(viewer.active, 1);
        assert_eq!(viewer.tabs[1].path, b.to_str().unwrap());

        viewer
            .apply_open(&json!({"items": item(&c), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert!(viewer.tabs[1].preview);
        assert_eq!(viewer.tabs[1].path, c.to_str().unwrap());

        viewer
            .apply_open(&json!({"items": item(&a), "index": 0, "mode": "open"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert_eq!(viewer.active, 0);
        assert!(!viewer.tabs[0].preview);

        viewer
            .apply_open(&json!({"items": item(&b), "index": 0, "mode": "open"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert_eq!(viewer.tabs[1].path, b.to_str().unwrap());
        assert!(!viewer.tabs[1].preview);
        assert_eq!(viewer.active, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preview_in_new_viewer_creates_and_replaces_preview_tab() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("new-preview");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("c.txt");
        for path in [&a, &b, &c] {
            std::fs::write(path, "x\n").unwrap();
        }
        // A new Viewer created without options.path starts empty; the first
        // preview open must still create a preview tab.
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let item =
            |path: &std::path::Path| json!([{"kind": "file", "path": path.to_str().unwrap()}]);
        viewer
            .apply_open(&json!({"items": item(&a), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert!(viewer.tabs[0].preview);
        assert_eq!(viewer.tabs[0].path, a.to_str().unwrap());
        assert_eq!(viewer.active, 0);

        // Later previews replace that preview tab.
        viewer
            .apply_open(&json!({"items": item(&b), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert!(viewer.tabs[0].preview);
        assert_eq!(viewer.tabs[0].path, b.to_str().unwrap());

        // A normal open promotes the preview tab.
        viewer
            .apply_open(&json!({"items": item(&b), "index": 0, "mode": "open"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert!(!viewer.tabs[0].preview);

        // The next preview opens a separate preview tab.
        viewer
            .apply_open(&json!({"items": item(&c), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert!(viewer.tabs[1].preview);
        assert_eq!(viewer.active, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn close_preview_without_preview_is_noop() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("close-none");
        let file = dir.join("a.txt");
        std::fs::write(&file, "alpha\nbeta\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(
            CREATOR,
            json!({"root": dir.to_str().unwrap(), "path": file.to_str().unwrap()}),
        );
        wait_current(&pane, |current| {
            current["name"] == "a.txt" && current["loaded"] == true
        });
        let before = pane.call("current_file", json!({})).unwrap();
        let events_before = pane.events().len();
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": false, "tab_count": 1}));
        let after = pane.call("current_file", json!({})).unwrap();
        assert_eq!(after, before);
        assert_eq!(pane.events().len(), events_before);
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_preview_non_active_preserves_active_tab_and_content() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("close-inactive");
        let preview = dir.join("preview.txt");
        let active = dir.join("active.txt");
        let other = dir.join("other.txt");
        std::fs::write(&preview, "preview\n").unwrap();
        let mut body = String::new();
        for index in 0..40 {
            body.push_str(&format!("line {index}\n"));
        }
        std::fs::write(&active, body).unwrap();
        std::fs::write(&other, "other\n").unwrap();

        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": preview.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "preview.txt"
                && current["loaded"] == true
                && current["preview"] == true
        });
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": active.to_str().unwrap()},
                    {"kind": "file", "path": other.to_str().unwrap()},
                ],
                "index": 0,
                "mode": "tabs",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "active.txt"
                && current["loaded"] == true
                && current["tab_index"] == 1
        });
        pane.scroll(1, 10, 10);
        wait_current(&pane, |current| {
            current["name"] == "active.txt" && current["scroll"] == 3
        });
        let before = pane.call("current_file", json!({})).unwrap();
        let events_before = pane.events().len();
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 2}));
        let after = pane.call("current_file", json!({})).unwrap();
        assert_eq!(after["name"], "active.txt");
        assert_eq!(after["path"], active.to_str().unwrap());
        assert_eq!(after["tab_index"], 0);
        assert_eq!(after["tab_count"], 2);
        assert_eq!(after["scroll"], 3);
        assert_eq!(after["loaded"], true);
        assert_eq!(after["preview"], false);
        assert_eq!(after["lines"], before["lines"]);
        let events = pane.events();
        let new_events = &events[events_before..];
        let (_, tabs_payload) = new_events
            .iter()
            .rev()
            .find(|(name, _)| name == "tabs_changed")
            .expect("tabs_changed event");
        assert_eq!(tabs_payload["tab_count"], 2);
        assert_eq!(tabs_payload["tab_index"], 0);
        assert_eq!(tabs_payload["path"], active.to_str().unwrap());
        let tabs = tabs_payload["tabs"].as_array().unwrap();
        assert_eq!(tabs.len(), 2);
        assert!(tabs.iter().all(|tab| tab["preview"] == false));
        assert_eq!(tabs[0]["name"], "active.txt");
        assert_eq!(tabs[1]["name"], "other.txt");
        assert!(new_events.iter().any(|(name, payload)| {
            name == "file_changed"
                && payload["path"] == active.to_str().unwrap()
                && payload["loaded"] == true
        }));
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_preview_active_selects_valid_neighbor() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("close-active");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("c.txt");
        for (path, text) in [(&a, "a\n"), (&b, "b\n"), (&c, "c\n")] {
            std::fs::write(path, text).unwrap();
        }
        let rex = start_viewer();

        // Removing the last active preview selects the previous tab.
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": a.to_str().unwrap()},
                    {"kind": "file", "path": b.to_str().unwrap()},
                ],
                "index": 1,
                "mode": "tabs",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "b.txt" && current["loaded"] == true
        });
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": c.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "c.txt"
                && current["loaded"] == true
                && current["preview"] == true
                && current["tab_index"] == 2
        });
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 2}));
        wait_current(&pane, |current| {
            current["name"] == "b.txt"
                && current["loaded"] == true
                && current["preview"] == false
                && current["tab_index"] == 1
                && current["tab_count"] == 2
        });

        // Removing an active preview before another tab keeps a valid index
        // and selects the following tab.
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": a.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "a.txt"
                && current["loaded"] == true
                && current["preview"] == true
        });
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": b.to_str().unwrap()}],
                "index": 0,
                "mode": "tabs",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "b.txt" && current["loaded"] == true && current["tab_index"] == 1
        });
        pane.call("select_tab", json!({"index": 0})).unwrap();
        wait_current(&pane, |current| {
            current["name"] == "a.txt" && current["preview"] == true && current["tab_index"] == 0
        });
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 1}));
        wait_current(&pane, |current| {
            current["name"] == "b.txt"
                && current["loaded"] == true
                && current["preview"] == false
                && current["tab_index"] == 0
                && current["tab_count"] == 1
        });
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_preview_only_preview_leaves_zero_tabs() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("close-only");
        let file = dir.join("a.txt");
        std::fs::write(&file, "alpha\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": file.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "a.txt"
                && current["loaded"] == true
                && current["preview"] == true
                && current["tab_count"] == 1
        });
        let events_before = pane.events().len();
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 0}));
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["tab_count"], 0);
        assert_eq!(current["tab_index"], -1);
        assert_eq!(current["path"], "");
        assert_eq!(current["name"], "");
        assert_eq!(current["preview"], false);
        assert_eq!(current["loaded"], false);
        assert_eq!(current["loading"], false);
        assert_eq!(current["message"], "");
        assert_eq!(current["handoff"], "");
        let events = pane.events();
        let new_events = &events[events_before..];
        assert!(new_events.iter().all(|(name, _)| name != "file_changed"));
        let (_, tabs_payload) = new_events
            .iter()
            .rev()
            .find(|(name, _)| name == "tabs_changed")
            .expect("tabs_changed event");
        assert_eq!(tabs_payload["tab_count"], 0);
        assert_eq!(tabs_payload["tab_index"], -1);
        assert_eq!(tabs_payload["tabs"], json!([]));
        let again = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(again, json!({"closed": false, "tab_count": 0}));
        assert!(pane.call("next_tab", json!({})).is_err());
        assert!(pane.call("select_tab", json!({"index": 0})).is_err());
        let screen = pane
            .call("screen", json!({"columns": 80, "rows": 24}))
            .unwrap();
        assert!(screen["lines"].is_array());
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_preview_clears_image_and_markdown_preview_state() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("close-rich");
        let notes = dir.join("notes.txt");
        let image = dir.join("pic.png");
        let markdown = dir.join("doc.md");
        std::fs::write(&notes, "notes\n").unwrap();
        write_png(&image, 8, 4, |_, _| [20, 120, 220]);
        std::fs::write(&markdown, "![pic](pic.png)\n").unwrap();

        let rex = start_viewer();
        let pane = rex.open(
            CREATOR,
            json!({"root": dir.to_str().unwrap(), "path": notes.to_str().unwrap()}),
        );
        wait_current(&pane, |current| {
            current["name"] == "notes.txt" && current["loaded"] == true
        });

        // Active image preview: closing returns to the loaded text tab and
        // drops the rendered picture and any pending image work.
        pane.call(
            "open",
            json!({
                "items": [{"kind": "image", "path": image.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        pane.wait(|pane| pane.picture().is_some());
        let image_current = wait_current(&pane, |current| {
            current["name"] == "pic.png"
                && current["preview"] == true
                && current["image"] == true
                && current["loaded"] == true
        });
        assert_eq!(image_current["tab_count"], 2);
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 1}));
        let after_image = wait_current(&pane, |current| {
            current["name"] == "notes.txt"
                && current["tab_index"] == 0
                && current["image"] == false
                && current["loaded"] == true
                && current["preview"] == false
        });
        assert_eq!(after_image["tab_count"], 1);
        pane.wait(|pane| pane.graphics().is_none());

        // Active Markdown preview with an inline image: closing returns to the
        // text tab and drops the image placement.
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": markdown.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        pane.wait(|pane| placement_count(pane) == 1);
        let markdown_current = wait_current(&pane, |current| {
            current["name"] == "doc.md"
                && current["preview"] == true
                && current["is_markdown"] == true
                && current["loaded"] == true
        });
        assert_eq!(markdown_current["tab_count"], 2);
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 1}));
        let after_markdown = wait_current(&pane, |current| {
            current["name"] == "notes.txt"
                && current["tab_index"] == 0
                && current["is_markdown"] == false
                && current["loaded"] == true
                && current["preview"] == false
        });
        assert_eq!(after_markdown["tab_count"], 1);
        pane.wait(|pane| placement_count(pane) == 0);
        pane.wait_for("notes");
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn declines_directories_and_invalid_kinds_unless_forced() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("decline");
        let file = dir.join("a.txt");
        std::fs::write(&file, "a\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let directory = json!([{"kind": "directory", "path": dir.to_str().unwrap()}]);
        assert!(
            viewer
                .apply_open(&json!({"items": directory, "index": 0}))
                .unwrap()
                .is_none()
        );
        assert!(viewer.tabs.is_empty());
        let invalid = json!([{"kind": "socket", "path": file.to_str().unwrap()}]);
        assert!(
            viewer
                .apply_open(&json!({"items": invalid, "index": 0}))
                .unwrap()
                .is_none()
        );
        assert!(
            viewer
                .apply_open(&json!({
                    "items": directory,
                    "index": 0,
                    "force": true,
                }))
                .unwrap()
                .is_some()
        );
        assert_eq!(viewer.tabs.len(), 1);
        assert_eq!(viewer.tabs[0].kind, "directory");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn line_range_and_current_file_have_expected_shapes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("shapes");
        let file = dir.join("a.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let selected = viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": file.to_str().unwrap(), "name": "renamed.txt"}],
                "index": 0,
            }))
            .unwrap()
            .unwrap();
        assert_eq!(selected, 0);
        viewer.tabs[0].lines = vec!["one".into(), "two".into(), "three".into(), "four".into()];
        viewer.tabs[0].loaded = true;
        viewer.tabs[0].bytes = 19;
        viewer.tabs[0].truncated = true;
        let range = viewer.line_range(&json!({"start": 2, "count": 2}));
        assert_eq!(range["path"], file.to_str().unwrap());
        assert_eq!(range["start"], 2);
        assert_eq!(range["end"], 3);
        assert_eq!(range["total"], 4);
        assert_eq!(
            range["lines"],
            json!([
                {"number": 2, "text": "two"},
                {"number": 3, "text": "three"},
            ])
        );
        let payload = viewer.selection_payload();
        for key in [
            "path",
            "name",
            "kind",
            "index",
            "loaded",
            "lines",
            "bytes",
            "truncated",
            "diff",
            "scroll",
            "loading",
            "error",
            "tab_count",
            "tab_index",
            "preview",
            "markdown",
        ] {
            assert!(payload.get(key).is_some(), "missing {key}");
        }
        assert_eq!(payload["name"], "renamed.txt");
        assert_eq!(payload["loaded"], true);
        assert_eq!(payload["lines"], 4);
        assert_eq!(payload["truncated"], true);
        assert_eq!(payload["bytes"], 19);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_fallback_uses_in_block_diff_on_failure() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("handoff");
        let file = dir.join("a.txt");
        std::fs::write(&file, "one\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": file.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        let outcome = run_handoff(
            "session:test",
            "block:test",
            "a.txt",
            file.to_str().unwrap(),
            None,
        );
        assert!(outcome["kind"].is_string());
        let failed = json!({"kind": "failed", "reason": "handoff not implemented"});
        let need_diff = viewer.handle_handoff_outcome(0, &failed);
        assert!(need_diff);
        assert!(viewer.tabs[0].diff);
        assert_eq!(viewer.handoff.as_deref(), Some("failed"));
        assert!(
            viewer
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("Handoff failed")
        );

        assert!(!viewer.handle_handoff_outcome(0, &json!({"kind": "sent"})));
        assert_eq!(viewer.message.as_deref(), Some("Sent diff to ttt"));
        assert_eq!(viewer.handoff.as_deref(), Some("sent"));

        viewer.tabs[0].diff = true;
        assert!(viewer.handle_handoff_outcome(0, &json!({"kind": "no_diff"})));
        assert_eq!(
            viewer.message.as_deref(),
            Some("No diff hunks; showing diff")
        );
        assert_eq!(viewer.handoff, None);
        assert_eq!(
            viewer.tabs[0].message.as_deref(),
            Some("No diff hunks; showing diff")
        );

        viewer.tabs[0].diff = false;
        assert!(viewer.handle_handoff_outcome(0, &json!({"kind": "no_receiver"})));
        assert!(viewer.tabs[0].diff);
        assert_eq!(viewer.handoff.as_deref(), Some("no_receiver"));
        assert!(
            viewer
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("No ttt receiver")
        );

        viewer.message = Some("old".into());
        assert!(!viewer.handle_handoff_outcome(0, &json!({"kind": "too_large"})));
        assert_eq!(viewer.message.as_deref(), Some("Diff too large"));
        assert_eq!(viewer.handoff, None);

        viewer.message = Some("old".into());
        assert!(
            !viewer.handle_handoff_outcome(0, &json!({"kind": "invalid", "reason": "bad patch"}))
        );
        assert_eq!(viewer.message.as_deref(), Some("Invalid diff: bad patch"));
        assert_eq!(viewer.handoff, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn state_round_trips_tabs_and_legacy_paths() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let legacy: ViewerState = serde_json::from_value(json!({
            "path": "/tmp/a.txt",
            "scroll": 3,
            "diff": true,
        }))
        .unwrap();
        assert!(legacy.tabs.is_empty());
        assert_eq!(legacy.scroll, 3);

        let state = ViewerState {
            path: Some("/tmp/b.txt".into()),
            scroll: 2,
            diff: true,
            tabs: vec![
                TabState {
                    path: "/tmp/a.txt".into(),
                    name: "a.txt".into(),
                    kind: "file".into(),
                    scroll: 1,
                    diff: false,
                    markdown: false,
                    preview: false,
                    diff_base: None,
                    image_view: None,
                },
                TabState {
                    path: "/tmp/b.txt".into(),
                    name: "b.txt".into(),
                    kind: "file".into(),
                    scroll: 2,
                    diff: true,
                    markdown: true,
                    preview: true,
                    diff_base: Some("main".into()),
                    image_view: None,
                },
            ],
            active_tab: 1,
        };
        let json = serde_json::to_value(&state).unwrap();
        let back: ViewerState = serde_json::from_value(json).unwrap();
        assert_eq!(back, state);
        assert_eq!(back.tabs.len(), 2);
        assert!(back.tabs[1].preview);
        assert!(back.tabs[1].markdown);
        assert_eq!(back.tabs[1].diff_base.as_deref(), Some("main"));
    }

    #[test]
    fn open_item_line_scrolls_and_clamps_after_load() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("line");
        let file = dir.join("a.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\n").unwrap();
        let path = file.to_str().unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let args = |line: Value| {
            json!({
                "items": [{"kind": "file", "path": path, "line": line}],
                "index": 0,
            })
        };

        viewer.apply_open(&args(json!(2))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 0);
        assert_eq!(viewer.tabs[0].pending_line, Some(1));
        viewer.tabs[0].load_wanted = 1;
        let loaded = viewer.apply_load_result(jobs::JobResult {
            tag: "viewer_load",
            seq: 1,
            result: Ok(json!({
                "path": path,
                "lines": ["one", "two", "three", "four", "five"],
                "truncated": false,
                "bytes": 24,
                "markdown": null,
                "highlight": null,
            })),
        });
        assert_eq!(loaded, Some(0));
        assert_eq!(viewer.tabs[0].scroll, 1);
        assert_eq!(viewer.tabs[0].pending_line, None);
        assert_eq!(
            viewer.line_range(&json!({"start": 2, "count": 2}))["lines"][0]["text"],
            "two"
        );

        viewer.apply_open(&args(json!(5))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 4);
        viewer.apply_open(&args(json!(99))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 4);
        viewer.apply_open(&args(json!(0))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 0);
        viewer.apply_open(&args(json!(-3))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 0);
        viewer.apply_open(&args(json!("4"))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 3);
        viewer.apply_open(&args(json!("bad"))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_worker_error_targets_original_tab_without_switching_active() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("handoff-target");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "one\n").unwrap();
        std::fs::write(&b, "two\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": a.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": b.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        assert_eq!(viewer.active, 1);
        viewer.select_tab_plain(0);
        let target = HandoffTarget {
            tab_id: viewer.tabs[0].id,
            tab_index: 0,
            path: viewer.tabs[0].path.clone(),
        };
        viewer.pending_handoffs.insert(7, target);
        viewer.tabs[0].handoff = Some("queued".into());
        viewer.handoff = Some("queued".into());
        assert!(viewer.select_tab_plain(1));
        assert_eq!(viewer.active, 1);

        let applied = viewer.apply_handoff_result(jobs::JobResult {
            tag: "viewer_handoff",
            seq: 7,
            result: Err("worker exploded".into()),
        });
        assert_eq!(applied, Some(Some(0)));
        assert_eq!(viewer.active, 1);
        assert!(viewer.tabs[0].diff);
        assert!(!viewer.tabs[1].diff);
        assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("failed"));
        assert!(
            viewer.tabs[0]
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("worker exploded")
        );
        assert!(viewer.tabs[1].message.is_none());
        assert!(viewer.message.is_none());
        assert!(viewer.handoff.is_none());
        let payload = viewer.selection_payload();
        assert_eq!(payload["message"], "");
        assert_eq!(payload["handoff"], "");

        assert!(viewer.select_tab_plain(0));
        assert_eq!(viewer.message, viewer.tabs[0].message);
        assert_eq!(viewer.handoff.as_deref(), Some("failed"));
        assert_eq!(viewer.active, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_outcome_messages_and_missing_target() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("handoff-missing");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "one\n").unwrap();
        std::fs::write(&b, "two\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": a.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": b.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        let target = HandoffTarget {
            tab_id: viewer.tabs[0].id,
            tab_index: 0,
            path: viewer.tabs[0].path.clone(),
        };
        viewer.select_tab_plain(0);
        viewer.pending_handoffs.insert(3, target.clone());
        viewer.select_tab_plain(1);
        let applied = viewer.apply_handoff_result(jobs::JobResult {
            tag: "viewer_handoff",
            seq: 3,
            result: Ok(json!({
                "tab_id": target.tab_id,
                "tab_index": 0,
                "path": target.path,
                "outcome": {"kind": "no_diff"},
            })),
        });
        assert_eq!(applied, Some(Some(0)));
        assert_eq!(viewer.active, 1);
        assert_eq!(
            viewer.tabs[0].message.as_deref(),
            Some("No diff hunks; showing diff")
        );
        assert!(viewer.tabs[0].diff);
        assert!(viewer.tabs[1].message.is_none());
        assert!(viewer.message.is_none());

        // Replacing the original tab removes its id/path identity; a late
        // result must not touch the now-active tab.
        viewer.select_tab_plain(0);
        let old_target = HandoffTarget {
            tab_id: viewer.tabs[0].id,
            tab_index: 0,
            path: viewer.tabs[0].path.clone(),
        };
        let id = viewer.next_tab_id();
        viewer.tabs[0].replace(
            id,
            b.to_str().unwrap().into(),
            "b.txt".into(),
            "file".into(),
            false,
            false,
            false,
        );
        viewer.select_tab_plain(1);
        viewer.pending_handoffs.insert(4, old_target);
        let applied = viewer.apply_handoff_result(jobs::JobResult {
            tag: "viewer_handoff",
            seq: 4,
            result: Err("late error".into()),
        });
        assert_eq!(applied, Some(None));
        assert_eq!(viewer.active, 1);
        assert!(!viewer.tabs[0].diff);
        assert!(!viewer.tabs[1].diff);
        assert!(viewer.tabs[0].message.is_none());
        assert!(viewer.tabs[1].message.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_handoffs_clear_each_target_in_either_result_order() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        for a_first in [true, false] {
            let dir = temp_dir(if a_first {
                "handoff-order-ab"
            } else {
                "handoff-order-b"
            });
            let a = dir.join("a.txt");
            let b = dir.join("b.txt");
            std::fs::write(&a, "one\n").unwrap();
            std::fs::write(&b, "two\n").unwrap();
            let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
            viewer
                .apply_open(&json!({
                    "items": [{"kind": "file", "path": a}],
                    "index": 0,
                }))
                .unwrap();
            viewer
                .apply_open(&json!({
                    "items": [{"kind": "file", "path": b}],
                    "index": 0,
                }))
                .unwrap();
            assert_eq!(viewer.active, 1);
            viewer.select_tab_plain(0);
            mark_handoff_queued(&mut viewer, 11, 0);
            viewer.select_tab_plain(1);
            mark_handoff_queued(&mut viewer, 12, 1);
            assert_eq!(viewer.handoff.as_deref(), Some("queued"));
            assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("queued"));
            assert_eq!(viewer.tabs[1].handoff.as_deref(), Some("queued"));

            let a_id = viewer.tabs[0].id;
            let a_path = viewer.tabs[0].path.clone();
            let b_id = viewer.tabs[1].id;
            let b_path = viewer.tabs[1].path.clone();
            let result_a = jobs::JobResult {
                tag: "viewer_handoff",
                seq: 11,
                result: Ok(json!({
                    "tab_id": a_id,
                    "tab_index": 0,
                    "path": a_path,
                    "outcome": {"kind": "sent"},
                })),
            };
            let result_b = jobs::JobResult {
                tag: "viewer_handoff",
                seq: 12,
                result: Ok(json!({
                    "tab_id": b_id,
                    "tab_index": 1,
                    "path": b_path,
                    "outcome": {"kind": "no_receiver"},
                })),
            };
            if a_first {
                assert_eq!(viewer.apply_handoff_result(result_a), Some(None));
                assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("sent"));
                assert_eq!(viewer.tabs[0].message.as_deref(), Some("Sent diff to ttt"));
                assert_eq!(viewer.tabs[1].handoff.as_deref(), Some("queued"));
                assert_eq!(viewer.handoff.as_deref(), Some("queued"));
                assert!(!viewer.tabs[1].diff);

                assert_eq!(viewer.apply_handoff_result(result_b), Some(Some(1)));
                assert_eq!(viewer.tabs[1].handoff.as_deref(), Some("no_receiver"));
                assert!(
                    viewer.tabs[1]
                        .message
                        .as_deref()
                        .unwrap_or_default()
                        .contains("No ttt receiver")
                );
                assert!(viewer.tabs[1].diff);
                assert_eq!(viewer.handoff.as_deref(), Some("no_receiver"));
                assert!(
                    viewer
                        .message
                        .as_deref()
                        .unwrap_or_default()
                        .contains("No ttt receiver")
                );
            } else {
                assert_eq!(viewer.apply_handoff_result(result_b), Some(Some(1)));
                assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("queued"));
                assert_eq!(viewer.tabs[1].handoff.as_deref(), Some("no_receiver"));
                assert!(viewer.tabs[1].diff);
                assert_eq!(viewer.handoff.as_deref(), Some("no_receiver"));

                assert_eq!(viewer.apply_handoff_result(result_a), Some(None));
                assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("sent"));
                assert_eq!(viewer.tabs[0].message.as_deref(), Some("Sent diff to ttt"));
                assert!(!viewer.tabs[0].diff);
                // B stays active; A's result must not leak into the active status.
                assert_eq!(viewer.handoff.as_deref(), Some("no_receiver"));
                assert!(
                    viewer
                        .message
                        .as_deref()
                        .unwrap_or_default()
                        .contains("No ttt receiver")
                );
            }
            assert!(viewer.pending_handoffs.is_empty());
            assert!(
                viewer
                    .tabs
                    .iter()
                    .all(|tab| tab.handoff.as_deref() != Some("queued"))
            );
            assert_ne!(viewer.handoff.as_deref(), Some("queued"));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn open_without_diff_base_key_preserves_existing_base_and_loaded_diff() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("preserve-base");
        let file = dir.join("a.txt");
        std::fs::write(&file, "a\n").unwrap();
        let path = file.to_str().unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff": true,
                "diff_base": "main",
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base.as_deref(), Some("main"));
        assert!(viewer.tabs[0].diff);
        viewer.tabs[0].diff_text = Some("-a\n+b\n".into());

        // Enter in Tree sends mode "open" with no diff_base and no diff key.
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
            }))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert_eq!(viewer.tabs[0].diff_base.as_deref(), Some("main"));
        assert!(viewer.tabs[0].diff);
        assert_eq!(viewer.tabs[0].diff_text.as_deref(), Some("-a\n+b\n"));

        // Repeating the same base keeps the loaded diff.
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff_base": "main",
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base.as_deref(), Some("main"));
        assert_eq!(viewer.tabs[0].diff_text.as_deref(), Some("-a\n+b\n"));

        // A different base replaces the base and invalidates the loaded diff.
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff_base": "feature",
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base.as_deref(), Some("feature"));
        assert!(viewer.tabs[0].diff);
        assert!(viewer.tabs[0].diff_text.is_none());

        // Explicit null clears the base and invalidates the diff.
        viewer.tabs[0].diff_text = Some("loaded".into());
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff_base": null,
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base, None);
        assert!(viewer.tabs[0].diff);
        assert!(viewer.tabs[0].diff_text.is_none());

        // An empty string clears the base as well.
        viewer.tabs[0].diff_base = Some("feature".into());
        viewer.tabs[0].diff_text = Some("loaded".into());
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff_base": "  ",
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base, None);
        assert!(viewer.tabs[0].diff_text.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn diff_base_argument_sets_new_tabs_and_preview_promotion() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("new-base");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("c.txt");
        let d = dir.join("d.txt");
        for path in [&a, &b, &c, &d] {
            std::fs::write(path, "x\n").unwrap();
        }
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let open = |viewer: &mut Viewer, path: &std::path::Path, extra: Value| {
            let mut args = json!({
                "items": [{"kind": "file", "path": path.to_str().unwrap()}],
                "mode": "open",
                "index": 0,
                "diff": true,
            });
            if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
                for (key, value) in extra {
                    args.insert(key.clone(), value.clone());
                }
            }
            viewer.apply_open(&args).unwrap();
        };

        open(&mut viewer, &a, json!({}));
        assert_eq!(viewer.tabs[0].diff_base, None);
        open(&mut viewer, &b, json!({"diff_base": "main"}));
        assert_eq!(viewer.tabs[1].diff_base.as_deref(), Some("main"));
        open(&mut viewer, &c, json!({"diff_base": null}));
        assert_eq!(viewer.tabs[2].diff_base, None);

        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": d.to_str().unwrap()}],
                "mode": "preview",
                "index": 0,
                "diff": true,
                "diff_base": "main",
            }))
            .unwrap();
        let d_index = viewer.find_tab_by_path(d.to_str().unwrap()).unwrap();
        assert_eq!(viewer.tabs[d_index].diff_base.as_deref(), Some("main"));
        viewer.tabs[d_index].diff_text = Some("loaded".into());

        // Promoting the preview tab without diff_base preserves its state.
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": d.to_str().unwrap()}],
                "mode": "open",
                "index": 0,
            }))
            .unwrap();
        assert!(!viewer.tabs[d_index].preview);
        assert_eq!(viewer.tabs[d_index].diff_base.as_deref(), Some("main"));
        assert_eq!(viewer.tabs[d_index].diff_text.as_deref(), Some("loaded"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn branch_diff_base_shows_committed_and_deleted_files_in_viewer() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = git_repo("branch-base");
        let kept = dir.join("f.txt");
        let gone = dir.join("gone.txt");
        std::fs::write(&kept, "one\n").unwrap();
        std::fs::write(&gone, "bye\n").unwrap();
        commit_all(&dir, "base");
        git_run(&dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(&kept, "two\n").unwrap();
        std::fs::remove_file(&gone).unwrap();
        commit_all(&dir, "feature");

        let report = git::load_status(dir.to_str().unwrap(), true).unwrap();
        assert_eq!(report.base.as_deref(), Some("main"));
        let merge_base = report.merge_base.clone().expect("merge base");
        // Default HEAD diff sees neither committed feature change nor deletion.
        let head_kept = load_diff(kept.to_str().unwrap(), None).unwrap();
        assert!(head_kept["text"].as_str().unwrap().trim().is_empty());
        let head_gone = load_diff(gone.to_str().unwrap(), None).unwrap();
        assert!(head_gone["text"].as_str().unwrap().trim().is_empty());

        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": kept}],
                "mode": "open",
                "index": 0,
                "diff": true,
                "diff_base": merge_base,
            }))
            .unwrap();
        assert_eq!(
            viewer.tabs[0].diff_base.as_deref(),
            Some(merge_base.as_str())
        );
        let value = load_diff(kept.to_str().unwrap(), viewer.tabs[0].diff_base.as_deref()).unwrap();
        assert!(value["text"].as_str().unwrap().contains("-one\n+two\n"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());

        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": gone}],
                "mode": "open",
                "index": 0,
                "diff": true,
                "diff_base": merge_base,
            }))
            .unwrap();
        let gone_tab = viewer
            .tabs
            .iter()
            .find(|tab| tab.path == gone.to_str().unwrap())
            .expect("deleted tab");
        assert_eq!(gone_tab.diff_base.as_deref(), Some(merge_base.as_str()));
        let value = load_diff(gone.to_str().unwrap(), gone_tab.diff_base.as_deref()).unwrap();
        let text = value["text"].as_str().unwrap();
        assert!(text.contains("deleted file mode"));
        assert!(text.contains("-bye\n"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn viewer_diff_handles_untracked_binary_mode_only_and_clean_files() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = git_repo("diff-kinds");
        let clean = dir.join("clean.txt");
        let bin = dir.join("bin.dat");
        let mode = dir.join("mode.sh");
        let untracked = dir.join("untracked.txt");
        let untracked_bin = dir.join("untracked.bin");
        std::fs::write(&clean, "same\n").unwrap();
        std::fs::write(&bin, [0u8, 1, 2, 3]).unwrap();
        std::fs::write(&mode, "echo hi\n").unwrap();
        commit_all(&dir, "base");
        std::fs::write(&bin, [0u8, 1, 9, 3]).unwrap();
        std::fs::write(&untracked, "hello\n").unwrap();
        std::fs::write(&untracked_bin, [0u8, 0, 1, 2]).unwrap();

        let value = load_diff(untracked.to_str().unwrap(), None).unwrap();
        assert_eq!(value["untracked"], true);
        assert!(value["text"].as_str().unwrap().contains("+hello\n"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());

        let value = load_diff(untracked_bin.to_str().unwrap(), None).unwrap();
        assert_eq!(value["binary"], true);
        assert!(value["text"].as_str().unwrap().contains("Binary files"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());

        let value = load_diff(bin.to_str().unwrap(), None).unwrap();
        assert!(value["text"].as_str().unwrap().contains("Binary files"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&mode).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&mode, perms).unwrap();
            let value = load_diff(mode.to_str().unwrap(), None).unwrap();
            let text = value["text"].as_str().unwrap();
            assert!(text.contains("old mode"));
            assert!(text.contains("new mode"));
            assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());
        }

        let value = load_diff(clean.to_str().unwrap(), None).unwrap();
        assert_eq!(value["text"], "");
        assert_eq!(value["untracked"], false);
        assert!(value["parsed"]["rows"].as_array().unwrap().is_empty());

        // Viewer D on a no-hunk binary diff falls back to showing the in-block
        // diff instead of leaving an empty "No diff".
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": untracked_bin}],
                "index": 0,
            }))
            .unwrap();
        assert!(!viewer.tabs[0].diff);
        assert!(viewer.handle_handoff_outcome(0, &json!({"kind": "no_diff"})));
        assert!(viewer.tabs[0].diff);
        let fallback = load_diff(
            untracked_bin.to_str().unwrap(),
            viewer.tabs[0].diff_base.as_deref(),
        )
        .unwrap();
        assert!(fallback["text"].as_str().unwrap().contains("Binary files"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn opens_png_with_picture_content_blank_and_screen_text() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-open");
        let file = dir.join("shape.png");
        write_png(&file, 8, 4, |_, _| [200, 10, 20]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());

        let picture = pane.picture().unwrap();
        let rect = rex_block::ratatui::layout::Rect::new(0, 1, 80, 22);
        assert_eq!(picture.area, rect);
        assert_eq!((picture.width, picture.height), (640, 352));
        assert_eq!(center_pixel(&picture), [200, 10, 20]);
        // A corner is the checkerboard background around the fitted image.
        let corner = picture_pixel(&picture, 0, 0);
        assert!(
            corner == [0x20, 0x20, 0x20] || corner == [0x30, 0x30, 0x30],
            "{corner:?}"
        );

        let text = pane.text();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 24, "{text}");
        assert!(lines[0].contains("Viewer"), "{}", lines[0]);
        assert!(lines[0].contains("[image"), "{}", lines[0]);
        for line in &lines[1..23] {
            assert!(line.trim().is_empty(), "content not blank: {line:?}");
        }
        assert!(lines[23].contains("zoom"), "{}", lines[23]);
        assert!(lines[23].contains("8x4"), "{}", lines[23]);

        let screen = pane
            .call("screen", json!({"columns": 80, "rows": 24}))
            .unwrap();
        let screen_lines: Vec<String> =
            serde_json::from_value(screen["lines"].clone()).unwrap();
        assert!(
            screen_lines.iter().any(|line| line.contains("Image:")),
            "{screen_lines:?}"
        );
        assert!(
            screen_lines.iter().any(|line| line.contains("8x4")),
            "{screen_lines:?}"
        );
        assert!(
            screen_lines.iter().any(|line| line.contains("File:")),
            "{screen_lines:?}"
        );
        assert!(
            screen_lines.iter().any(|line| line.contains("View:")),
            "{screen_lines:?}"
        );

        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["image"], true);
        assert_eq!(current["kind"], "image");
        assert_eq!(current["loaded"], true);
        assert_eq!(current["loading"], false);
        assert_eq!(current["error"], "");
        assert_eq!(current["width"], 8);
        assert_eq!(current["height"], 4);
        assert_eq!(current["format"], "png");
        assert_eq!(current["frames"], 1);
        assert_eq!(current["animated"], false);
        assert_eq!(current["zoom"], 1.0);
        assert_eq!(current["angle"], 0);
        assert_eq!(current["paused"], false);
        assert_eq!(current["rendered"], true);
        let range = pane
            .call("line_range", json!({"start": 1, "count": 10}))
            .unwrap();
        assert_eq!(range["total"], 0);
        assert_eq!(range["lines"], json!([]));
        assert!(pane.call("handoff_diff", json!({})).is_err());
        let _ = rex;
    }

    #[test]
    fn image_keys_zoom_pan_rotate_and_fit_update_picture() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-keys");
        let file = dir.join("bars.png");
        write_png(&file, 8, 4, |x, _| {
            if x < 4 {
                [255, 0, 0]
            } else {
                [0, 0, 255]
            }
        });
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());
        let base = pane.picture().unwrap();

        pane.key("+");
        pane.wait(|pane| pane.picture().is_some_and(|pic| pic != base));
        let current = pane.call("current_file", json!({})).unwrap();
        assert!(current["zoom"].as_f64().unwrap() > 1.0, "{current}");

        let zoomed = pane.picture().unwrap();
        let before_pan = current["center_x"].as_f64().unwrap();
        pane.key("arrow_right");
        pane.wait(|pane| pane.picture().is_some_and(|pic| pic != zoomed));
        let current = pane.call("current_file", json!({})).unwrap();
        assert!(
            current["center_x"].as_f64().unwrap() > before_pan,
            "{current}"
        );

        let panned = pane.picture().unwrap();
        pane.key("r");
        pane.wait(|pane| pane.picture().is_some_and(|pic| pic != panned));
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["angle"], 90);

        pane.key("R");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["angle"] == 0)
        });

        pane.key("-");
        pane.key("-");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["zoom"].as_f64().unwrap() < 1.0)
        });
        pane.key("f");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| {
                current["zoom"] == 1.0
                    && current["angle"] == 0
                    && current["center_x"] == 0.5
                    && current["center_y"] == 0.5
            })
        });
        pane.wait(|pane| pane.picture().is_some_and(|pic| pic == base));
        assert_eq!(
            pane.call("current_file", json!({})).unwrap()["paused"],
            false
        );
        let _ = rex;
    }

    #[test]
    fn bad_image_with_image_extension_shows_error_and_text_still_opens() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-error");
        let bad = dir.join("broken.png");
        std::fs::write(&bad, "this is not an image\n").unwrap();
        let text = dir.join("plain.txt");
        std::fs::write(&text, "plain words\n").unwrap();
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &bad);
        pane.wait(|pane| pane.text().contains("Image error:"));
        assert!(pane.picture().is_none());
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["image"], true);
        assert_eq!(current["loaded"], true);
        assert!(!current["error"].as_str().unwrap().is_empty());
        let screen = pane
            .call("screen", json!({"columns": 80, "rows": 24}))
            .unwrap();
        let screen_lines: Vec<String> =
            serde_json::from_value(screen["lines"].clone()).unwrap();
        assert!(
            screen_lines
                .iter()
                .any(|line| line.contains("Image error:")),
            "{screen_lines:?}"
        );
        assert!(
            screen_lines.iter().any(|line| line.contains("broken.png")),
            "{screen_lines:?}"
        );

        let text_pane = rex.open(CREATOR, json!({"path": text.to_str().unwrap()}));
        text_pane.wait_for("plain words");
        let current = text_pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["image"], false);
        assert_eq!(current["kind"], "file");
        assert_eq!(current["lines"], 2);
        assert!(text_pane.picture().is_none());
        let _ = rex;
    }

    #[test]
    fn resize_resubmits_picture_for_new_content_area() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-resize");
        let file = dir.join("resize.png");
        write_png(&file, 8, 4, |_, _| [30, 200, 90]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());
        let start = pane.picture().unwrap();
        assert_eq!(
            start.area,
            rex_block::ratatui::layout::Rect::new(0, 1, 80, 22)
        );
        assert_eq!((start.width, start.height), (640, 352));

        pane.resize(40, 12);
        pane.wait(|pane| {
            pane.picture().is_some_and(|pic| {
                pic.width == 320
                    && pic.height == 160
                    && pic.area == rex_block::ratatui::layout::Rect::new(0, 1, 40, 10)
            })
        });
        let resized = pane.picture().unwrap();
        assert_eq!(center_pixel(&resized), [30, 200, 90]);
        assert!(pane.text().lines().nth(11).unwrap().contains("zoom"));
        let _ = rex;
    }

    #[test]
    fn animated_gif_advances_frames_and_pauses_resumes_by_key_visibility() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-anim");
        let file = dir.join("anim.gif");
        write_gif(&file, &[([255, 0, 0], 500), ([0, 0, 255], 500)]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| {
            pane.picture()
                .is_some_and(|pic| center_pixel(&pic) == [255, 0, 0])
        });
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["frames"], 2);
        assert_eq!(current["animated"], true);
        pane.wait(|pane| {
            pane.picture()
                .is_some_and(|pic| center_pixel(&pic) == [0, 0, 255])
        });

        pane.key("space");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| current["paused"] == true)
        });
        let frame = pane.call("current_file", json!({})).unwrap()["frame"].clone();
        let frozen = center_pixel(&pane.picture().unwrap());
        std::thread::sleep(std::time::Duration::from_millis(700));
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["frame"], frame);
        assert_eq!(center_pixel(&pane.picture().unwrap()), frozen);

        pane.key("space");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["paused"] == false && current["frame"] != frame)
        });

        // Hiding the pane pauses animation; showing it again resumes playback.
        pane.hide();
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let current = pane.call("current_file", json!({})).unwrap();
            if current["auto_hidden"] == true {
                break;
            }
            assert!(Instant::now() < deadline, "auto_hidden never set: {current}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let frame = pane.call("current_file", json!({})).unwrap()["frame"].clone();
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert_eq!(
            pane.call("current_file", json!({})).unwrap()["frame"],
            frame
        );
        pane.view();
        pane.wait(|pane| pane.picture().is_some());
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["auto_hidden"] == false && current["frame"] != frame)
        });
        let _ = rex;
    }

    #[test]
    fn closing_and_undoing_pane_pauses_and_resumes_animation() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-close");
        let file = dir.join("close.gif");
        write_gif(&file, &[([10, 200, 10], 500), ([200, 10, 200], 500)]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());
        pane.key("space");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| current["paused"] == true)
        });
        pane.key("space");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| current["paused"] == false)
        });

        pane.close();
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let current = pane.call("current_file", json!({})).unwrap();
            if current["auto_hidden"] == true {
                break;
            }
            assert!(Instant::now() < deadline, "auto_hidden never set: {current}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let frame = pane.call("current_file", json!({})).unwrap()["frame"].clone();
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert_eq!(
            pane.call("current_file", json!({})).unwrap()["frame"],
            frame
        );
        pane.undo_close();
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let current = pane.call("current_file", json!({})).unwrap();
            if current["auto_hidden"] == false && current["frame"] != frame {
                break;
            }
            assert!(Instant::now() < deadline, "did not resume: {current}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = rex;
    }

    #[test]
    fn inactive_image_tab_pauses_animation_and_switching_back_resumes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-tabs");
        let gif = dir.join("tabs.gif");
        let text = dir.join("notes.txt");
        write_gif(&gif, &[([255, 120, 0], 500), ([0, 120, 255], 500)]);
        std::fs::write(&text, "notes\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": gif.to_str().unwrap()},
                    {"kind": "file", "path": text.to_str().unwrap()}
                ],
                "index": 0,
            }),
        )
        .unwrap();
        pane.wait(|pane| pane.picture().is_some());
        let picture = pane.picture().unwrap();
        assert_eq!(
            picture.area,
            rex_block::ratatui::layout::Rect::new(0, 2, 80, 21)
        );
        assert_eq!((picture.width, picture.height), (640, 336));
        let frame = pane.call("current_file", json!({})).unwrap()["frame"].clone();

        pane.key("2");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["tab_index"] == 1 && current["image"] == false)
        });
        assert!(pane.picture().is_none());
        pane.wait_for("notes");
        std::thread::sleep(std::time::Duration::from_millis(700));

        pane.key("1");
        let current = wait_current(&pane, |current| {
            current["tab_index"] == 0 && current["image"] == true && current["rendered"] == true
        });
        assert_eq!(current["frame"], frame, "frame advanced while inactive");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["frame"] != frame)
        });
        let _ = rex;
    }

    #[test]
    fn ctrl_r_reloads_image_and_ctrl_r_key_name_changes_rendered_data() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-reload");
        let file = dir.join("reload.png");
        write_png(&file, 8, 4, |_, _| [250, 0, 0]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| {
            pane.picture()
                .is_some_and(|pic| center_pixel(&pic) == [250, 0, 0])
        });
        pane.key("r");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| current["angle"] == 90)
        });
        write_png(&file, 5, 5, |_, _| [0, 250, 0]);
        pane.key("ctrl+r");
        pane.wait(|pane| {
            pane.picture()
                .is_some_and(|pic| center_pixel(&pic) == [0, 250, 0])
        });
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["width"], 5);
        assert_eq!(current["height"], 5);
        assert_eq!(current["error"], "");
        assert_eq!(current["loaded"], true);
        let _ = rex;
    }

    #[test]
    fn image_view_state_round_trips_without_pixels() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let legacy: TabState = serde_json::from_value(json!({
            "path": "/tmp/a.png",
            "kind": "image",
        }))
        .unwrap();
        assert_eq!(legacy.image_view, None);

        let state = ViewerState {
            path: Some("/tmp/a.png".into()),
            scroll: 0,
            diff: false,
            tabs: vec![TabState {
                path: "/tmp/a.png".into(),
                name: "a.png".into(),
                kind: "image".into(),
                scroll: 0,
                diff: false,
                markdown: false,
                preview: false,
                diff_base: None,
                image_view: Some(ImageViewState {
                    zoom: 2.5,
                    center_x: 0.25,
                    center_y: 0.75,
                    angle: 90,
                }),
            }],
            active_tab: 0,
        };
        let json = serde_json::to_value(&state).unwrap();
        let text = serde_json::to_string(&json).unwrap();
        assert!(!text.contains("rgb"), "{text}");
        assert!(!text.contains("pixels"), "{text}");
        let back: ViewerState = serde_json::from_value(json).unwrap();
        assert_eq!(back, state);
        let view = back.tabs[0].image_view.unwrap();
        assert_eq!(view.zoom, 2.5);
        assert_eq!(view.center_x, 0.25);
        assert_eq!(view.center_y, 0.75);
        assert_eq!(view.angle, 90);
    }

    #[test]
    fn restart_restores_image_tab_and_view_transform() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-restart");
        let file = dir.join("restart.png");
        write_png(&file, 8, 4, |_, _| [90, 40, 220]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());
        pane.key("+");
        pane.key("r");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| {
                current["zoom"].as_f64().unwrap() > 1.0 && current["angle"] == 90
            })
        });
        rex.restart();
        pane.wait(|pane| {
            pane.picture().is_some_and(|pic| {
                center_pixel(&pic) == [90, 40, 220]
                    && pic.area == rex_block::ratatui::layout::Rect::new(0, 1, 80, 22)
                    && (pic.width, pic.height) == (640, 352)
            })
        });
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["image"], true);
        assert_eq!(current["angle"], 90);
        assert!(current["zoom"].as_f64().unwrap() > 1.0, "{current}");
    }

    #[test]
    fn tiny_room_drops_picture_without_panic_and_resize_back_restores_it() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-tiny");
        let file = dir.join("tiny.png");
        write_png(&file, 8, 4, |_, _| [120, 80, 40]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());

        pane.resize(80, 2);
        pane.wait(|pane| pane.picture().is_none());
        let text = pane.text();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].contains("Viewer"), "{text}");
        assert!(lines[1].contains("zoom"), "{text}");

        pane.resize(80, 24);
        pane.wait(|pane| {
            pane.picture().is_some_and(|pic| {
                pic.area == rex_block::ratatui::layout::Rect::new(0, 1, 80, 22)
            })
        });
        let _ = rex;
    }

    #[test]
    fn viewer_options_image_defaults_env_parsers_and_schema() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let defaults = ViewerOptions::default();
        assert!(defaults.images);
        assert!(defaults.remote_images);
        let from_empty: ViewerOptions = serde_json::from_value(json!({})).unwrap();
        assert!(from_empty.images);
        assert!(from_empty.remote_images);
        let disabled: ViewerOptions =
            serde_json::from_value(json!({"images": false, "remote_images": false})).unwrap();
        assert!(!disabled.images);
        assert!(!disabled.remote_images);
        assert!(serde_json::from_value::<ViewerOptions>(json!({"images": "yes"})).is_err());
        assert!(serde_json::from_value::<ViewerOptions>(json!({"extra": true})).is_err());

        for disabled in ["0", "false", "FALSE", " False ", "no", "NO", "off", " Off\n"] {
            assert!(!images_enabled_with(true, Some(disabled)), "{disabled:?}");
            assert!(!remote_images_enabled_with(true, Some(disabled)), "{disabled:?}");
        }
        for enabled in [None, Some(""), Some("1"), Some("true"), Some("on"), Some("yes"), Some("2")] {
            assert!(images_enabled_with(true, enabled), "{enabled:?}");
            assert!(remote_images_enabled_with(true, enabled), "{enabled:?}");
        }
        // The option false always wins over any environment value.
        assert!(!images_enabled_with(false, None));
        assert!(!images_enabled_with(false, Some("1")));
        assert!(!remote_images_enabled_with(false, None));
        assert!(!remote_images_enabled_with(false, Some("true")));

        let schema = <Viewer as Block>::spec().to_json();
        let properties = &schema["flavors"][0]["options_schema"]["properties"];
        assert_eq!(properties["images"]["type"], "boolean");
        assert_eq!(properties["images"]["default"], true);
        assert!(
            properties["images"]["description"]
                .as_str()
                .unwrap()
                .contains("REX_ANIX_IMAGES")
        );
        assert_eq!(properties["remote_images"]["type"], "boolean");
        assert_eq!(properties["remote_images"]["default"], true);
        assert!(
            properties["remote_images"]["description"]
                .as_str()
                .unwrap()
                .contains("REX_ANIX_REMOTE_IMAGES")
        );
    }

    #[test]
    fn markdown_local_png_placeholder_becomes_ready_graphic_with_alpha() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-local");
        let image = dir.join("shape.png");
        write_rgba_png(&image, 16, 16, |x, _| {
            if x < 8 {
                [255, 0, 0, 128]
            } else {
                [0, 0, 255, 255]
            }
        });
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![pic](shape.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| placement_count(pane) == 1);
        let graphics = pane.graphics().unwrap();
        assert_eq!(graphics.images.len(), 1);
        assert_eq!(graphics.placements.len(), 1);
        let seen = &graphics.images[0];
        assert_eq!((seen.width, seen.height), (16, 16));
        assert_eq!(seen.rgba.len(), 16 * 16 * 4);
        assert_eq!(&seen.rgba[0..4], &[255, 0, 0, 128]);
        let right = (8 * 4) as usize;
        assert_eq!(&seen.rgba[right..right + 4], &[0, 0, 255, 255]);
        let placement = &graphics.placements[0];
        assert_eq!(placement.area, rex_block::ratatui::layout::Rect::new(1, 1, 2, 1));
        assert_eq!(placement.z, -1);
        assert_eq!(placement.image, seen.id);

        let lines = screen_lines(&pane);
        assert!(
            lines.iter().any(|line| line.contains("[image: pic — 16x16 png]")),
            "{lines:?}"
        );
        let _ = rex;
    }

    #[test]
    fn markdown_two_images_have_non_overlapping_placements() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-two");
        write_png(&dir.join("a.png"), 16, 16, |_, _| [220, 20, 20]);
        write_png(&dir.join("b.png"), 16, 16, |_, _| [20, 20, 220]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![a](a.png)\n\n![b](b.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| placement_count(pane) == 2);
        let graphics = pane.graphics().unwrap();
        assert_eq!(graphics.images.len(), 2);
        let mut areas: Vec<_> = graphics
            .placements
            .iter()
            .map(|placement| placement.area)
            .collect();
        areas.sort_by_key(|area| area.y);
        assert_eq!(areas[0], rex_block::ratatui::layout::Rect::new(1, 1, 2, 1));
        assert_eq!(areas[1], rex_block::ratatui::layout::Rect::new(1, 3, 2, 1));
        assert!(areas[0].bottom() <= areas[1].top());
        for placement in &graphics.placements {
            let image = graphics
                .images
                .iter()
                .find(|image| image.id == placement.image)
                .unwrap();
            assert_eq!((image.width, image.height), (16, 16));
            assert_eq!(image.rgba.len(), 16 * 16 * 4);
        }
        let _ = rex;
    }

    #[test]
    fn markdown_scroll_moves_placement_without_upload_and_scroll_out_removes_it() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-scroll");
        write_png(&dir.join("shape.png"), 16, 16, |_, _| [10, 200, 10]);
        let markdown = dir.join("doc.md");
        let mut text = String::from("line one\n\nline two\n\nline three\n\n![pic](shape.png)\n\n");
        for index in 0..30 {
            text.push_str(&format!("end {index}\n\n"));
        }
        std::fs::write(&markdown, text).unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.placements[0].area
                        == rex_block::ratatui::layout::Rect::new(1, 7, 2, 1)
            })
        });
        let before = pane.graphics().unwrap();
        let image_id = before.images[0].id;
        let uploads = upload_count(&pane);

        pane.key("j");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.placements[0].area
                        == rex_block::ratatui::layout::Rect::new(1, 6, 2, 1)
            })
        });
        let moved = pane.graphics().unwrap();
        assert_eq!(moved.images.len(), 1);
        assert_eq!(moved.images[0].id, image_id);
        assert_eq!(moved.images[0].rgba, before.images[0].rgba);
        assert_eq!(upload_count(&pane), uploads, "scroll must not reupload image");

        pane.key("G");
        pane.wait(|pane| {
            pane.graphics()
                .is_none_or(|graphics| graphics.placements.is_empty())
        });
        let end = pane.graphics();
        assert!(end.is_none_or(|graphics| graphics.placements.is_empty()));
        let _ = rex;
    }

    #[test]
    fn markdown_resize_changes_layout_and_box() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-resize");
        write_png(&dir.join("big.png"), 320, 320, |_, _| [40, 90, 180]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![big](big.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.placements[0].area
                        == rex_block::ratatui::layout::Rect::new(1, 1, 40, 20)
                    && graphics.images.len() == 1
                    && (graphics.images[0].width, graphics.images[0].height) == (320, 320)
            })
        });

        pane.resize(40, 12);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.placements[0].area
                        == rex_block::ratatui::layout::Rect::new(1, 1, 22, 11)
                    && graphics.images.len() == 1
                    && (graphics.images[0].width, graphics.images[0].height) == (176, 176)
            })
        });
        let _ = rex;
    }

    #[test]
    fn markdown_missing_image_shows_error_placeholder() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-missing");
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![missing](nope.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            let text = pane.text();
            text.contains("[image: missing — ") && text.contains("nope.png")
        });
        assert!(pane.graphics().is_none());
        let _ = rex;
    }

    #[test]
    fn markdown_images_false_shows_text_placeholder_only() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-images-off");
        write_png(&dir.join("shape.png"), 16, 16, |_, _| [1, 2, 3]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![pic](shape.png)\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(
            CREATOR,
            json!({
                "root": dir.to_str().unwrap(),
                "path": markdown.to_str().unwrap(),
                "images": false,
            }),
        );
        pane.wait_for("[image: pic]");
        std::thread::sleep(std::time::Duration::from_millis(150));
        let text = pane.text();
        assert!(text.contains("[image: pic]"), "{text}");
        assert!(!text.contains("16x16"), "{text}");
        assert!(pane.graphics().is_none());
        assert_eq!(upload_count(&pane), 0);
        let _ = rex;
    }

    #[test]
    fn remote_images_false_shows_reason_while_local_image_works() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-remote-off");
        write_png(&dir.join("local.png"), 16, 16, |_, _| [200, 100, 50]);
        let markdown = dir.join("doc.md");
        std::fs::write(
            &markdown,
            "![local](local.png)\n\n![remote](https://example.com/pic.png?token=secret)\n",
        )
        .unwrap();
        let rex = start_viewer();
        let pane = rex.open(
            CREATOR,
            json!({
                "root": dir.to_str().unwrap(),
                "path": markdown.to_str().unwrap(),
                "remote_images": false,
            }),
        );
        pane.wait(|pane| placement_count(pane) == 1);
        pane.wait_for("remote images disabled");
        let text = pane.text();
        assert!(
            text.contains("[image: remote — remote images disabled]"),
            "{text}"
        );
        assert!(!text.contains("secret"), "{text}");
        let graphics = pane.graphics().unwrap();
        assert_eq!(graphics.images.len(), 1);
        assert_eq!(graphics.placements.len(), 1);
        let _ = rex;
    }

    #[test]
    fn markdown_reload_restarts_image_state_and_renders_new_bytes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-reload");
        let image = dir.join("shape.png");
        write_rgba_png(&image, 16, 16, |_, _| [255, 0, 0, 255]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![pic](shape.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.images.len() == 1
                    && &graphics.images[0].rgba[0..4] == &[255, 0, 0, 255]
            })
        });
        let uploads = upload_count(&pane);
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_rgba_png(&image, 16, 16, |_, _| [0, 0, 255, 255]);
        pane.key("r");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.images.len() == 1
                    && &graphics.images[0].rgba[0..4] == &[0, 0, 255, 255]
            })
        });
        assert!(upload_count(&pane) > uploads, "reload must re-render image");
        let _ = rex;
    }

    #[test]
    fn inactive_markdown_tab_drops_images_and_rerenders_on_return() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-tabs");
        write_png(&dir.join("shape.png"), 16, 16, |_, _| [180, 60, 220]);
        let markdown = dir.join("doc.md");
        let text = dir.join("notes.txt");
        std::fs::write(&markdown, "![pic](shape.png)\n").unwrap();
        std::fs::write(&text, "notes body\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": markdown.to_str().unwrap()},
                    {"kind": "file", "path": text.to_str().unwrap()}
                ],
                "index": 0,
            }),
        )
        .unwrap();
        pane.wait(|pane| placement_count(pane) == 1);
        let uploads = upload_count(&pane);
        pane.key("2");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["tab_index"] == 1)
        });
        pane.wait_for("notes body");
        pane.wait(|pane| pane.graphics().is_none());
        pane.key("1");
        pane.wait(|pane| placement_count(pane) == 1);
        assert!(
            upload_count(&pane) > uploads,
            "returning to markdown must re-render dropped image"
        );
        let _ = rex;
    }

    #[test]
    fn markdown_budget_evicts_lru_and_rerenders_when_visible_again() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-budget");
        let mut markdown = String::new();
        for index in 0..11u8 {
            let file = dir.join(format!("i{index}.png"));
            write_png(&file, 16, 16, move |_, _| [index * 20, 40, 240 - index * 20]);
            markdown.push_str(&format!("![i{index}](i{index}.png)\n\n"));
        }
        let doc = dir.join("doc.md");
        std::fs::write(&doc, markdown).unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &doc);
        pane.wait(|pane| placement_count(pane) == 8);
        let uploads_at_top = upload_count(&pane);
        assert!(uploads_at_top >= 8);

        pane.key("G");
        pane.wait(|pane| {
            placement_count(pane) == 1 && upload_count(pane) > uploads_at_top
        });
        let uploads_at_bottom = upload_count(&pane);

        pane.key("g");
        pane.wait(|pane| {
            placement_count(pane) == 8 && upload_count(pane) > uploads_at_bottom
        });
        let _ = rex;
    }

    #[test]
    fn deactivate_image_tab_drops_pixels_and_requests_but_keeps_view() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let mut tab = image_tab::ImageTab::new(image_tab::ImageView::default());
        let meta = imaging::Meta {
            format: "png".into(),
            width: 4,
            height: 4,
            frames: 1,
            animated: false,
            bytes: 20,
        };
        let view = ViewSpec {
            width: 4,
            height: 4,
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            angle: 0,
            background: imaging::Background::Checkerboard,
        };
        tab.status = image_tab::ImageStatus::Ready;
        tab.meta = Some(meta.clone());
        tab.rendered = Some(std::sync::Arc::new(imaging::Rendered {
            meta,
            frames: std::sync::Arc::new(Vec::new()),
            width: 4,
            height: 4,
        }));
        tab.rendered_view = Some(view.clone());
        tab.requested = Some(image_tab::ImageRequest {
            generation: 3,
            seq: 9,
            view,
        });
        tab.frame = 2;
        tab.view.zoom = 2.0;
        tab.view.angle = 90;
        tab.next_frame_due = Some(Instant::now());
        tab.retry_due = Some(Instant::now());

        deactivate_image_tab(&mut tab);
        assert!(matches!(tab.status, image_tab::ImageStatus::Loading));
        assert!(tab.meta.is_none());
        assert!(tab.rendered.is_none());
        assert!(tab.rendered_view.is_none());
        assert!(tab.requested.is_none());
        assert_eq!(tab.frame, 0);
        assert!(tab.next_frame_due.is_none());
        assert!(tab.retry_due.is_none());
        assert_eq!(tab.view.zoom, 2.0);
        assert_eq!(tab.view.angle, 90);
    }

    #[test]
    fn image_render_queue_full_defers_as_transient_retry_without_error() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let mut viewer = test_viewer(None);
        let tab = Tab::fresh(
            1,
            "/tmp/picture.png".into(),
            "picture.png".into(),
            "image".into(),
            0,
            false,
            false,
            false,
        );
        viewer.tabs.push(tab);
        viewer.active = 0;
        let due = Instant::now() + imaging::POLL;
        viewer.defer_image_render_retry(0, 7, due);
        {
            let tab = &viewer.tabs[0];
            let img = tab.image.as_ref().unwrap();
            assert!(matches!(img.status, image_tab::ImageStatus::Loading));
            assert!(img.error().is_none());
            assert!(img.rendered.is_none());
            assert!(img.requested.is_none());
            assert_eq!(img.generation, 7);
            assert_eq!(img.retry_due, Some(due));
            assert!(!tab.loaded);
            assert!(tab.load_error.is_none());
        }
        let payload = viewer.selection_payload();
        assert_eq!(payload["error"], "");
        assert_eq!(payload["loading"], true);
        assert_eq!(payload["rendered"], false);

        // With an old frame, the Ready status and pixels are retained while
        // the retry is deferred.
        let meta = imaging::Meta {
            format: "png".into(),
            width: 4,
            height: 4,
            frames: 1,
            animated: false,
            bytes: 20,
        };
        let view = ViewSpec {
            width: 4,
            height: 4,
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            angle: 0,
            background: imaging::Background::Checkerboard,
        };
        let rendered = std::sync::Arc::new(imaging::Rendered {
            meta,
            frames: std::sync::Arc::new(Vec::new()),
            width: 4,
            height: 4,
        });
        {
            let tab = &mut viewer.tabs[0];
            tab.loaded = true;
            tab.image.as_mut().unwrap().set_rendered(rendered, view);
        }
        let due = Instant::now() + imaging::POLL;
        viewer.defer_image_render_retry(0, 8, due);
        let tab = &viewer.tabs[0];
        let img = tab.image.as_ref().unwrap();
        assert!(matches!(img.status, image_tab::ImageStatus::Ready));
        assert!(img.error().is_none());
        assert!(img.rendered.is_some());
        assert!(img.requested.is_none());
        assert_eq!(img.generation, 8);
        assert_eq!(img.retry_due, Some(due));
        assert!(tab.loaded);
    }

    #[test]
    fn mouse_clicks_tab_bar_with_unicode_widths_and_wheel_scrolls_tabs() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("mouse-tabs");
        let text = dir.join("a.txt");
        let unicode = dir.join("笔记.txt");
        let shape = dir.join("shape.png");
        let markdown = dir.join("doc.md");
        let mut text_body = String::new();
        for index in 0..40 {
            text_body.push_str(&format!("line {index}\n"));
        }
        std::fs::write(&text, text_body).unwrap();
        std::fs::write(&unicode, "unicode tab\n").unwrap();
        write_png(&shape, 16, 16, |_, _| [10, 200, 100]);
        let mut md_body = String::from("![pic](shape.png)\n\n");
        for index in 0..30 {
            md_body.push_str(&format!("end {index}\n\n"));
        }
        std::fs::write(&markdown, md_body).unwrap();

        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": text.to_str().unwrap()},
                    {"kind": "file", "path": unicode.to_str().unwrap()},
                    {"kind": "file", "path": markdown.to_str().unwrap()},
                ],
                "mode": "tabs",
                "index": 0,
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "a.txt" && current["loaded"] == true
        });

        let width = |label: &str| -> u16 {
            u16::try_from(rex_block::ratatui::text::Span::raw(label).width()).unwrap()
        };
        let tab0 = width(" [1]*a.txt ");
        let tab1 = width(" [2] 笔记.txt ");
        // Click the unicode-named middle tab using display-width geometry.
        pane.click(tab0 + 2, 1);
        wait_current(&pane, |current| {
            current["name"] == "笔记.txt" && current["tab_index"] == 1
        });
        // Click the third tab after the wide unicode label.
        pane.click(tab0 + tab1 + 2, 1);
        wait_current(&pane, |current| {
            current["name"] == "doc.md"
                && current["tab_index"] == 2
                && current["is_markdown"] == true
        });
        pane.wait(|pane| placement_count(pane) == 1);
        // The last cell of the unicode label belongs to that tab.
        pane.click(tab0 + tab1 - 1, 1);
        wait_current(&pane, |current| current["name"] == "笔记.txt");
        // Back to the markdown tab; wheel down then up scrolls by 3 and keeps
        // inline image sync working.
        pane.click(tab0 + tab1 + 2, 1);
        wait_current(&pane, |current| current["name"] == "doc.md");
        pane.wait(|pane| placement_count(pane) == 1);
        pane.scroll(1, 10, 10);
        wait_current(&pane, |current| {
            current["scroll"] == 3 && current["name"] == "doc.md"
        });
        pane.wait(|pane| placement_count(pane) == 0);
        pane.scroll(-1, 10, 10);
        wait_current(&pane, |current| current["scroll"] == 0);
        pane.wait(|pane| placement_count(pane) == 1);

        // Text tab: wheel up/down scrolls by 3 through scroll_by.
        pane.click(1, 1);
        wait_current(&pane, |current| {
            current["name"] == "a.txt" && current["loaded"] == true
        });
        pane.scroll(1, 10, 10);
        wait_current(&pane, |current| current["scroll"] == 3);
        pane.scroll(-1, 10, 10);
        wait_current(&pane, |current| current["scroll"] == 0);

        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mouse_wheel_zooms_image_and_drag_pans_only_active_image_content() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("mouse-image");
        let image = dir.join("pic.png");
        let notes = dir.join("notes.txt");
        write_png(&image, 8, 4, |_, _| [30, 80, 200]);
        let mut body = String::new();
        for index in 0..40 {
            body.push_str(&format!("note {index}\n"));
        }
        std::fs::write(&notes, body).unwrap();

        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "image", "path": image.to_str().unwrap()},
                    {"kind": "file", "path": notes.to_str().unwrap()},
                ],
                "mode": "tabs",
                "index": 0,
            }),
        )
        .unwrap();
        pane.wait(|pane| pane.picture().is_some());
        let start = pane.call("current_file", json!({})).unwrap();
        assert_eq!(start["image"], true);
        assert_eq!(start["name"], "pic.png");
        assert_eq!(start["zoom"], 1.0);

        // Wheel up zooms out by 1/ZOOM_STEP; wheel down zooms in.
        pane.scroll(-1, 10, 10);
        let out = wait_current(&pane, |current| {
            current["zoom"].as_f64().unwrap() < 0.999
        });
        let out_zoom = out["zoom"].as_f64().unwrap();
        assert!((out_zoom - 0.8).abs() < 1e-3, "{out}");
        pane.scroll(1, 10, 10);
        let back = wait_current(&pane, |current| {
            current["zoom"].as_f64().unwrap() > out_zoom
        });
        assert!(
            (back["zoom"].as_f64().unwrap() - 1.0).abs() < 1e-3,
            "{back}"
        );

        // A drag on the status row (outside content) is ignored; a drag inside
        // image content pans by the cell delta.
        pane.drag(10, 23, 14, 23);
        pane.drag(20, 10, 22, 10);
        let panned = wait_current(&pane, |current| {
            current["center_x"].as_f64().unwrap() < 0.5
        });
        assert!(
            (panned["center_x"].as_f64().unwrap() - 0.3).abs() < 1e-3,
            "{panned}"
        );
        assert!(
            (panned["center_y"].as_f64().unwrap() - 0.5).abs() < 1e-3,
            "{panned}"
        );

        // Release ended the drag: a hover Move does not pan, and the next
        // drag starts fresh from its press position.
        pane.point(30, 10);
        pane.drag(20, 10, 21, 10);
        let panned_again = wait_current(&pane, |current| {
            (current["center_x"].as_f64().unwrap() - 0.2).abs() < 1e-3
        });
        assert!(
            (panned_again["center_x"].as_f64().unwrap() - 0.2).abs() < 1e-3,
            "{panned_again}"
        );

        // Drag and wheel on a text tab scroll it, and dragging there leaves the
        // image tab's pan/zoom unchanged when switching back.
        let notes_x = rex_block::ratatui::text::Span::raw(" [1]*pic.png ").width() as u16 + 2;
        pane.click(notes_x, 1);
        wait_current(&pane, |current| {
            current["name"] == "notes.txt"
                && current["image"] == false
                && current["loaded"] == true
        });
        pane.drag(10, 3, 14, 6);
        pane.scroll(1, 10, 5);
        wait_current(&pane, |current| current["scroll"] == 3);
        pane.click(1, 1);
        let restored = wait_current(&pane, |current| {
            current["name"] == "pic.png" && current["image"] == true
        });
        assert!(
            (restored["center_x"].as_f64().unwrap() - 0.2).abs() < 1e-3,
            "{restored}"
        );
        assert!(
            (restored["center_y"].as_f64().unwrap() - 0.5).abs() < 1e-3,
            "{restored}"
        );
        assert!(
            (restored["zoom"].as_f64().unwrap() - 1.0).abs() < 1e-3,
            "{restored}"
        );
        pane.wait(|pane| pane.picture().is_some());

        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_animated_gif_advances_uploads_and_pauses_when_hidden() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-anim-hidden");
        let gif = dir.join("anim.gif");
        write_gif_sized(
            &gif,
            16,
            16,
            &[
                ([255, 0, 0], 300),
                ([0, 255, 0], 300),
                ([0, 0, 255], 300),
            ],
        );
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![anim](anim.gif)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([255, 0, 0, 255])
        });
        let uploads_initial = upload_count(&pane);
        pane.wait(|pane| first_graphics_pixel(pane) == Some([0, 255, 0, 255]));
        assert!(
            upload_count(&pane) > uploads_initial,
            "frame advance must upload the new frame"
        );
        let graphics = pane.graphics().unwrap();
        assert_eq!(graphics.images.len(), 1);
        assert_eq!(graphics.placements.len(), 1);
        assert_eq!((graphics.images[0].width, graphics.images[0].height), (16, 16));
        assert_eq!(graphics.images[0].rgba.len(), 16 * 16 * 4);
        let placement = &graphics.placements[0];
        assert_eq!(
            placement.area,
            rex_block::ratatui::layout::Rect::new(1, 1, 2, 1)
        );
        assert_eq!(placement.image, graphics.images[0].id);
        assert_eq!(placement.z, -1);
        pane.wait(|pane| first_graphics_pixel(pane) == Some([0, 0, 255, 255]));

        // Hiding the pane pauses the frame timer. If frames kept advancing
        // while hidden, two steps would have moved blue to green.
        pane.hide();
        wait_auto_hidden(&pane, true);
        std::thread::sleep(std::time::Duration::from_millis(700));
        pane.view();
        pane.wait(|pane| placement_count(pane) == 1);
        assert_eq!(first_graphics_pixel(&pane), Some([0, 0, 255, 255]));
        let uploads_after_show = upload_count(&pane);
        pane.wait(|pane| first_graphics_pixel(pane) != Some([0, 0, 255, 255]));
        assert!(
            upload_count(&pane) > uploads_after_show,
            "showing the pane must resume frame updates"
        );
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_animated_gif_pauses_when_closed_and_resumes_on_undo() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-anim-closed");
        let gif = dir.join("anim.gif");
        write_gif_sized(
            &gif,
            16,
            16,
            &[
                ([255, 0, 0], 800),
                ([0, 255, 0], 800),
                ([0, 0, 255], 800),
            ],
        );
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![anim](anim.gif)\n\ntext after\n\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| first_graphics_pixel(pane) == Some([255, 0, 0, 255]));
        pane.close();
        wait_auto_hidden(&pane, true);
        std::thread::sleep(std::time::Duration::from_millis(900));
        pane.undo_close();
        wait_auto_hidden(&pane, false);
        let drawings_before_key = pane.drawings();
        pane.key("G");
        pane.wait(|pane| pane.drawings() > drawings_before_key);
        assert_eq!(
            first_graphics_pixel(&pane),
            Some([255, 0, 0, 255]),
            "closed pane must not advance frames"
        );
        pane.key("g");
        pane.wait(|pane| placement_count(pane) == 1);
        pane.wait(|pane| first_graphics_pixel(pane) != Some([255, 0, 0, 255]));
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_animated_gif_partial_visibility_does_not_advance_or_upload() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-anim-partial");
        let gif = dir.join("tall.gif");
        write_gif_sized(
            &gif,
            16,
            32,
            &[
                ([255, 0, 0], 300),
                ([0, 255, 0], 300),
                ([0, 0, 255], 300),
            ],
        );
        let markdown = dir.join("doc.md");
        std::fs::write(
            &markdown,
            "![anim](tall.gif)\n\nline one\n\nline two\n\nline three\n\n",
        )
        .unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([255, 0, 0, 255])
        });
        pane.key("j");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.is_empty() && graphics.images.len() == 1
            })
        });
        let uploads_partial = upload_count(&pane);
        assert_eq!(first_graphics_pixel(&pane), Some([255, 0, 0, 255]));
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert_eq!(
            upload_count(&pane),
            uploads_partial,
            "partially visible animated image must not advance or upload frames"
        );
        assert_eq!(first_graphics_pixel(&pane), Some([255, 0, 0, 255]));
        pane.key("k");
        pane.wait(|pane| placement_count(pane) == 1);
        pane.wait(|pane| first_graphics_pixel(pane) != Some([255, 0, 0, 255]));
        assert!(
            upload_count(&pane) > uploads_partial,
            "fully visible animated image must resume advancing"
        );
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_animated_gif_pauses_on_inactive_tab_and_rerenders_on_return() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-anim-tabs");
        let gif = dir.join("anim.gif");
        write_gif_sized(
            &gif,
            16,
            16,
            &[
                ([255, 0, 0], 300),
                ([0, 255, 0], 300),
                ([0, 0, 255], 300),
            ],
        );
        let markdown = dir.join("doc.md");
        let text = dir.join("notes.txt");
        std::fs::write(&markdown, "![anim](anim.gif)\n").unwrap();
        std::fs::write(&text, "notes\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": markdown.to_str().unwrap()},
                    {"kind": "file", "path": text.to_str().unwrap()}
                ],
                "index": 0,
            }),
        )
        .unwrap();
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([255, 0, 0, 255])
        });
        let uploads_before_switch = upload_count(&pane);
        pane.key("2");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["tab_index"] == 1 && current["image"] == false)
        });
        pane.wait_for("notes");
        pane.wait(|pane| pane.graphics().is_none());
        std::thread::sleep(std::time::Duration::from_millis(700));
        pane.key("1");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["tab_index"] == 0)
        });
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([255, 0, 0, 255])
        });
        assert!(
            upload_count(&pane) > uploads_before_switch,
            "returning to the tab must re-render the dropped animated image"
        );
        pane.wait(|pane| first_graphics_pixel(pane) != Some([255, 0, 0, 255]));
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_static_image_stays_still_without_frame_timers() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-static-timer");
        write_png(&dir.join("still.png"), 16, 16, |_, _| [20, 200, 120]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![still](still.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([20, 200, 120, 255])
        });
        let uploads = upload_count(&pane);
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(upload_count(&pane), uploads);
        assert_eq!(first_graphics_pixel(&pane), Some([20, 200, 120, 255]));
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
