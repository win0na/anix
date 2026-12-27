//! Inline Markdown images: source classification, workspace path
//! confinement, layout mapping, per-tab image state, and fetch/render flow.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rex_block::ratatui::layout::Rect;
use rex_block::Cx;

use super::markdown::{MarkdownDoc, MarkdownImage};
use super::style::line_text;
use crate::imaging::fetch::{FetchJobs, FetchOutcome, MAX_REMOTE_BYTES};
use crate::imaging::{
    self, GraphicOutcome, GraphicRenderMode, GraphicRendered, GraphicSource, Meta,
};

/// Per active Markdown tab memory budget for retained RGBA, fetched bytes and
/// pending submitted bytes plus work reservations.
pub const IMAGE_MEMORY_BUDGET: usize = 32 * 1024 * 1024;
/// Conservative reservation for one in-flight graphic render (probe or final):
/// the largest RGBA a `GraphicRendered` may hold (all frames of an animated
/// render, bounded by the animation byte cap).
pub const RENDER_RESERVATION_BYTES: usize = {
    let still = imaging::GRAPHIC_MAX_PIXELS as usize * 4;
    if still > imaging::GRAPHIC_ANIM_MAX_BYTES {
        still
    } else {
        imaging::GRAPHIC_ANIM_MAX_BYTES
    }
};
/// Conservative reservation for one in-flight remote fetch.
pub const FETCH_RESERVATION_BYTES: usize = MAX_REMOTE_BYTES;
/// Maximum retained ready slots per active tab.
pub const MAX_RETAINED_READY: usize = 8;
/// Maximum visible slots processed per sync.
pub const MAX_ACTIVE_SLOTS: usize = 8;
pub const PROBE_WIDTH: u32 = 64;
pub const PROBE_HEIGHT: u32 = 64;
pub const REMOTE_DISABLED_REASON: &str = "remote images disabled";
const UNSUPPORTED_SCHEME_REASON: &str = "unsupported image scheme";

const MAX_URL_LEN: usize = 2048;
const MAX_POLL: Duration = imaging::POLL;

// ---------------------------------------------------------------------------
// Source classification and error redaction
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceClass {
    Local,
    Remote,
    Unsupported,
}

/// Classifies a Markdown image destination. `http://` and `https://`
/// (case-insensitive) are remote; any other URI scheme is unsupported;
/// everything else is a local path.
pub fn classify_source(source: &str) -> SourceClass {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return SourceClass::Local;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return SourceClass::Remote;
    }
    if has_scheme(trimmed) {
        return SourceClass::Unsupported;
    }
    SourceClass::Local
}

fn has_scheme(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    for ch in chars {
        if ch == ':' {
            return true;
        }
        if matches!(ch, '/' | '?' | '#') {
            return false;
        }
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')) {
            return false;
        }
    }
    false
}

fn split_scheme_prefix(text: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = text.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')) {
        return None;
    }
    Some((scheme, rest))
}

fn strip_query_fragment(text: &str) -> &str {
    let end = text.find(['?', '#']).unwrap_or(text.len());
    &text[..end]
}

fn authority_has_host_name(authority: &str) -> bool {
    if authority.starts_with('[') {
        return true;
    }
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host);
    !host.is_empty()
        && (host.contains('.')
            || host.eq_ignore_ascii_case("localhost")
            || host.chars().all(|ch| ch.is_ascii_digit()))
}

fn authority_has_host_marker(authority: &str) -> bool {
    authority.contains('.') || authority.contains('[') || authority.contains(']')
}

fn authority_is_safe_host_port(authority: &str) -> bool {
    if authority.starts_with('[') {
        let Some(close) = authority.find(']') else {
            return false;
        };
        let rest = &authority[close + 1..];
        return rest.is_empty()
            || rest.strip_prefix(':').is_some_and(|port| {
                !port.is_empty() && port.chars().all(|ch| ch.is_ascii_digit())
            });
    }
    if !authority_has_host_marker(authority) {
        return false;
    }
    match authority.rsplit_once(':') {
        None => true,
        Some((host, port)) => {
            !host.is_empty()
                && !port.is_empty()
                && port.chars().all(|ch| ch.is_ascii_digit())
        }
    }
}

fn render_redacted(scheme: &str, slash: &str, clean: &str) -> String {
    if clean.is_empty() || clean.starts_with('/') || clean.starts_with('\\') {
        return format!("{scheme}:<redacted>");
    }
    format!("{scheme}:{slash}{clean}")
}

/// Redacts one authority-like segment after a scheme delimiter. Userinfo is
/// removed before query/fragment stripping so malformed credentials hidden
/// behind a raw `?` or `#` cannot survive; ambiguous post-`@` query/fragment
/// text is never promoted into a host.
fn redact_hierarchical(scheme: &str, slash: &str, after: &str) -> String {
    let path_start = after.find(['/', '\\']).unwrap_or(after.len());
    let head = &after[..path_start];
    let tail = &after[path_start..];
    if let Some(qf_pos) = head.find(['?', '#']) {
        let authority = &head[..qf_pos];
        let rest_head = &head[qf_pos..];
        if let Some((_, host)) = authority.rsplit_once('@') {
            return render_redacted(scheme, slash, strip_query_fragment(host));
        }
        if !rest_head.contains('@') {
            return render_redacted(scheme, slash, strip_query_fragment(after));
        }
        if authority_is_safe_host_port(authority) {
            return render_redacted(scheme, slash, strip_query_fragment(after));
        }
        if !authority.contains(':') {
            return if slash == "//" {
                format!("{scheme}://<redacted>")
            } else {
                format!("{scheme}:<redacted>")
            };
        }
        let immediate = rest_head.starts_with("?@") || rest_head.starts_with("#@");
        let credential_like = authority.rsplit_once(':').is_some_and(|(host, port)| {
            !host.is_empty()
                && !port.is_empty()
                && !port.chars().all(|ch| ch.is_ascii_digit())
                && !authority_has_host_name(authority)
        });
        if immediate && credential_like {
            let after_at = &rest_head[2..];
            let mut combined = String::with_capacity(after_at.len() + tail.len());
            combined.push_str(after_at);
            combined.push_str(tail);
            return render_redacted(scheme, slash, strip_query_fragment(&combined));
        }
        return format!("{scheme}:<redacted>");
    }
    let without_userinfo = match head.rsplit_once('@') {
        Some((_, host)) => {
            let mut combined = String::with_capacity(host.len() + tail.len());
            combined.push_str(host);
            combined.push_str(tail);
            combined
        }
        None => after.to_owned(),
    };
    render_redacted(scheme, slash, strip_query_fragment(&without_userinfo))
}

fn redact_raw(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let redacted = match split_scheme_prefix(trimmed) {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("data") => {
            format!("{scheme}:<redacted>")
        }
        Some((scheme, rest)) if rest.starts_with("//") => {
            redact_hierarchical(scheme, "//", &rest[2..])
        }
        Some((scheme, rest)) if rest.starts_with('/') => {
            redact_hierarchical(scheme, "/", &rest[1..])
        }
        Some((scheme, _)) => format!("{scheme}:<redacted>"),
        None => strip_query_fragment(trimmed).to_owned(),
    };
    redacted.chars().take(MAX_URL_LEN).collect()
}

/// Pathless HTTP(S) URLs whose raw query/fragment contains `@` can hide
/// credentials after a single-label host or host:port prefix (for example
/// `http://user:123#@example.com/path`). Parsing accepts the prefix as a host
/// and would display it, so ambiguous forms get a conservative redacted label.
fn raw_http_has_ambiguous_credentials(input: &str) -> bool {
    let Some((_, rest)) = input.split_once("://") else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.contains('@') {
        return false;
    }
    let Some(delimiter) = rest[authority_end..].chars().next() else {
        return false;
    };
    if !matches!(delimiter, '?' | '#') {
        return false;
    }
    let tail = &rest[authority_end + delimiter.len_utf8()..];
    if !tail.contains('@') {
        return false;
    }
    !authority_has_host_marker(authority)
}

/// Normalizes a remote URL for job correlation the same way the fetch worker
/// reports `FetchOutcome::url`: parsed HTTP(S) URLs lose their fragment and
/// invalid or non-HTTP inputs are stripped of userinfo, query and fragment.
pub fn normalize_remote_url(source: &str) -> String {
    let trimmed = source.trim();
    match url::Url::parse(trimmed) {
        Ok(mut url) => {
            url.set_fragment(None);
            if matches!(url.scheme(), "http" | "https") {
                url.as_str().to_owned()
            } else {
                redact_raw(trimmed)
            }
        }
        Err(_) => redact_raw(trimmed),
    }
}

fn redact_url(url: &url::Url) -> String {
    let Some(host) = url.host() else {
        return "<invalid url>".to_owned();
    };
    let mut out = String::new();
    out.push_str(url.scheme());
    out.push_str("://");
    match host {
        url::Host::Domain(name) => out.push_str(name),
        url::Host::Ipv4(ip) => out.push_str(&ip.to_string()),
        url::Host::Ipv6(ip) => {
            out.push('[');
            out.push_str(&ip.to_string());
            out.push(']');
        }
    }
    if let Some(port) = url.port() {
        out.push(':');
        out.push_str(&port.to_string());
    }
    out.push_str(url.path());
    out
}

/// User-facing source text. Remote HTTP(S) URLs are reduced to origin + path
/// so query strings and fragments never appear in errors or placeholders.
/// Unsupported and malformed URL-like sources are likewise stripped of
/// userinfo, query and fragment; data URIs collapse to a short label.
pub fn redacted_source(source: &str) -> String {
    let trimmed = source.trim();
    if let Ok(url) = url::Url::parse(trimmed)
        && matches!(url.scheme(), "http" | "https")
    {
        if raw_http_has_ambiguous_credentials(trimmed) {
            return format!("{}://<redacted>", url.scheme());
        }
        return redact_url(&url);
    }
    redact_raw(trimmed)
}

fn local_error(source: &str, reason: &str) -> String {
    format!("{}: {reason}", source)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err("invalid percent escape".to_owned());
            }
            let Some(high) = hex_value(bytes[index + 1]) else {
                return Err("invalid percent escape".to_owned());
            };
            let Some(low) = hex_value(bytes[index + 2]) else {
                return Err("invalid percent escape".to_owned());
            };
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "path is not valid UTF-8".to_owned())
}

/// Resolves a local Markdown image destination and confines it to the
/// workspace root. The root is `ViewerOptions.root` when non-empty, otherwise
/// the canonical parent directory of the Markdown file. Relative destinations
/// resolve against the Markdown file's parent. Absolute destinations are
/// allowed only when the canonical target stays inside the root.
pub fn resolve_local_image(
    source: &str,
    markdown_path: &str,
    root: Option<&str>,
) -> Result<String, String> {
    let original = source.trim();
    if original.is_empty() {
        return Err(local_error(source, "empty image path"));
    }
    if original.contains('\0') {
        return Err(local_error(original, "path contains NUL"));
    }
    if original.contains('?') || original.contains('#') {
        return Err(local_error(
            original,
            "unsupported local query or fragment",
        ));
    }
    let decoded = percent_decode(original).map_err(|reason| local_error(original, &reason))?;
    if decoded.contains('\0') {
        return Err(local_error(original, "path contains NUL"));
    }
    let md_parent = Path::new(markdown_path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let root_path = match root.map(str::trim).filter(|value| !value.is_empty()) {
        Some(raw_root) => std::fs::canonicalize(raw_root).map_err(|error| {
            local_error(
                original,
                &format!("workspace root {raw_root}: {error}"),
            )
        })?,
        None => std::fs::canonicalize(md_parent)
            .map_err(|error| local_error(original, &format!("markdown directory: {error}")))?,
    };
    let decoded_path = Path::new(&decoded);
    let candidate = if decoded_path.is_absolute() {
        decoded_path.to_path_buf()
    } else {
        md_parent.join(decoded_path)
    };
    let canonical = std::fs::canonicalize(&candidate).map_err(|error| {
        local_error(
            original,
            &format!("{}: {error}", candidate.display()),
        )
    })?;
    if !canonical.starts_with(&root_path) {
        return Err(local_error(original, "outside the workspace root"));
    }
    let metadata = std::fs::metadata(&canonical).map_err(|error| {
        local_error(original, &format!("{}: {error}", canonical.display()))
    })?;
    let file_type = metadata.file_type();
    if file_type.is_dir() {
        return Err(local_error(original, "is a directory"));
    }
    if !file_type.is_file() {
        return Err(local_error(original, "not a regular file"));
    }
    canonical
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| local_error(original, "path is not valid UTF-8"))
}

// ---------------------------------------------------------------------------
// Sizing and display layout
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLayout {
    pub rows: u16,
    pub cols: u16,
    pub width_px: u32,
    pub height_px: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkdownGeometry {
    pub content_start: u16,
    pub content_cols: u16,
    pub content_rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutFit {
    NoRoom,
    TooLarge(String),
}

fn ceil_div(numerator: u64, denominator: u64) -> u64 {
    if denominator == 0 {
        return 0;
    }
    numerator.div_ceil(denominator)
}

fn within_graphic_caps(width_px: u64, height_px: u64, max_pixels: u64) -> bool {
    width_px <= u64::from(imaging::GRAPHIC_MAX_SIDE)
        && height_px <= u64::from(imaging::GRAPHIC_MAX_SIDE)
        && width_px.saturating_mul(height_px) <= max_pixels
}

/// Graphics pixel cap for a render of `meta`: animated images use the smaller
/// per-frame animation cap, still images keep the still cap.
pub fn graphic_pixel_cap(meta: &Meta) -> u64 {
    if meta.frames > 1 || meta.animated {
        imaging::GRAPHIC_ANIM_MAX_FRAME_PIXELS
    } else {
        imaging::GRAPHIC_MAX_PIXELS
    }
}

/// Render mode for the final inline graphic of `meta`.
pub fn final_render_mode(meta: &Meta) -> GraphicRenderMode {
    if meta.frames > 1 || meta.animated {
        GraphicRenderMode::Animated
    } else {
        GraphicRenderMode::Still
    }
}

/// Computes the exact cell and pixel box for an inline image from its source
/// dimensions and the Markdown content geometry.
pub fn image_layout_for_meta(
    meta: &Meta,
    content_cols: u16,
    content_rows: u16,
    cell_width: u16,
    cell_height: u16,
) -> Result<ImageLayout, LayoutFit> {
    if meta.width == 0 || meta.height == 0 {
        return Err(LayoutFit::TooLarge("invalid image dimensions".into()));
    }
    if content_cols <= 2 || content_rows == 0 || cell_width == 0 || cell_height == 0 {
        return Err(LayoutFit::NoRoom);
    }
    let cw = u64::from(cell_width);
    let ch = u64::from(cell_height);
    let pw = u64::from(meta.width);
    let ph = u64::from(meta.height);
    let max_cols = u64::from(content_cols.saturating_sub(2).min(80).max(1));
    let max_rows = u64::from(content_rows.min(24).max(1));
    let max_pixels = graphic_pixel_cap(meta);
    if cw > u64::from(imaging::GRAPHIC_MAX_SIDE)
        || ch > u64::from(imaging::GRAPHIC_MAX_SIDE)
        || cw.saturating_mul(ch) > max_pixels
    {
        return Err(LayoutFit::TooLarge(
            "image cell size exceeds graphics limits".into(),
        ));
    }

    let natural_cols = ceil_div(pw, cw).max(1);
    let mut cols = natural_cols.min(max_cols).max(1);
    let mut rows = ceil_div(cols * cw * ph, pw * ch).max(1);
    if rows > max_rows {
        rows = max_rows;
        cols = ((rows * ch * pw) / (ph * cw)).clamp(1, max_cols);
    }
    cols = cols.clamp(1, max_cols);
    rows = rows.clamp(1, max_rows);

    let mut box_w = cols * cw;
    let mut box_h = rows * ch;
    while !within_graphic_caps(box_w, box_h, max_pixels) {
        if cols <= 1 && rows <= 1 {
            return Err(LayoutFit::TooLarge(
                "image cell size exceeds graphics limits".into(),
            ));
        }
        let scale_w = f64::from(imaging::GRAPHIC_MAX_SIDE) / box_w as f64;
        let scale_h = f64::from(imaging::GRAPHIC_MAX_SIDE) / box_h as f64;
        let scale_p =
            (max_pixels as f64 / (box_w as f64 * box_h as f64)).sqrt();
        let scale = 1.0_f64.min(scale_w).min(scale_h).min(scale_p);
        let scaled_cols = ((cols as f64 * scale).floor() as u64).clamp(1, cols);
        let scaled_rows = ((rows as f64 * scale).floor() as u64).clamp(1, rows);
        let (next_cols, next_rows) = if scaled_cols == cols && scaled_rows == rows {
            if cols >= rows && cols > 1 {
                (cols - 1, rows)
            } else if rows > 1 {
                (cols, rows - 1)
            } else if cols > 1 {
                (cols - 1, rows)
            } else {
                return Err(LayoutFit::TooLarge(
                    "image cell size exceeds graphics limits".into(),
                ));
            }
        } else {
            (scaled_cols, scaled_rows)
        };
        cols = next_cols;
        rows = next_rows;
        box_w = cols * cw;
        box_h = rows * ch;
    }
    Ok(ImageLayout {
        rows: rows as u16,
        cols: cols as u16,
        width_px: box_w as u32,
        height_px: box_h as u32,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutRow {
    /// Regular document line.
    Doc { line: usize },
    /// One display row showing placeholder text instead of the document line.
    Placeholder { id: usize, text: String },
    /// One of the reserved blank rows for a ready image.
    Reserved { id: usize, row: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSlotDisplay {
    pub display_line: usize,
    pub rows: usize,
    pub cols: usize,
    pub width_px: u32,
    pub height_px: u32,
}

/// Single source of truth mapping document lines to display rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownLayout {
    pub content_len: usize,
    pub rows: Vec<LayoutRow>,
    pub slot_display_lines: BTreeMap<usize, ImageSlotDisplay>,
}

fn placeholder_with_prefix(
    doc_line: &super::style::StyledLine,
    replacement: &str,
) -> String {
    let text = line_text(doc_line);
    match text.find("[image:") {
        Some(index) => format!("{}{}", &text[..index], replacement),
        None => replacement.to_owned(),
    }
}

impl MarkdownLayout {
    pub fn compute(doc: &MarkdownDoc, states: Option<&MarkdownImagesState>) -> Self {
        let mut image_by_line: BTreeMap<usize, &MarkdownImage> = BTreeMap::new();
        for image in &doc.images {
            image_by_line.insert(image.line, image);
        }
        let mut rows = Vec::new();
        let mut slot_display_lines = BTreeMap::new();
        for (line_index, line) in doc.lines.iter().enumerate() {
            let Some(image) = image_by_line.get(&line_index).copied() else {
                rows.push(LayoutRow::Doc { line: line_index });
                continue;
            };
            let state = states.and_then(|states| states.slots.get(&image.id));
            if let Some(state) = state {
                match &state.status {
                    InlineStatus::Ready => {
                        if let Some(layout) = state.layout {
                            let display_line = rows.len();
                            let row_count = usize::from(layout.rows.max(1));
                            let col_count = usize::from(layout.cols);
                            slot_display_lines.insert(
                                image.id,
                                ImageSlotDisplay {
                                    display_line,
                                    rows: row_count,
                                    cols: col_count,
                                    width_px: layout.width_px,
                                    height_px: layout.height_px,
                                },
                            );
                            for row in 0..row_count {
                                rows.push(LayoutRow::Reserved {
                                    id: image.id,
                                    row: row.min(u16::MAX as usize) as u16,
                                });
                            }
                            continue;
                        }
                    }
                    InlineStatus::Error(_) | InlineStatus::Disabled(_) => {
                        if let Some(replacement) = state.placeholder_text() {
                            let display_line = rows.len();
                            slot_display_lines.insert(
                                image.id,
                                ImageSlotDisplay {
                                    display_line,
                                    rows: 1,
                                    cols: 0,
                                    width_px: 0,
                                    height_px: 0,
                                },
                            );
                            let text = placeholder_with_prefix(line, &replacement);
                            rows.push(LayoutRow::Placeholder {
                                id: image.id,
                                text,
                            });
                            continue;
                        }
                    }
                    InlineStatus::Pending
                    | InlineStatus::MetaKnown
                    | InlineStatus::Rendering => {}
                }
            }
            let display_line = rows.len();
            slot_display_lines.insert(
                image.id,
                ImageSlotDisplay {
                    display_line,
                    rows: 1,
                    cols: 0,
                    width_px: 0,
                    height_px: 0,
                },
            );
            rows.push(LayoutRow::Doc { line: line_index });
        }
        MarkdownLayout {
            content_len: rows.len(),
            rows,
            slot_display_lines,
        }
    }

    pub fn visible_slots(&self, scroll: usize, visible_rows: usize) -> Vec<usize> {
        if visible_rows == 0 {
            return Vec::new();
        }
        let end = scroll.saturating_add(visible_rows);
        let mut entries: Vec<(usize, usize)> = self
            .slot_display_lines
            .iter()
            .filter(|(_, slot)| {
                let rows = slot.rows.max(1);
                slot.display_line < end && slot.display_line.saturating_add(rows) > scroll
            })
            .map(|(id, slot)| (slot.display_line, *id))
            .collect();
        entries.sort_unstable();
        entries.into_iter().map(|(_, id)| id).collect()
    }

    pub fn slot_fully_visible(&self, id: usize, scroll: usize, visible_rows: usize) -> bool {
        let Some(slot) = self.slot_display_lines.get(&id) else {
            return false;
        };
        if slot.rows == 0 || visible_rows == 0 {
            return false;
        }
        slot.display_line >= scroll
            && slot.display_line.saturating_add(slot.rows) <= scroll.saturating_add(visible_rows)
    }

    /// Placement rectangle for a fully visible ready slot, or `None` when it is
    /// partial/offscreen or would leave the content rectangle.
    pub fn placement_area(
        &self,
        id: usize,
        scroll: usize,
        content_start: u16,
        content_cols: u16,
        content_rows: u16,
    ) -> Option<Rect> {
        let slot = self.slot_display_lines.get(&id)?;
        if slot.rows == 0 || slot.cols == 0 || slot.width_px == 0 || slot.height_px == 0 {
            return None;
        }
        if !self.slot_fully_visible(id, scroll, usize::from(content_rows)) {
            return None;
        }
        let offset = slot.display_line.checked_sub(scroll)?;
        let offset = u16::try_from(offset).ok()?;
        let y = content_start.checked_add(offset)?;
        let height = u16::try_from(slot.rows).ok()?;
        let width = u16::try_from(slot.cols).ok()?;
        if y.checked_add(height)? > content_start.checked_add(content_rows)? {
            return None;
        }
        let x = 1u16;
        if x.checked_add(width)? > content_cols {
            return None;
        }
        if y.checked_add(height)? > content_start.saturating_add(content_rows) {
            return None;
        }
        Some(Rect::new(x, y, width, height))
    }
}

// ---------------------------------------------------------------------------
// Per-tab image state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Local,
    Remote,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineStatus {
    Pending,
    MetaKnown,
    Rendering,
    Ready,
    Error(String),
    Disabled(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineRequest {
    pub seq: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub key: String,
    pub mode: GraphicRenderMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineFetchRequest {
    pub seq: u64,
    pub request_id: u64,
    pub url: String,
}

#[derive(Clone, Debug)]
pub struct FetchedHandle {
    pub key: String,
    pub bytes: Arc<Vec<u8>>,
    /// Fetch metadata retained alongside the key for inspection.
    #[allow(dead_code)]
    pub final_url: String,
    #[allow(dead_code)]
    pub version: u64,
}

#[derive(Clone, Debug)]
pub struct InlineImageState {
    pub id: usize,
    pub stream: u64,
    pub alt: String,
    /// Captured from the Markdown image title; placeholders use `alt`.
    #[allow(dead_code)]
    pub title: Option<String>,
    pub source: String,
    pub kind: SourceKind,
    pub status: InlineStatus,
    pub local_path: Option<String>,
    pub url: Option<String>,
    pub fetched: Option<FetchedHandle>,
    pub fetch_request: Option<InlineFetchRequest>,
    pub render_request: Option<InlineRequest>,
    pub next_generation: u64,
    pub meta: Option<Meta>,
    pub rendered: Option<Arc<GraphicRendered>>,
    pub rendered_version: u64,
    pub frame: usize,
    pub next_frame_due: Option<Instant>,
    pub layout: Option<ImageLayout>,
    pub last_used: u64,
    pub retry_due: Option<Instant>,
}

impl InlineImageState {
    fn new(image: &MarkdownImage, stream: u64, remote_enabled: bool) -> Self {
        let source = image.source.clone();
        let class = classify_source(&source);
        let mut slot = Self {
            id: image.id,
            stream,
            alt: image.alt.clone(),
            title: image.title.clone(),
            source: source.clone(),
            kind: SourceKind::Local,
            status: InlineStatus::Pending,
            local_path: None,
            url: None,
            fetched: None,
            fetch_request: None,
            render_request: None,
            next_generation: 0,
            meta: None,
            rendered: None,
            rendered_version: 0,
            frame: 0,
            next_frame_due: None,
            layout: None,
            last_used: 0,
            retry_due: None,
        };
        match class {
            SourceClass::Local => slot.kind = SourceKind::Local,
            SourceClass::Remote => {
                slot.kind = SourceKind::Remote;
                slot.url = Some(normalize_remote_url(&source));
                if !remote_enabled {
                    slot.status =
                        InlineStatus::Disabled(REMOTE_DISABLED_REASON.to_owned());
                }
            }
            SourceClass::Unsupported => {
                slot.kind = SourceKind::Unsupported;
                slot.status = InlineStatus::Error(format!(
                    "{}: {UNSUPPORTED_SCHEME_REASON}",
                    redacted_source(&source)
                ));
            }
        }
        slot
    }

    pub fn display_source(&self) -> String {
        match self.kind {
            SourceKind::Local => self.source.trim().to_owned(),
            SourceKind::Remote | SourceKind::Unsupported => {
                redacted_source(&self.source)
            }
        }
    }

    pub fn placeholder_text(&self) -> Option<String> {
        let alt = &self.alt;
        match &self.status {
            InlineStatus::Error(reason) => Some(if reason.is_empty() {
                format!("[image: {alt}]")
            } else {
                format!("[image: {alt} — {reason}]")
            }),
            InlineStatus::Disabled(reason) => Some(if reason.is_empty() {
                format!("[image: {alt}]")
            } else {
                format!("[image: {alt} — {reason}]")
            }),
            _ => None,
        }
    }

    pub fn caption_text(&self) -> String {
        if let Some(meta) = &self.meta {
            let mut text = format!(
                "[image: {} — {}x{} {}",
                self.alt, meta.width, meta.height, meta.format
            );
            let rendered = self
                .rendered
                .as_ref()
                .filter(|rendered| !rendered.frames.is_empty());
            let frames = rendered.map_or(meta.frames, |rendered| rendered.frames.len());
            if frames > 1 {
                text.push_str(&format!(", {frames} frames"));
            }
            if let Some(rendered) = rendered
                && rendered.frames.len() > 1
            {
                text.push_str(&format!(
                    ", frame {}/{}",
                    self.frame % rendered.frames.len() + 1,
                    rendered.frames.len()
                ));
            }
            text.push(']');
            text
        } else {
            format!("[image: {}]", self.alt)
        }
    }

    /// Current frame RGBA for the rendered graphic. Falls back to the legacy
    /// `rgba` field when the frame list is empty, and rejects buffers whose
    /// length does not match the render box.
    pub fn rendered_frame(&self) -> Option<&Arc<Vec<u8>>> {
        let rendered = self.rendered.as_ref()?;
        let expected = (rendered.width as usize)
            .checked_mul(rendered.height as usize)?
            .checked_mul(4)?;
        if !rendered.frames.is_empty() {
            let frame = &rendered.frames[self.frame % rendered.frames.len()];
            if frame.rgba.len() == expected {
                return Some(&frame.rgba);
            }
        }
        (rendered.rgba.len() == expected).then_some(&rendered.rgba)
    }

    /// Whether this slot holds a ready multi-frame render.
    pub fn is_animated_rendered(&self) -> bool {
        matches!(self.status, InlineStatus::Ready)
            && self
                .rendered
                .as_ref()
                .is_some_and(|rendered| rendered.frames.len() > 1)
    }

    fn current_frame_delay(&self) -> Duration {
        let rendered = self.rendered.as_ref();
        let delay_ms = rendered
            .and_then(|rendered| rendered.frames.get(self.frame % rendered.frames.len().max(1)))
            .map_or(1, |frame| frame.delay_ms.max(1));
        Duration::from_millis(u64::from(delay_ms))
    }

    pub fn graphic_source(&self) -> Option<GraphicSource> {
        match self.kind {
            SourceKind::Local => self
                .local_path
                .as_ref()
                .map(|path| GraphicSource::Local(path.clone())),
            SourceKind::Remote => self.fetched.as_ref().map(|fetched| GraphicSource::Bytes {
                key: fetched.key.clone(),
                bytes: fetched.bytes.clone(),
            }),
            SourceKind::Unsupported => None,
        }
    }

    pub fn source_key(&self) -> Option<String> {
        match self.kind {
            SourceKind::Local => self
                .local_path
                .as_ref()
                .map(|path| format!("local:{path}")),
            SourceKind::Remote => self.fetched.as_ref().map(|fetched| fetched.key.clone()),
            SourceKind::Unsupported => None,
        }
    }

    fn render_source_pair(&self) -> Option<(GraphicSource, String)> {
        let source = self.graphic_source()?;
        let key = self.source_key()?;
        Some((source, key))
    }

    fn reset_heavy(&mut self) {
        self.status = InlineStatus::Pending;
        self.meta = None;
        self.rendered = None;
        self.frame = 0;
        self.next_frame_due = None;
        self.layout = None;
        self.fetched = None;
        self.fetch_request = None;
        self.render_request = None;
        self.retry_due = None;
    }

    fn disable_remote(&mut self) {
        self.reset_heavy();
        self.status = InlineStatus::Disabled(REMOTE_DISABLED_REASON.to_owned());
    }

    fn set_error(&mut self, message: String) {
        self.status = InlineStatus::Error(message);
        self.meta = None;
        self.rendered = None;
        self.frame = 0;
        self.next_frame_due = None;
        self.layout = None;
        self.fetched = None;
        self.fetch_request = None;
        self.render_request = None;
        self.retry_due = None;
    }

    fn fail_error(&mut self, error: &str) {
        let source = self.display_source();
        let message = if source.is_empty() || error.contains(&source) {
            error.to_owned()
        } else {
            format!("{source}: {error}")
        };
        self.set_error(message);
    }

    /// Terminal render failure (decode, network, size cap).
    pub fn fail_render(&mut self, error: &str) {
        self.fail_error(error);
    }

    /// Terminal resolution failure whose message already includes the source.
    pub fn fail_with_message(&mut self, message: String) {
        self.set_error(message);
    }

    fn accept_rendered(
        &mut self,
        rendered: Arc<GraphicRendered>,
        geometry: Option<MarkdownGeometry>,
    ) {
        let was_probe = self.meta.is_none();
        let meta = rendered.meta.clone();
        self.meta = Some(meta.clone());
        self.retry_due = None;
        self.frame = 0;
        self.next_frame_due = None;
        if was_probe {
            // A still-mode probe never carries animation frames; even when its
            // box already matches the layout, animated sources need the final
            // Animated render.
            let probe_complete = final_render_mode(&meta) == GraphicRenderMode::Still
                || rendered.frames.len() > 1;
            match geometry.map(|geometry| {
                image_layout_for_meta(
                    &meta,
                    geometry.content_cols,
                    geometry.content_rows,
                    geometry.cell_width,
                    geometry.cell_height,
                )
            }) {
                Some(Ok(layout)) => {
                    self.layout = Some(layout);
                    if probe_complete
                        && layout.width_px == rendered.width
                        && layout.height_px == rendered.height
                    {
                        self.rendered = Some(rendered);
                        self.status = InlineStatus::Ready;
                        self.rendered_version = self.rendered_version.wrapping_add(1);
                    } else {
                        self.rendered = None;
                        self.status = InlineStatus::MetaKnown;
                    }
                }
                Some(Err(LayoutFit::TooLarge(message))) => self.set_error(
                    if message.contains(&self.display_source()) {
                        message
                    } else {
                        format!("{}: {message}", self.display_source())
                    },
                ),
                Some(Err(LayoutFit::NoRoom)) | None => {
                    self.layout = None;
                    self.rendered = None;
                    self.status = InlineStatus::MetaKnown;
                }
            }
            return;
        }
        match geometry {
            Some(geometry) => match image_layout_for_meta(
                &meta,
                geometry.content_cols,
                geometry.content_rows,
                geometry.cell_width,
                geometry.cell_height,
            ) {
                Ok(layout) => {
                    self.layout = Some(layout);
                    if layout.width_px == rendered.width && layout.height_px == rendered.height {
                        self.rendered = Some(rendered);
                        self.status = InlineStatus::Ready;
                        self.rendered_version = self.rendered_version.wrapping_add(1);
                    } else {
                        self.rendered = None;
                        self.status = InlineStatus::MetaKnown;
                    }
                }
                Err(LayoutFit::TooLarge(message)) => self.fail_render(&message),
                Err(LayoutFit::NoRoom) => {
                    self.layout = None;
                    self.rendered = None;
                    self.status = InlineStatus::MetaKnown;
                }
            },
            None => {
                self.rendered = Some(rendered);
                self.layout = None;
                self.status = InlineStatus::Ready;
                self.rendered_version = self.rendered_version.wrapping_add(1);
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct MarkdownImagesState {
    pub slots: BTreeMap<usize, InlineImageState>,
    pub usage: u64,
}

fn alloc_stream(next_stream: &mut u64) -> u64 {
    *next_stream = next_stream.wrapping_add(1);
    if *next_stream == 0 {
        *next_stream = 1;
    }
    *next_stream
}

fn next_generation(slot: &mut InlineImageState) -> u64 {
    let mut generation = slot.next_generation.wrapping_add(1);
    if generation == 0 {
        generation = 1;
    }
    generation
}

impl MarkdownImagesState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates slots for new document images with fresh globally unique
    /// streams. Resets are done by dropping the whole state on reload.
    pub fn ensure_slots(
        &mut self,
        doc: &MarkdownDoc,
        next_stream: &mut u64,
        remote_enabled: bool,
    ) -> bool {
        let ids: BTreeSet<usize> = doc.images.iter().map(|image| image.id).collect();
        let before = self.slots.len();
        self.slots.retain(|id, _| ids.contains(id));
        let mut changed = self.slots.len() != before;
        for image in &doc.images {
            if !self.slots.contains_key(&image.id) {
                let stream = alloc_stream(next_stream);
                self.slots
                    .insert(image.id, InlineImageState::new(image, stream, remote_enabled));
                changed = true;
            }
        }
        changed
    }

    /// Re-applies a remote-image opt-out to existing slots so a reset while
    /// inactive can never turn a disabled remote image back into a fetch.
    fn gate_remote_slots(&mut self, remote_enabled: bool) -> bool {
        if remote_enabled {
            return false;
        }
        let mut changed = false;
        for slot in self.slots.values_mut() {
            if slot.kind == SourceKind::Remote
                && !matches!(slot.status, InlineStatus::Disabled(_))
            {
                slot.disable_remote();
                changed = true;
            }
        }
        changed
    }

    /// Drops pixels, fetched bytes and in-flight requests, returning every
    /// non-disabled slot to the normal pending flow. Disabled remote slots stay
    /// disabled so an opt-out cannot start fetching when the tab returns.
    pub fn deactivate(&mut self) {
        for slot in self.slots.values_mut() {
            if !matches!(slot.status, InlineStatus::Disabled(_)) {
                slot.reset_heavy();
            }
        }
    }

    /// Clears animation timers on every slot without dropping rendered pixels.
    pub fn pause_animations(&mut self) {
        for slot in self.slots.values_mut() {
            slot.next_frame_due = None;
        }
    }

    /// Arms frame timers for ready animated slots that currently have an
    /// active placement. Slots that are partial, offscreen, non-animated or
    /// when animations are disabled have their timers cleared.
    pub fn sync_animation(&mut self, placed: &[usize], enabled: bool, now: Instant) -> bool {
        let placed: BTreeSet<usize> = placed.iter().copied().collect();
        let mut changed = false;
        for (id, slot) in self.slots.iter_mut() {
            let animated_ready = slot.is_animated_rendered();
            if !enabled || !animated_ready || !placed.contains(id) {
                if slot.next_frame_due.take().is_some() {
                    changed = true;
                }
                continue;
            }
            if slot.next_frame_due.is_none() {
                slot.next_frame_due = Some(now + slot.current_frame_delay());
                changed = true;
            }
        }
        changed
    }

    /// Advances every animated ready slot whose frame timer is due, using
    /// cumulative frame delays and skipping elapsed steps up to a cap. Bumps
    /// each advanced slot's rendered version once.
    pub fn advance_animation(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for slot in self.slots.values_mut() {
            let Some(rendered) = slot.rendered.clone() else {
                if slot.next_frame_due.take().is_some() {
                    changed = true;
                }
                continue;
            };
            if !matches!(slot.status, InlineStatus::Ready) || rendered.frames.len() <= 1 {
                if slot.next_frame_due.take().is_some() {
                    changed = true;
                }
                continue;
            }
            let Some(mut due) = slot.next_frame_due else {
                continue;
            };
            if due > now {
                continue;
            }
            let frames = &rendered.frames;
            let len = frames.len();
            let mut frame = slot.frame % len;
            let mut steps = 0usize;
            while due <= now && steps < 1000 {
                frame = (frame + 1) % len;
                let delay =
                    Duration::from_millis(u64::from(frames[frame].delay_ms.max(1)));
                due = due + delay;
                steps += 1;
            }
            if due <= now {
                let delay = Duration::from_millis(u64::from(frames[frame].delay_ms.max(1)));
                due = now + delay;
            }
            slot.frame = frame;
            slot.next_frame_due = Some(due);
            slot.rendered_version = slot.rendered_version.wrapping_add(1);
            changed = true;
        }
        changed
    }

    /// Earliest frame timer among slots, for scheduling the next wake.
    pub fn earliest_frame_due(&self) -> Option<Instant> {
        self.slots
            .values()
            .filter_map(|slot| slot.next_frame_due)
            .min()
    }

    pub fn touch_visible(&mut self, visible_top_most: &[usize]) {
        for id in visible_top_most.iter().rev() {
            self.usage = self.usage.wrapping_add(1);
            if let Some(slot) = self.slots.get_mut(id) {
                slot.last_used = self.usage;
            }
        }
    }

    /// Sum of unique retained allocations in this active tab: ready rendered
    /// RGBA buffers plus unique fetched byte buffers. Pending Bytes render
    /// requests reference the same fetched `Arc` and are not counted twice.
    pub fn retained_bytes(&self) -> usize {
        let mut seen_rendered: BTreeSet<usize> = BTreeSet::new();
        let mut seen_fetched: BTreeSet<usize> = BTreeSet::new();
        let mut total = 0usize;
        for slot in self.slots.values() {
            if let Some(rendered) = &slot.rendered {
                for rgba in std::iter::once(&rendered.rgba)
                    .chain(rendered.frames.iter().map(|frame| &frame.rgba))
                {
                    let ptr = Arc::as_ptr(rgba) as *const () as usize;
                    if seen_rendered.insert(ptr) {
                        total = total.saturating_add(rgba.len());
                    }
                }
            }
        }
        for slot in self.slots.values() {
            if let Some(fetched) = &slot.fetched {
                let ptr = Arc::as_ptr(&fetched.bytes) as *const () as usize;
                if seen_fetched.insert(ptr) {
                    total = total.saturating_add(fetched.bytes.len());
                }
            }
            // A pending submitted Bytes render request references a fetched
            // allocation; its bytes are already accounted for once above.
            if let Some(request) = &slot.render_request
                && slot.fetched.is_none()
                && let Some(fetched) = self
                    .slots
                    .values()
                    .filter_map(|other| other.fetched.as_ref())
                    .find(|fetched| fetched.key == request.key)
            {
                let ptr = Arc::as_ptr(&fetched.bytes) as *const () as usize;
                if seen_fetched.insert(ptr) {
                    total = total.saturating_add(fetched.bytes.len());
                }
            }
        }
        total
    }

    /// Conservative reservations for work currently submitted to the workers.
    pub fn reserved_bytes(&self) -> usize {
        self.slots
            .values()
            .map(|slot| {
                let fetch = if slot.fetch_request.is_some() {
                    FETCH_RESERVATION_BYTES
                } else {
                    0
                };
                let render = if slot.render_request.is_some() {
                    RENDER_RESERVATION_BYTES
                } else {
                    0
                };
                fetch.saturating_add(render)
            })
            .fold(0usize, usize::saturating_add)
    }

    /// Committed retained bytes plus reservations for submitted work.
    pub fn accounted_bytes(&self) -> usize {
        self.retained_bytes().saturating_add(self.reserved_bytes())
    }

    pub fn can_reserve(&self, bytes: usize) -> bool {
        self.accounted_bytes()
            .saturating_add(bytes)
            <= IMAGE_MEMORY_BUDGET
    }

    fn slot_is_evictable(slot: &InlineImageState) -> bool {
        !matches!(
            slot.status,
            InlineStatus::Error(_) | InlineStatus::Disabled(_)
        ) && (slot.rendered.is_some()
            || slot.fetched.is_some()
            || slot.fetch_request.is_some()
            || slot.render_request.is_some())
    }

    fn evict_slot(&mut self, id: usize, now: Instant, blocked: &mut BTreeSet<usize>) -> bool {
        let Some(slot) = self.slots.get_mut(&id) else {
            return false;
        };
        slot.reset_heavy();
        slot.retry_due = Some(now + MAX_POLL);
        blocked.insert(id);
        true
    }

    /// Evicts least-recently-used slots until the ready count and committed
    /// plus reserved bytes fit the active-tab budget. Ready and non-ready
    /// slots holding retained bytes or in-flight requests are all eligible.
    fn enforce_budget_with(&mut self, now: Instant, blocked: &mut BTreeSet<usize>) -> bool {
        let mut evicted = false;
        loop {
            let ready_ids: Vec<usize> = self
                .slots
                .iter()
                .filter(|(_, slot)| {
                    matches!(slot.status, InlineStatus::Ready) && slot.rendered.is_some()
                })
                .map(|(id, _)| *id)
                .collect();
            let over_count = ready_ids.len() > MAX_RETAINED_READY;
            let over_bytes = self.accounted_bytes() > IMAGE_MEMORY_BUDGET;
            if !over_count && !over_bytes {
                break;
            }
            let victim = if over_count {
                ready_ids
                    .into_iter()
                    .min_by_key(|id| (self.slots.get(id).map_or(0, |slot| slot.last_used), *id))
            } else {
                self.slots
                    .iter()
                    .filter(|(_, slot)| Self::slot_is_evictable(slot))
                    .min_by_key(|(id, slot)| (slot.last_used, **id))
                    .map(|(id, _)| *id)
            };
            let Some(victim) = victim else {
                break;
            };
            if !self.evict_slot(victim, now, blocked) {
                break;
            }
            evicted = true;
        }
        evicted
    }

    pub fn enforce_budget(&mut self) -> bool {
        self.enforce_budget_at(Instant::now())
    }

    pub fn enforce_budget_at(&mut self, now: Instant) -> bool {
        let mut blocked = BTreeSet::new();
        self.enforce_budget_with(now, &mut blocked)
    }

    /// Makes room for an in-flight request reservation by evicting only
    /// victims with lower visible priority than the protected slot. This keeps
    /// top-most visible work progressing without evicting higher-priority work
    /// or thrashing lower-priority slots in the same sync.
    fn make_room_for(
        &mut self,
        reserve: usize,
        protect_id: usize,
        now: Instant,
        blocked: &mut BTreeSet<usize>,
    ) -> bool {
        let protect_priority = self
            .slots
            .get(&protect_id)
            .map_or(u64::MAX, |slot| slot.last_used);
        let mut evicted = false;
        while !self.can_reserve(reserve) {
            let victim = self
                .slots
                .iter()
                .filter(|(id, slot)| {
                    **id != protect_id
                        && Self::slot_is_evictable(slot)
                        && slot.last_used < protect_priority
                })
                .min_by_key(|(id, slot)| (slot.last_used, **id))
                .map(|(id, _)| *id);
            let Some(victim) = victim else {
                break;
            };
            if !self.evict_slot(victim, now, blocked) {
                break;
            }
            evicted = true;
        }
        evicted
    }

    pub fn summary(&self) -> Option<String> {
        if self.slots.is_empty() {
            return None;
        }
        let mut ready = 0usize;
        let mut loading = 0usize;
        let mut errors = 0usize;
        let mut disabled = 0usize;
        for slot in self.slots.values() {
            match slot.status {
                InlineStatus::Ready => ready += 1,
                InlineStatus::Pending
                | InlineStatus::MetaKnown
                | InlineStatus::Rendering => loading += 1,
                InlineStatus::Error(_) => errors += 1,
                InlineStatus::Disabled(_) => disabled += 1,
            }
        }
        let mut parts = Vec::new();
        if ready > 0 {
            parts.push(format!("{ready} ready"));
        }
        if loading > 0 {
            parts.push(format!("{loading} loading"));
        }
        if errors > 0 {
            parts.push(format!("{errors} error"));
        }
        if disabled > 0 {
            parts.push(format!("{disabled} off"));
        }
        Some(format!(
            "images {}: {}",
            self.slots.len(),
            if parts.is_empty() {
                "pending".to_owned()
            } else {
                parts.join(", ")
            }
        ))
    }

    /// Applies a fetch outcome to the matching active slot request. Returns
    /// true when the outcome matched; unrelated/stale outcomes are ignored.
    pub fn apply_fetch_outcome(&mut self, outcome: &FetchOutcome) -> bool {
        let matched = {
            let Some(slot) = self
                .slots
                .values_mut()
                .find(|slot| slot.stream == outcome.request_id)
            else {
                return false;
            };
            let Some(request) = slot.fetch_request.as_ref() else {
                return false;
            };
            if request.seq != outcome.seq
                || request.request_id != outcome.request_id
                || request.url != outcome.url
                || slot.url.as_deref() != Some(request.url.as_str())
            {
                return false;
            }
            slot.fetch_request = None;
            match &outcome.result {
                Ok(fetched) => {
                    let key = format!("{}#{}", fetched.final_url, fetched.version);
                    slot.fetched = Some(FetchedHandle {
                        key,
                        bytes: fetched.bytes.clone(),
                        final_url: fetched.final_url.clone(),
                        version: fetched.version,
                    });
                    slot.retry_due = None;
                    true
                }
                Err(error) if error == "superseded" => {
                    slot.status = if slot.meta.is_some() {
                        InlineStatus::MetaKnown
                    } else {
                        InlineStatus::Pending
                    };
                    slot.retry_due = None;
                    true
                }
                Err(error) => {
                    slot.fail_error(error);
                    true
                }
            }
        };
        if !matched {
            return false;
        }
        self.enforce_budget_at(Instant::now());
        true
    }

    /// Applies a graphic outcome to the matching active slot render request.
    /// Returns true when the outcome matched; stale/superseded/other-stream
    /// outcomes are ignored without changing state.
    pub fn apply_graphic_outcome(
        &mut self,
        outcome: &GraphicOutcome,
        geometry: Option<MarkdownGeometry>,
    ) -> bool {
        let matched = {
            let Some(slot) = self
                .slots
                .values_mut()
                .find(|slot| slot.stream == outcome.stream)
            else {
                return false;
            };
            let Some(request) = slot.render_request.clone() else {
                return false;
            };
            if request.seq != outcome.seq || request.generation != outcome.generation {
                return false;
            }
            if slot.next_generation != request.generation {
                return false;
            }
            let Some(source_key) = slot.source_key() else {
                return false;
            };
            if request.key != source_key {
                return false;
            }
            slot.render_request = None;
            match &outcome.result {
                Ok(rendered) => {
                    slot.accept_rendered(rendered.clone(), geometry);
                    true
                }
                Err(error) if error == "superseded" => {
                    slot.status = if slot.meta.is_some() {
                        InlineStatus::MetaKnown
                    } else {
                        InlineStatus::Pending
                    };
                    slot.retry_due = None;
                    true
                }
                Err(error) => {
                    slot.fail_error(error);
                    true
                }
            }
        };
        if !matched {
            return false;
        }
        self.enforce_budget_at(Instant::now());
        true
    }
}

/// Inputs for one Markdown image sync pass.
pub struct MarkdownSync<'a> {
    pub doc: &'a MarkdownDoc,
    pub geometry: Option<MarkdownGeometry>,
    pub tab_path: &'a str,
    pub root: Option<&'a str>,
    pub remote_enabled: bool,
    pub scroll: &'a mut usize,
    pub next_stream: &'a mut u64,
    pub image_jobs: &'a mut imaging::Jobs,
    pub fetch_jobs: &'a mut FetchJobs,
    pub animations_enabled: bool,
    pub now: Instant,
}

/// Enforces the active-tab budget at sync start before any geometry early
/// return. When geometry is available (nonzero content rows), visible slots
/// are touched first so offscreen work is evicted before visible work.
fn enforce_initial_budget(
    state: &mut MarkdownImagesState,
    doc: &MarkdownDoc,
    geometry: Option<MarkdownGeometry>,
    scroll: &mut usize,
    now: Instant,
    blocked: &mut BTreeSet<usize>,
) -> bool {
    let mut changed = false;
    let mut layout = MarkdownLayout::compute(doc, Some(state));
    if *scroll >= layout.content_len {
        *scroll = layout.content_len.saturating_sub(1);
        changed = true;
    }
    let visible_rows = geometry.map_or(0, |geometry| usize::from(geometry.content_rows));
    if visible_rows > 0 {
        let visible = layout.visible_slots(*scroll, visible_rows);
        state.touch_visible(&visible);
    }
    if state.enforce_budget_with(now, blocked) {
        changed = true;
        layout = MarkdownLayout::compute(doc, Some(state));
        if *scroll >= layout.content_len {
            *scroll = layout.content_len.saturating_sub(1);
        }
        if visible_rows > 0 {
            let visible = layout.visible_slots(*scroll, visible_rows);
            state.touch_visible(&visible);
        }
    }
    changed
}

/// Runs source resolution, layout sizing, fetch/probe/final submission, scroll
/// clamping and budget enforcement for the active Markdown tab. Returns whether
/// layout or visible state changed.
pub fn sync_markdown_images(
    state: &mut MarkdownImagesState,
    cx: &mut Cx<'_>,
    sync: MarkdownSync<'_>,
) -> bool {
    let MarkdownSync {
        doc,
        geometry,
        tab_path,
        root,
        remote_enabled,
        scroll,
        next_stream,
        image_jobs,
        fetch_jobs,
        animations_enabled,
        now,
    } = sync;
    let mut changed = state.ensure_slots(doc, next_stream, remote_enabled);
    changed |= state.gate_remote_slots(remote_enabled);
    let mut blocked: BTreeSet<usize> = BTreeSet::new();
    changed |= enforce_initial_budget(state, doc, geometry, scroll, now, &mut blocked);
    let Some(geometry) = geometry else {
        state.pause_animations();
        return changed;
    };
    let visible_rows = usize::from(geometry.content_rows);
    if visible_rows == 0 {
        state.pause_animations();
        return changed;
    }
    let mut layout = MarkdownLayout::compute(doc, Some(state));
    if *scroll >= layout.content_len {
        *scroll = layout.content_len.saturating_sub(1);
        changed = true;
    }

    let visible_before: BTreeSet<usize> = layout
        .visible_slots(*scroll, visible_rows)
        .into_iter()
        .collect();

    // Recompute boxes for every slot that already knows its source dimensions.
    let slot_ids: Vec<usize> = state.slots.keys().copied().collect();
    let mut resize_candidates: Vec<(usize, ImageLayout, GraphicSource, String)> = Vec::new();
    for id in slot_ids {
        let Some(slot) = state.slots.get_mut(&id) else {
            continue;
        };
        if matches!(
            slot.status,
            InlineStatus::Error(_) | InlineStatus::Disabled(_)
        ) {
            continue;
        }
        let Some(meta) = slot.meta.clone() else {
            continue;
        };
        let fit = image_layout_for_meta(
            &meta,
            geometry.content_cols,
            geometry.content_rows,
            geometry.cell_width,
            geometry.cell_height,
        );
        match fit {
            Ok(new_layout) => match slot.status {
                InlineStatus::Ready => {
                    let rendered_ok = slot.rendered.as_ref().is_some_and(|rendered| {
                        rendered.width == new_layout.width_px
                            && rendered.height == new_layout.height_px
                    });
                    if rendered_ok && slot.layout == Some(new_layout) {
                        continue;
                    }
                    if rendered_ok {
                        slot.layout = Some(new_layout);
                        changed = true;
                        continue;
                    }
                    if visible_before.contains(&id) {
                        if slot.retry_due.is_some_and(|due| due > now)
                            || blocked.contains(&id)
                        {
                            continue;
                        }
                        match slot.render_source_pair() {
                            Some((source, key)) => {
                                resize_candidates.push((id, new_layout, source, key));
                            }
                            None => {
                                slot.reset_heavy();
                                slot.retry_due = Some(now + MAX_POLL);
                                blocked.insert(id);
                                changed = true;
                            }
                        }
                    } else {
                        slot.reset_heavy();
                        changed = true;
                    }
                }
                InlineStatus::MetaKnown => {
                    if slot.layout != Some(new_layout) {
                        slot.layout = Some(new_layout);
                        changed = true;
                    }
                }
                InlineStatus::Pending => {
                    if slot.render_request.is_none()
                        && slot.fetch_request.is_none()
                        && slot.layout != Some(new_layout)
                    {
                        slot.layout = Some(new_layout);
                        changed = true;
                    }
                }
                InlineStatus::Rendering => {}
                InlineStatus::Error(_) | InlineStatus::Disabled(_) => {}
            },
            Err(LayoutFit::NoRoom) => {
                if matches!(
                    slot.status,
                    InlineStatus::Ready | InlineStatus::MetaKnown
                ) && slot.layout.is_some()
                {
                    slot.layout = None;
                    changed = true;
                }
            }
            Err(LayoutFit::TooLarge(message)) => {
                slot.fail_error(&message);
                changed = true;
            }
        }
    }

    // Re-render visible Ready slots whose box changed, highest priority first,
    // gated by the active-tab budget reservation.
    resize_candidates.sort_by_key(|(id, _, _, _)| {
        std::cmp::Reverse(state.slots.get(id).map_or(0, |slot| slot.last_used))
    });
    for (id, new_layout, source, key) in resize_candidates {
        if blocked.contains(&id) {
            continue;
        }
        if !state.can_reserve(RENDER_RESERVATION_BYTES)
            && state.make_room_for(RENDER_RESERVATION_BYTES, id, now, &mut blocked)
        {
            changed = true;
        }
        if !state.can_reserve(RENDER_RESERVATION_BYTES) {
            if let Some(slot) = state.slots.get_mut(&id) {
                slot.retry_due = Some(now + MAX_POLL);
            }
            continue;
        }
        let Some(slot) = state.slots.get_mut(&id) else {
            continue;
        };
        if !matches!(slot.status, InlineStatus::Ready) {
            continue;
        }
        let mode = slot
            .meta
            .as_ref()
            .map_or(GraphicRenderMode::Still, final_render_mode);
        let generation = next_generation(slot);
        match image_jobs.render_graphic_mode(
            cx,
            slot.stream,
            generation,
            &source,
            new_layout.width_px,
            new_layout.height_px,
            mode,
        ) {
            Some(seq) => {
                slot.next_generation = generation;
                slot.render_request = Some(InlineRequest {
                    seq,
                    generation,
                    width: new_layout.width_px,
                    height: new_layout.height_px,
                    key,
                    mode,
                });
                slot.layout = Some(new_layout);
                slot.rendered = None;
                slot.frame = 0;
                slot.next_frame_due = None;
                slot.status = InlineStatus::Rendering;
                slot.retry_due = None;
                changed = true;
            }
            None => {
                slot.retry_due = Some(now + MAX_POLL);
            }
        }
    }

    layout = MarkdownLayout::compute(doc, Some(state));
    if *scroll >= layout.content_len {
        *scroll = layout.content_len.saturating_sub(1);
        changed = true;
    }
    let mut visible = layout.visible_slots(*scroll, visible_rows);
    state.touch_visible(&visible);
    if state.enforce_budget_with(now, &mut blocked) {
        changed = true;
        layout = MarkdownLayout::compute(doc, Some(state));
        if *scroll >= layout.content_len {
            *scroll = layout.content_len.saturating_sub(1);
        }
        visible = layout.visible_slots(*scroll, visible_rows);
        state.touch_visible(&visible);
    }

    enum FlowAction {
        Fetch { url: String },
        Render {
            source: GraphicSource,
            key: String,
            width: u32,
            height: u32,
            mode: GraphicRenderMode,
            final_render: bool,
        },
    }

    for id in visible.iter().take(MAX_ACTIVE_SLOTS).copied() {
        if blocked.contains(&id) {
            continue;
        }
        let action: FlowAction = {
            let Some(slot) = state.slots.get_mut(&id) else {
                continue;
            };
            match slot.status {
                InlineStatus::Error(_)
                | InlineStatus::Disabled(_)
                | InlineStatus::Ready
                | InlineStatus::Rendering => continue,
                InlineStatus::Pending | InlineStatus::MetaKnown => {}
            }
            if slot.retry_due.is_some_and(|due| due > now) {
                continue;
            }
            if slot.retry_due.is_some() {
                slot.retry_due = None;
            }
            if slot.render_request.is_some() || slot.fetch_request.is_some() {
                continue;
            }
            match slot.kind {
                SourceKind::Unsupported => {
                    slot.fail_error(UNSUPPORTED_SCHEME_REASON);
                    changed = true;
                    continue;
                }
                SourceKind::Local => {
                    if slot.local_path.is_none() {
                        match resolve_local_image(&slot.source, tab_path, root) {
                            Ok(path) => {
                                slot.local_path = Some(path);
                                changed = true;
                            }
                            Err(message) => {
                                slot.fail_with_message(message);
                                changed = true;
                                continue;
                            }
                        }
                    }
                    let path = slot.local_path.clone().unwrap_or_default();
                    let key = format!("local:{path}");
                    if matches!(slot.status, InlineStatus::Pending) && slot.meta.is_none() {
                        FlowAction::Render {
                            source: GraphicSource::Local(path),
                            key,
                            width: PROBE_WIDTH,
                            height: PROBE_HEIGHT,
                            mode: GraphicRenderMode::Still,
                            final_render: false,
                        }
                    } else if matches!(slot.status, InlineStatus::MetaKnown) {
                        if slot.layout.is_none() {
                            let Some(meta) = slot.meta.clone() else {
                                continue;
                            };
                            match image_layout_for_meta(
                                &meta,
                                geometry.content_cols,
                                geometry.content_rows,
                                geometry.cell_width,
                                geometry.cell_height,
                            ) {
                                Ok(new_layout) => {
                                    slot.layout = Some(new_layout);
                                    changed = true;
                                }
                                Err(LayoutFit::NoRoom) => continue,
                                Err(LayoutFit::TooLarge(message)) => {
                                    slot.fail_error(&message);
                                    changed = true;
                                    continue;
                                }
                            }
                        }
                        let Some(slot_layout) = slot.layout else {
                            continue;
                        };
                        let mode = slot
                            .meta
                            .as_ref()
                            .map_or(GraphicRenderMode::Still, final_render_mode);
                        FlowAction::Render {
                            source: GraphicSource::Local(path),
                            key,
                            width: slot_layout.width_px,
                            height: slot_layout.height_px,
                            mode,
                            final_render: true,
                        }
                    } else {
                        continue;
                    }
                }
                SourceKind::Remote => {
                    if !remote_enabled {
                        slot.disable_remote();
                        changed = true;
                        continue;
                    }
                    if slot.fetched.is_none() {
                        let Some(url) = slot.url.clone() else {
                            slot.fail_error("missing remote URL");
                            changed = true;
                            continue;
                        };
                        FlowAction::Fetch { url }
                    } else {
                        let Some(fetched) = slot.fetched.as_ref() else {
                            continue;
                        };
                        let key = fetched.key.clone();
                        let bytes = fetched.bytes.clone();
                        if matches!(slot.status, InlineStatus::Pending) && slot.meta.is_none() {
                            FlowAction::Render {
                                source: GraphicSource::Bytes {
                                    key: key.clone(),
                                    bytes,
                                },
                                key,
                                width: PROBE_WIDTH,
                                height: PROBE_HEIGHT,
                                mode: GraphicRenderMode::Still,
                                final_render: false,
                            }
                        } else if matches!(slot.status, InlineStatus::MetaKnown) {
                            if slot.layout.is_none() {
                                let Some(meta) = slot.meta.clone() else {
                                    continue;
                                };
                                match image_layout_for_meta(
                                    &meta,
                                    geometry.content_cols,
                                    geometry.content_rows,
                                    geometry.cell_width,
                                    geometry.cell_height,
                                ) {
                                    Ok(new_layout) => {
                                        slot.layout = Some(new_layout);
                                        changed = true;
                                    }
                                    Err(LayoutFit::NoRoom) => continue,
                                    Err(LayoutFit::TooLarge(message)) => {
                                        slot.fail_error(&message);
                                        changed = true;
                                        continue;
                                    }
                                }
                            }
                            let Some(slot_layout) = slot.layout else {
                                continue;
                            };
                            let mode = slot
                                .meta
                                .as_ref()
                                .map_or(GraphicRenderMode::Still, final_render_mode);
                            FlowAction::Render {
                                source: GraphicSource::Bytes {
                                    key: key.clone(),
                                    bytes,
                                },
                                key,
                                width: slot_layout.width_px,
                                height: slot_layout.height_px,
                                mode,
                                final_render: true,
                            }
                        } else {
                            continue;
                        }
                    }
                }
            }
        };

        let reserve = match &action {
            FlowAction::Fetch { .. } => FETCH_RESERVATION_BYTES,
            FlowAction::Render { .. } => RENDER_RESERVATION_BYTES,
        };
        if !state.can_reserve(reserve)
            && state.make_room_for(reserve, id, now, &mut blocked)
        {
            changed = true;
        }
        if !state.can_reserve(reserve) {
            if let Some(slot) = state.slots.get_mut(&id) {
                slot.retry_due = Some(now + MAX_POLL);
            }
            continue;
        }
        let Some(slot) = state.slots.get_mut(&id) else {
            continue;
        };
        match action {
            FlowAction::Fetch { url } => {
                let request_id = slot.stream;
                match fetch_jobs.fetch(cx, request_id, &url) {
                    Some(seq) => {
                        slot.fetch_request = Some(InlineFetchRequest {
                            seq,
                            request_id,
                            url,
                        });
                        slot.retry_due = None;
                        changed = true;
                    }
                    None => slot.retry_due = Some(now + MAX_POLL),
                }
            }
            FlowAction::Render {
                source,
                key,
                width,
                height,
                mode,
                final_render,
            } => {
                let generation = next_generation(slot);
                match image_jobs.render_graphic_mode(
                    cx,
                    slot.stream,
                    generation,
                    &source,
                    width,
                    height,
                    mode,
                ) {
                    Some(seq) => {
                        slot.next_generation = generation;
                        slot.render_request = Some(InlineRequest {
                            seq,
                            generation,
                            width,
                            height,
                            key,
                            mode,
                        });
                        if final_render {
                            slot.status = InlineStatus::Rendering;
                        }
                        slot.retry_due = None;
                        changed = true;
                    }
                    None => slot.retry_due = Some(now + MAX_POLL),
                }
            }
        }
    }

    layout = MarkdownLayout::compute(doc, Some(state));
    if *scroll >= layout.content_len {
        *scroll = layout.content_len.saturating_sub(1);
        changed = true;
    }
    let mut visible_after = layout.visible_slots(*scroll, visible_rows);
    state.touch_visible(&visible_after);
    if state.enforce_budget_with(now, &mut blocked) {
        changed = true;
        layout = MarkdownLayout::compute(doc, Some(state));
        if *scroll >= layout.content_len {
            *scroll = layout.content_len.saturating_sub(1);
        }
        visible_after = layout.visible_slots(*scroll, visible_rows);
        state.touch_visible(&visible_after);
    }
    let placed: Vec<usize> = visible_after
        .into_iter()
        .filter(|id| {
            layout
                .placement_area(
                    *id,
                    *scroll,
                    geometry.content_start,
                    geometry.content_cols,
                    geometry.content_rows,
                )
                .is_some()
        })
        .collect();
    state.sync_animation(&placed, animations_enabled, now);
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::fetch::Fetched;
    use crate::viewer::markdown::render_markdown;
    use crate::viewer::style::{SpanStyle, StyledLine, StyledSpan};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rex-anix-mdimg-{tag}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn meta(width: u32, height: u32) -> Meta {
        Meta {
            format: "png".into(),
            width,
            height,
            frames: 1,
            animated: false,
            bytes: 10,
        }
    }

    fn animated_meta(width: u32, height: u32, frames: usize) -> Meta {
        Meta {
            format: "gif".into(),
            width,
            height,
            frames,
            animated: true,
            bytes: 10,
        }
    }

    fn still_rendered(
        meta: Meta,
        width: u32,
        height: u32,
        rgba: Arc<Vec<u8>>,
    ) -> Arc<GraphicRendered> {
        let frames = Arc::new(vec![crate::imaging::GraphicFrame {
            rgba: rgba.clone(),
            delay_ms: 0,
        }]);
        Arc::new(GraphicRendered {
            meta,
            width,
            height,
            rgba,
            frames,
        })
    }

    fn animated_rendered(
        meta: Meta,
        width: u32,
        height: u32,
        frame_data: Vec<(Vec<u8>, u32)>,
    ) -> Arc<GraphicRendered> {
        assert!(!frame_data.is_empty());
        let frames: Vec<crate::imaging::GraphicFrame> = frame_data
            .into_iter()
            .map(|(bytes, delay_ms)| crate::imaging::GraphicFrame {
                rgba: Arc::new(bytes),
                delay_ms,
            })
            .collect();
        let rgba = frames[0].rgba.clone();
        Arc::new(GraphicRendered {
            meta,
            width,
            height,
            rgba,
            frames: Arc::new(frames),
        })
    }

    fn color_frame(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        rgba.repeat(width as usize * height as usize)
    }

    fn animated_slot(
        image: usize,
        layout: ImageLayout,
        frame_data: Vec<(Vec<u8>, u32)>,
    ) -> InlineImageState {
        let mut slot = ready_slot(image, &format!("a{image}"), layout);
        let meta = animated_meta(layout.width_px, layout.height_px, frame_data.len());
        slot.meta = Some(meta.clone());
        slot.rendered = Some(animated_rendered(
            meta,
            layout.width_px,
            layout.height_px,
            frame_data,
        ));
        slot.rendered_version = 1;
        slot
    }

    fn ready_slot(image: usize, alt: &str, layout: ImageLayout) -> InlineImageState {
        let mut slot = InlineImageState::new(
            &MarkdownImage {
                id: image,
                alt: alt.into(),
                source: format!("{alt}.png"),
                title: None,
                line: image,
            },
            image as u64 + 1,
            true,
        );
        slot.status = InlineStatus::Ready;
        slot.layout = Some(layout);
        slot.meta = Some(meta(layout.width_px, layout.height_px));
        slot.rendered = Some(still_rendered(
            meta(layout.width_px, layout.height_px),
            layout.width_px,
            layout.height_px,
            Arc::new(vec![0u8; layout.width_px as usize * layout.height_px as usize * 4]),
        ));
        slot.rendered_version = 1;
        slot
    }

    #[test]
    fn classifies_local_remote_and_unsupported_sources() {
        assert_eq!(classify_source("pic.png"), SourceClass::Local);
        assert_eq!(classify_source("  dir/pic.png  "), SourceClass::Local);
        assert_eq!(classify_source("http://example.com/a.png"), SourceClass::Remote);
        assert_eq!(classify_source("HTTPS://example.com/a.png"), SourceClass::Remote);
        for unsupported in [
            "data:image/png;base64,AAAA",
            "file:///etc/passwd",
            "ftp://example.com/a.png",
            "javascript:alert(1)",
            "mailto:a@b.c",
        ] {
            assert_eq!(
                classify_source(unsupported),
                SourceClass::Unsupported,
                "{unsupported}"
            );
        }
        assert_eq!(
            normalize_remote_url("HTTPS://Example.com/a.png#frag"),
            "https://example.com/a.png"
        );
        assert_eq!(
            redacted_source("https://example.com/a.png?token=secret#frag"),
            "https://example.com/a.png"
        );
        assert_eq!(
            redacted_source("https://user:secret@example.com/a.png?token=secret#frag"),
            "https://example.com/a.png"
        );
        assert_eq!(
            normalize_remote_url(
                "https://user:secret@example.com:bad/a.png?token=secret#frag"
            ),
            "https://example.com:bad/a.png"
        );
        assert_eq!(
            redacted_source(
                "http://user:secret@example.com:bad/path?token=secret#frag"
            ),
            "http://example.com:bad/path"
        );
        assert_eq!(
            redacted_source("ftp://user:secret@example.com/a.png"),
            "ftp://example.com/a.png"
        );
        assert_eq!(
            redacted_source("ftp:/user:secret@example.com/a.png"),
            "ftp:/example.com/a.png"
        );
        assert_eq!(
            normalize_remote_url("ftp:/user:secret@example.com/a.png"),
            "ftp:/example.com/a.png"
        );
        assert_eq!(
            redacted_source("https://example.com?token=abc@secret"),
            "https://example.com/"
        );
        assert_eq!(
            redacted_source("https://example.com#contact@secret.example"),
            "https://example.com/"
        );
        assert_eq!(
            redacted_source("https://user:pass@example.com?email=a@b"),
            "https://example.com/"
        );
        assert_eq!(
            redacted_source("http://user:secret?@example.com/path"),
            "http://example.com/path"
        );
        assert_eq!(
            redacted_source("http://user:123#@example.com/path"),
            "http://<redacted>"
        );
        assert_eq!(
            redacted_source("ftp://example.com?token=abc@secret"),
            "ftp://example.com"
        );
        assert_eq!(
            redacted_source("ftp://example.com?@secret.example"),
            "ftp://example.com"
        );
        assert_eq!(
            redacted_source("ftp://user:pass@example.com/a.png"),
            "ftp://example.com/a.png"
        );
        assert_eq!(
            redacted_source("ftp://token?@example.com/a.png"),
            "ftp://<redacted>"
        );
        assert_eq!(
            redacted_source("ftp://user#@example.com/a.png"),
            "ftp://<redacted>"
        );
        assert_eq!(
            redacted_source("ftp:/user?@example.com/a.png"),
            "ftp:<redacted>"
        );
        assert_eq!(
            redacted_source("ftp://[::1]?token=abc@secret"),
            "ftp://[::1]"
        );
        assert_eq!(
            redacted_source("ftp://[::1]:8080?token=abc@secret"),
            "ftp://[::1]:8080"
        );
        assert_eq!(
            redacted_source("ftp://example.com:8080?token=abc@secret"),
            "ftp://example.com:8080"
        );
        assert_eq!(
            redacted_source("ftp://example.com:bad?token=abc@secret"),
            "ftp:<redacted>"
        );
        assert_eq!(
            redacted_source("ftp://example.com:bad?@secret"),
            "ftp:<redacted>"
        );
        assert_eq!(
            redacted_source("ftp://user:secret@example.com?token=abc@secret"),
            "ftp://example.com"
        );
        assert_eq!(
            redacted_source("http://user:secret#@example.com/path"),
            "http://example.com/path"
        );
        assert_eq!(
            redacted_source("data:image/png;base64,AAAA"),
            "data:<redacted>"
        );
        assert_eq!(
            redacted_source("javascript:alert(1)"),
            "javascript:<redacted>"
        );
    }

    #[test]
    fn unsupported_bracketed_and_port_authorities_preserve_host() {
        for (source, expected) in [
            (
                "ftp://[::1]?token=abc@secret",
                "ftp://[::1]",
            ),
            (
                "ftp://[::1]:8080?token=abc@secret",
                "ftp://[::1]:8080",
            ),
            (
                "ftp://example.com:8080?token=abc@secret",
                "ftp://example.com:8080",
            ),
        ] {
            let redacted = redacted_source(source);
            assert_eq!(redacted, expected, "{source}");
            for secret in ["token", "abc", "secret"] {
                assert!(!redacted.contains(secret), "{source}: {redacted}");
            }
        }
    }

    #[test]
    fn unsupported_single_label_authorities_with_trailing_at_are_withheld() {
        for (source, expected) in [
            (
                "ftp://token?@example.com/a.png",
                "ftp://<redacted>",
            ),
            (
                "ftp://user#@example.com/a.png",
                "ftp://<redacted>",
            ),
            (
                "ftp:/user?@example.com/a.png",
                "ftp:<redacted>",
            ),
        ] {
            let redacted = redacted_source(source);
            assert_eq!(redacted, expected, "{source}");
            for secret in ["token", "user", "example.com"] {
                assert!(!redacted.contains(secret), "{source}: {redacted}");
            }
        }
    }

    #[test]
    fn parsed_http_ambiguous_trailing_credentials_are_redacted() {
        for source in [
            "http://user:123#@example.com/path",
            "http://user:123?@example.com/path",
            "http://user?@example.com/path",
            "http://token#@example.com/path",
        ] {
            let redacted = redacted_source(source);
            assert_eq!(redacted, "http://<redacted>", "{source}");
            for secret in ["user", "123", "token"] {
                assert!(!redacted.contains(secret), "{source}: {redacted}");
            }
        }
        for (source, expected) in [
            (
                "https://example.com?token=abc@secret",
                "https://example.com/",
            ),
            (
                "https://example.com#contact@secret.example",
                "https://example.com/",
            ),
            (
                "https://user:pass@example.com?email=a@b",
                "https://example.com/",
            ),
        ] {
            let redacted = redacted_source(source);
            assert_eq!(redacted, expected, "{source}");
            for secret in ["user", "pass", "token", "secret", "contact"] {
                assert!(!redacted.contains(secret), "{source}: {redacted}");
            }
        }
    }

    #[test]
    fn unsupported_sources_redact_identically_after_deactivate() {
        let ftp = "ftp://user:secret@example.com/a.png";
        let data_payload = "QUJD".repeat(1024);
        let data_uri = format!("data:image/png;base64,{data_payload}");
        let doc = render_markdown(&format!(
            "![ftp]({ftp})\n\n![data]({data_uri})\n"
        ));
        assert_eq!(doc.images.len(), 2);
        let mut state = MarkdownImagesState::new();
        let mut next = 0;
        state.ensure_slots(&doc, &mut next, true);
        let ftp_initial = state.slots[&0].placeholder_text().unwrap();
        let data_initial = state.slots[&1].placeholder_text().unwrap();
        assert_eq!(
            state.slots[&0].display_source(),
            "ftp://example.com/a.png"
        );
        assert_eq!(state.slots[&1].display_source(), "data:<redacted>");
        assert!(
            ftp_initial.contains(
                "ftp://example.com/a.png: unsupported image scheme"
            ),
            "{ftp_initial}"
        );
        assert!(
            data_initial.contains(
                "data:<redacted>: unsupported image scheme"
            ),
            "{data_initial}"
        );
        assert!(data_initial.len() < 128, "{data_initial}");
        for secret in ["user", "secret", "base64", "QUJD"] {
            assert!(!ftp_initial.contains(secret), "{ftp_initial}");
            assert!(!data_initial.contains(secret), "{data_initial}");
        }

        state.deactivate();
        assert!(matches!(state.slots[&0].status, InlineStatus::Pending));
        assert!(matches!(state.slots[&1].status, InlineStatus::Pending));
        for slot in state.slots.values_mut() {
            slot.fail_error(UNSUPPORTED_SCHEME_REASON);
        }
        assert_eq!(
            state.slots[&0].display_source(),
            "ftp://example.com/a.png"
        );
        assert_eq!(state.slots[&1].display_source(), "data:<redacted>");
        assert_eq!(state.slots[&0].placeholder_text().unwrap(), ftp_initial);
        assert_eq!(state.slots[&1].placeholder_text().unwrap(), data_initial);
        for slot in state.slots.values() {
            let text = format!(
                "{} {}",
                slot.display_source(),
                slot.placeholder_text().unwrap_or_default()
            );
            for secret in ["user", "secret", "base64", "QUJD"] {
                assert!(!text.contains(secret), "{text}");
            }
        }
    }

    #[test]
    fn malformed_remote_url_credentials_stay_out_of_placeholder() {
        let source =
            "http://user:secret@example.com:bad/path?token=leak#frag";
        let doc = render_markdown(&format!("![bad]({source})\n"));
        let mut next = 0;
        let mut state = MarkdownImagesState::new();
        state.ensure_slots(&doc, &mut next, true);
        let slot = state.slots.get_mut(&0).unwrap();
        assert_eq!(
            slot.url.as_deref(),
            Some("http://example.com:bad/path"),
            "normalized URL must not retain credentials"
        );
        assert_eq!(slot.display_source(), "http://example.com:bad/path");
        slot.fail_error("invalid URL");
        let placeholder = slot.placeholder_text().unwrap();
        assert!(
            placeholder.contains("http://example.com:bad/path"),
            "{placeholder}"
        );
        for secret in ["user", "secret", "token", "leak", "frag"] {
            assert!(!placeholder.contains(secret), "{placeholder}");
            assert!(!slot.display_source().contains(secret));
        }

        let mut disabled = MarkdownImagesState::new();
        disabled.ensure_slots(&doc, &mut next, false);
        let slot = &disabled.slots[&0];
        assert!(matches!(slot.status, InlineStatus::Disabled(_)));
        let text = slot.placeholder_text().unwrap();
        assert!(text.contains("remote images disabled"), "{text}");
        for secret in ["user", "secret", "token", "leak", "frag"] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    #[test]
    fn remote_opt_out_survives_deactivate_and_regates_existing_slots() {
        let doc = render_markdown("![remote](https://example.com/a.png)\n");
        let mut next = 0;
        let mut state = MarkdownImagesState::new();
        state.ensure_slots(&doc, &mut next, false);
        assert!(matches!(
            state.slots[&0].status,
            InlineStatus::Disabled(_)
        ));
        state.deactivate();
        assert!(matches!(
            state.slots[&0].status,
            InlineStatus::Disabled(_)
        ));
        assert!(!state.gate_remote_slots(false));

        let mut state = MarkdownImagesState::new();
        state.ensure_slots(&doc, &mut next, true);
        assert!(matches!(
            state.slots[&0].status,
            InlineStatus::Pending
        ));
        state.deactivate();
        assert!(matches!(
            state.slots[&0].status,
            InlineStatus::Pending
        ));
        assert!(state.gate_remote_slots(false));
        let slot = &state.slots[&0];
        assert!(matches!(slot.status, InlineStatus::Disabled(_)));
        assert!(slot.fetched.is_none());
        assert!(slot.fetch_request.is_none());
        assert!(slot.render_request.is_none());
        assert!(!state.gate_remote_slots(false));
    }

    #[test]
    fn resolves_local_images_with_workspace_confinement() {
        let dir = temp_dir("confine");
        let docs = dir.join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let markdown = docs.join("note.md");
        std::fs::write(&markdown, "![a](a.png)\n").unwrap();
        let image = docs.join("with space.png");
        std::fs::write(&image, b"png").unwrap();
        let hash_image = docs.join("a#b.png");
        std::fs::write(&hash_image, b"png").unwrap();
        let nested = dir.join("img.png");
        std::fs::write(&nested, b"png").unwrap();
        let outside_dir = temp_dir("outside");
        let outside = outside_dir.join("secret.png");
        std::fs::write(&outside, b"png").unwrap();
        let sibling = dir.join("secret.png");
        std::fs::write(&sibling, b"png").unwrap();
        let md = markdown.to_str().unwrap();

        let resolved =
            resolve_local_image("with%20space.png", md, Some(dir.to_str().unwrap())).unwrap();
        assert_eq!(Path::new(&resolved), std::fs::canonicalize(&image).unwrap());
        let resolved_hash =
            resolve_local_image("a%23b.png", md, Some(dir.to_str().unwrap())).unwrap();
        assert_eq!(
            Path::new(&resolved_hash),
            std::fs::canonicalize(&hash_image).unwrap()
        );
        let resolved_parent =
            resolve_local_image("../img.png", md, Some(dir.to_str().unwrap())).unwrap();
        assert_eq!(
            Path::new(&resolved_parent),
            std::fs::canonicalize(&nested).unwrap()
        );
        let absolute_inside = resolve_local_image(
            nested.to_str().unwrap(),
            md,
            Some(dir.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(
            Path::new(&absolute_inside),
            std::fs::canonicalize(&nested).unwrap()
        );

        // Root fallback: canonical parent of the markdown file.
        let fallback = resolve_local_image("with%20space.png", md, None).unwrap();
        assert_eq!(Path::new(&fallback), std::fs::canonicalize(&image).unwrap());

        // .. escape and absolute outside the root.
        let escape = resolve_local_image("../secret.png", md, Some(docs.to_str().unwrap()))
            .unwrap_err();
        assert!(escape.contains("../secret.png"), "{escape}");
        assert!(escape.contains("outside"), "{escape}");
        let outside_abs = resolve_local_image(
            outside.to_str().unwrap(),
            md,
            Some(dir.to_str().unwrap()),
        )
        .unwrap_err();
        assert!(outside_abs.contains(outside.to_str().unwrap()));
        assert!(outside_abs.contains("outside"), "{outside_abs}");

        // Symlink escape is rejected because the canonical target leaves root.
        #[cfg(unix)]
        {
            let link = docs.join("link.png");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            let error = resolve_local_image(
                "link.png",
                md,
                Some(dir.to_str().unwrap()),
            )
            .unwrap_err();
            assert!(error.contains("link.png"), "{error}");
            assert!(error.contains("outside"), "{error}");
        }

        // Missing, directory, query, fragment, invalid escapes, NUL and UTF-8.
        let missing = resolve_local_image("nope.png", md, None).unwrap_err();
        assert!(missing.contains("nope.png"), "{missing}");
        std::fs::create_dir_all(docs.join("subdir")).unwrap();
        let directory = resolve_local_image("subdir", md, None).unwrap_err();
        assert!(directory.contains("subdir"), "{directory}");
        assert!(directory.contains("directory"), "{directory}");
        for source in ["with space.png?x=1", "with space.png#frag"] {
            let error = resolve_local_image(source, md, None).unwrap_err();
            assert!(error.contains(source), "{error}");
            assert!(error.contains("query or fragment"), "{error}");
        }
        let bad_percent = resolve_local_image("bad%ZZ.png", md, None).unwrap_err();
        assert!(bad_percent.contains("bad%ZZ.png"), "{bad_percent}");
        assert!(bad_percent.contains("percent"), "{bad_percent}");
        let short_percent = resolve_local_image("bad%2", md, None).unwrap_err();
        assert!(short_percent.contains("percent"), "{short_percent}");
        let bad_utf8 = resolve_local_image("bad%FF.png", md, None).unwrap_err();
        assert!(bad_utf8.contains("UTF-8"), "{bad_utf8}");
        let nul = resolve_local_image("a\0b.png", md, None).unwrap_err();
        assert!(nul.contains("NUL"), "{nul}");
        let empty = resolve_local_image("  ", md, None).unwrap_err();
        assert!(empty.contains("empty"), "{empty}");

        // FIFO and directory are not regular files.
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let fifo = docs.join("pipe.png");
            let c_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
            let error = resolve_local_image("pipe.png", md, None).unwrap_err();
            assert!(error.contains("pipe.png"), "{error}");
            assert!(error.contains("regular file"), "{error}");
        }

        let _ = std::fs::remove_dir_all(&outside_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sizes_images_to_exact_cell_and_pixel_boxes() {
        let layout = image_layout_for_meta(&meta(16, 16), 80, 23, 8, 16).unwrap();
        assert_eq!(
            layout,
            ImageLayout {
                rows: 1,
                cols: 2,
                width_px: 16,
                height_px: 16
            }
        );

        let wide = image_layout_for_meta(&meta(320, 320), 80, 23, 8, 16).unwrap();
        assert_eq!(
            wide,
            ImageLayout {
                rows: 20,
                cols: 40,
                width_px: 320,
                height_px: 320
            }
        );
        let narrow = image_layout_for_meta(&meta(320, 320), 40, 11, 8, 16).unwrap();
        assert_eq!(
            narrow,
            ImageLayout {
                rows: 11,
                cols: 22,
                width_px: 176,
                height_px: 176
            }
        );

        // Very wide images cap at 80 content cells minus margins.
        let wide_box = image_layout_for_meta(&meta(1600, 100), 120, 23, 8, 16).unwrap();
        assert_eq!(wide_box.cols, 80);
        assert_eq!(wide_box.width_px, 640);

        assert_eq!(
            image_layout_for_meta(&meta(16, 16), 2, 23, 8, 16),
            Err(LayoutFit::NoRoom)
        );
        assert_eq!(
            image_layout_for_meta(&meta(16, 16), 80, 0, 8, 16),
            Err(LayoutFit::NoRoom)
        );
        assert!(matches!(
            image_layout_for_meta(&meta(16, 16), 80, 23, 4096, 16),
            Err(LayoutFit::TooLarge(_))
        ));

        // Huge cells that still fit 1x1 reduce both dimensions within caps.
        let reduced = image_layout_for_meta(&meta(1000, 1000), 80, 23, 64, 64).unwrap();
        assert!(u64::from(reduced.width_px) <= imaging::GRAPHIC_MAX_SIDE as u64);
        assert!(u64::from(reduced.height_px) <= imaging::GRAPHIC_MAX_SIDE as u64);
        assert!(
            u64::from(reduced.width_px) * u64::from(reduced.height_px)
                <= imaging::GRAPHIC_MAX_PIXELS
        );
        assert!(reduced.width_px > 0 && reduced.height_px > 0);
    }

    #[test]
    fn layout_maps_ready_images_above_each_other_and_scrolls() {
        let doc = render_markdown("![a](a.png)\n\n![b](b.png)\n");
        assert_eq!(doc.images.len(), 2);
        let mut state = MarkdownImagesState::new();
        let mut next = 0;
        state.ensure_slots(&doc, &mut next, true);
        let mut layout = MarkdownLayout::compute(&doc, Some(&state));
        assert_eq!(layout.content_len, 3);
        assert_eq!(layout.slot_display_lines[&0].display_line, 0);
        assert_eq!(layout.slot_display_lines[&1].display_line, 2);

        let layout_a = ImageLayout {
            rows: 1,
            cols: 2,
            width_px: 16,
            height_px: 16,
        };
        state.slots.insert(0, ready_slot(0, "a", layout_a));
        layout = MarkdownLayout::compute(&doc, Some(&state));
        assert_eq!(layout.content_len, 3);
        assert_eq!(layout.slot_display_lines[&0].rows, 1);
        assert_eq!(layout.slot_display_lines[&1].display_line, 2);

        let layout_b = ImageLayout {
            rows: 2,
            cols: 3,
            width_px: 24,
            height_px: 32,
        };
        state.slots.insert(1, ready_slot(1, "b", layout_b));
        layout = MarkdownLayout::compute(&doc, Some(&state));
        assert_eq!(layout.content_len, 4);
        assert_eq!(layout.slot_display_lines[&1].display_line, 2);
        assert_eq!(layout.slot_display_lines[&1].rows, 2);
        assert!(matches!(layout.rows[0], LayoutRow::Reserved { id: 0, row: 0 }));
        assert!(matches!(layout.rows[1], LayoutRow::Doc { line: 1 }));
        assert!(matches!(layout.rows[2], LayoutRow::Reserved { id: 1, row: 0 }));
        assert!(matches!(layout.rows[3], LayoutRow::Reserved { id: 1, row: 1 }));

        let a = layout.placement_area(0, 0, 1, 80, 23).unwrap();
        let b = layout.placement_area(1, 0, 1, 80, 23).unwrap();
        assert_eq!(a, Rect::new(1, 1, 2, 1));
        assert_eq!(b, Rect::new(1, 3, 3, 2));
        assert!(a.bottom() <= b.top());

        // Partial visibility: slot B intersects but is not fully visible.
        assert!(!layout.slot_fully_visible(1, 1, 2));
        assert!(layout.placement_area(1, 1, 1, 80, 2).is_none());
        assert!(layout.visible_slots(1, 2).contains(&1));
        assert!(!layout.visible_slots(4, 3).contains(&1));

        // Scroll near the bottom: slot A disappears, B may be partial or gone.
        let bottom = layout.content_len.saturating_sub(1);
        assert!(!layout.visible_slots(bottom, 1).contains(&0));
        assert!(layout.placement_area(0, bottom, 1, 80, 1).is_none());
    }

    #[test]
    fn placeholder_rows_replace_document_lines_for_errors_and_disabled() {
        let doc = render_markdown("> ![remote](https://example.com/a.png?token=1)\n");
        let mut state = MarkdownImagesState::new();
        let mut next = 0;
        state.ensure_slots(&doc, &mut next, false);
        let slot = state.slots.get(&0).unwrap();
        assert!(matches!(slot.status, InlineStatus::Disabled(_)));
        let layout = MarkdownLayout::compute(&doc, Some(&state));
        assert_eq!(layout.content_len, 1);
        match &layout.rows[0] {
            LayoutRow::Placeholder { id, text } => {
                assert_eq!(*id, 0);
                assert!(text.contains("│ [image: remote — remote images disabled]"), "{text}");
            }
            other => panic!("unexpected row {other:?}"),
        }

        // Error placeholder also replaces the doc line and keeps prefixes.
        let mut error_state = MarkdownImagesState::new();
        let mut next = 0;
        error_state.ensure_slots(&doc, &mut next, true);
        error_state.slots.get_mut(&0).unwrap().fail_with_message(
            "https://example.com/a.png: network failed".into(),
        );
        let layout = MarkdownLayout::compute(&doc, Some(&error_state));
        match &layout.rows[0] {
            LayoutRow::Placeholder { text, .. } => {
                assert!(text.contains("network failed"), "{text}");
                assert!(!text.contains("token"), "{text}");
            }
            other => panic!("unexpected row {other:?}"),
        }
    }

    #[test]
    fn allocates_unique_streams_across_states_and_reloads() {
        let doc = render_markdown("![a](a.png)\n\n![b](b.png)\n");
        let mut next = 0u64;
        let mut first = MarkdownImagesState::new();
        first.ensure_slots(&doc, &mut next, true);
        assert_eq!(first.slots[&0].stream, 1);
        assert_eq!(first.slots[&1].stream, 2);
        let mut second = MarkdownImagesState::new();
        second.ensure_slots(&doc, &mut next, true);
        assert_eq!(second.slots[&0].stream, 3);
        assert_eq!(second.slots[&1].stream, 4);
        let mut wrapped = u64::MAX;
        assert_eq!(alloc_stream(&mut wrapped), 1);
    }

    fn remote_state_with_request() -> (MarkdownImagesState, u64) {
        let doc = render_markdown("![remote](https://example.com/pic.png)\n");
        let mut state = MarkdownImagesState::new();
        let mut next = 0;
        state.ensure_slots(&doc, &mut next, true);
        let stream = state.slots[&0].stream;
        state.slots.get_mut(&0).unwrap().fetch_request = Some(InlineFetchRequest {
            seq: 7,
            request_id: stream,
            url: "https://example.com/pic.png".into(),
        });
        (state, stream)
    }

    #[test]
    fn fetch_outcomes_require_exact_epoch_seq_request_and_url_correlation() {
        let (mut state, stream) = remote_state_with_request();
        let fetched = Fetched {
            bytes: Arc::new(vec![1, 2, 3]),
            final_url: "https://cdn.example.com/pic.png".into(),
            version: 9,
            content_type: Some("image/png".into()),
        };
        let base = FetchOutcome {
            epoch: 1,
            seq: 7,
            request_id: stream,
            url: "https://example.com/pic.png".into(),
            result: Ok(Arc::new(fetched)),
        };
        // Wrong seq, wrong url and wrong request id are ignored and leave the
        // active request intact.
        let mut wrong = FetchOutcome {
            epoch: 1,
            seq: 8,
            request_id: stream,
            url: "https://example.com/pic.png".into(),
            result: Err("stale".into()),
        };
        assert!(!state.apply_fetch_outcome(&wrong));
        wrong.seq = 7;
        wrong.url = "https://example.com/other.png".into();
        assert!(!state.apply_fetch_outcome(&wrong));
        wrong.url = "https://example.com/pic.png".into();
        wrong.request_id = stream + 100;
        assert!(!state.apply_fetch_outcome(&wrong));
        assert!(state.slots[&0].fetch_request.is_some());
        assert!(state.slots[&0].status == InlineStatus::Pending);

        assert!(state.apply_fetch_outcome(&base));
        let slot = &state.slots[&0];
        assert!(slot.fetch_request.is_none());
        let handle = slot.fetched.as_ref().expect("fetched bytes retained");
        assert_eq!(handle.key, "https://cdn.example.com/pic.png#9");
        assert_eq!(handle.bytes.as_slice(), &[1, 2, 3]);
        // Replaying a stale outcome is ignored.
        assert!(!state.apply_fetch_outcome(&base));

        // Fetch errors are terminal and redact query strings in the message.
        let doc = render_markdown("![r](https://example.com/x.png?token=secret)\n");
        let mut state = MarkdownImagesState::new();
        let mut next = 0;
        state.ensure_slots(&doc, &mut next, true);
        let slot = state.slots.get_mut(&0).unwrap();
        let stream = slot.stream;
        let url = slot.url.clone().unwrap();
        slot.fetch_request = Some(InlineFetchRequest {
            seq: 4,
            request_id: stream,
            url: url.clone(),
        });
        let failed = FetchOutcome {
            epoch: 1,
            seq: 4,
            request_id: stream,
            url,
            result: Err("timeout".into()),
        };
        assert!(state.apply_fetch_outcome(&failed));
        let slot = &state.slots[&0];
        assert!(matches!(slot.status, InlineStatus::Error(_)));
        let text = slot.placeholder_text().unwrap();
        assert!(text.contains("timeout"), "{text}");
        assert!(!text.contains("secret"), "{text}");
        assert!(slot.fetched.is_none());
    }

    #[test]
    fn graphic_outcomes_match_stream_generation_source_and_reload() {
        let (mut state, stream) = remote_state_with_request();
        let fetched = Fetched {
            bytes: Arc::new(vec![1, 2, 3]),
            final_url: "https://cdn.example.com/pic.png".into(),
            version: 9,
            content_type: None,
        };
        assert!(state.apply_fetch_outcome(&FetchOutcome {
            epoch: 1,
            seq: 7,
            request_id: stream,
            url: "https://example.com/pic.png".into(),
            result: Ok(Arc::new(fetched)),
        }));
        let key = state.slots[&0].fetched.as_ref().unwrap().key.clone();
        let geometry = MarkdownGeometry {
            content_start: 1,
            content_cols: 80,
            content_rows: 23,
            cell_width: 8,
            cell_height: 16,
        };

        // Submit a probe request (generation 1, 64x64).
        {
            let slot = state.slots.get_mut(&0).unwrap();
            slot.next_generation = 1;
            slot.render_request = Some(InlineRequest {
                seq: 11,
                generation: 1,
                width: PROBE_WIDTH,
                height: PROBE_HEIGHT,
                key: key.clone(),
                mode: GraphicRenderMode::Still,
            });
        }
        let probe = GraphicOutcome {
            epoch: 1,
            seq: 11,
            stream,
            generation: 1,
            result: Ok(still_rendered(
                meta(16, 16),
                64,
                64,
                Arc::new(vec![0u8; 64 * 64 * 4]),
            )),
        };
        // Wrong seq/generation/key are ignored.
        let wrong_probe = GraphicOutcome {
            epoch: 1,
            seq: 12,
            stream,
            generation: 1,
            result: Err("stale".into()),
        };
        assert!(!state.apply_graphic_outcome(&wrong_probe, Some(geometry)));
        assert!(state.slots[&0].render_request.is_some());
        assert!(state.apply_graphic_outcome(&probe, Some(geometry)));
        let slot = &state.slots[&0];
        assert!(matches!(slot.status, InlineStatus::MetaKnown));
        assert!(slot.meta.is_some());
        assert_eq!(
            slot.layout,
            Some(ImageLayout {
                rows: 1,
                cols: 2,
                width_px: 16,
                height_px: 16
            })
        );
        assert!(slot.rendered.is_none());

        // Final render request (generation 2, 16x16).
        {
            let slot = state.slots.get_mut(&0).unwrap();
            slot.next_generation = 2;
            slot.status = InlineStatus::Rendering;
            slot.render_request = Some(InlineRequest {
                seq: 13,
                generation: 2,
                width: 16,
                height: 16,
                key,
                mode: GraphicRenderMode::Still,
            });
        }
        let final_outcome = GraphicOutcome {
            epoch: 1,
            seq: 13,
            stream,
            generation: 2,
            result: Ok(still_rendered(
                meta(16, 16),
                16,
                16,
                Arc::new(vec![7u8; 16 * 16 * 4]),
            )),
        };
        assert!(state.apply_graphic_outcome(&final_outcome, Some(geometry)));
        let slot = &state.slots[&0];
        assert!(matches!(slot.status, InlineStatus::Ready));
        assert_eq!(slot.rendered_version, 1);
        assert_eq!(slot.rendered.as_ref().unwrap().width, 16);
        assert_eq!(slot.layout.unwrap().cols, 2);
        assert!(slot.fetched.is_some());

        // Stale outcome for an old stream after reload is ignored.
        let old_stream = stream;
        let mut reloaded = MarkdownImagesState::new();
        let mut next = 100;
        reloaded.ensure_slots(
            &render_markdown("![remote](https://example.com/pic.png)\n"),
            &mut next,
            true,
        );
        assert_ne!(reloaded.slots[&0].stream, old_stream);
        assert!(!reloaded.apply_graphic_outcome(&final_outcome, Some(geometry)));

        // Superseded clears the matching request without showing an error.
        let slot = state.slots.get_mut(&0).unwrap();
        slot.status = InlineStatus::Rendering;
        slot.rendered = None;
        slot.next_generation = 3;
        slot.fetched = Some(FetchedHandle {
            key: "k".into(),
            bytes: Arc::new(vec![1]),
            final_url: "https://cdn.example.com/pic.png".into(),
            version: 9,
        });
        slot.render_request = Some(InlineRequest {
            seq: 14,
            generation: 3,
            width: 16,
            height: 16,
            key: "k".into(),
            mode: GraphicRenderMode::Still,
        });
        let superseded = GraphicOutcome {
            epoch: 1,
            seq: 14,
            stream: slot.stream,
            generation: 3,
            result: Err("superseded".into()),
        };
        assert!(state.apply_graphic_outcome(&superseded, Some(geometry)));
        let slot = &state.slots[&0];
        assert!(matches!(slot.status, InlineStatus::MetaKnown));
        assert!(slot.render_request.is_none());

        // Terminal decode error drops fetched bytes and sticks as Error.
        {
            let slot = state.slots.get_mut(&0).unwrap();
            slot.status = InlineStatus::Pending;
            slot.meta = None;
            slot.layout = None;
            slot.next_generation = 4;
            slot.fetched = Some(FetchedHandle {
                key: "bad".into(),
                bytes: Arc::new(vec![1]),
                final_url: "https://cdn.example.com/pic.png".into(),
                version: 9,
            });
            slot.render_request = Some(InlineRequest {
                seq: 15,
                generation: 4,
                width: PROBE_WIDTH,
                height: PROBE_HEIGHT,
                key: "bad".into(),
                mode: GraphicRenderMode::Still,
            });
        }
        let failed = GraphicOutcome {
            epoch: 1,
            seq: 15,
            stream,
            generation: 4,
            result: Err("decode failed".into()),
        };
        assert!(state.apply_graphic_outcome(&failed, Some(geometry)));
        let slot = &state.slots[&0];
        assert!(matches!(slot.status, InlineStatus::Error(_)));
        assert!(slot.fetched.is_none());
        assert!(slot.rendered.is_none());
        assert!(slot.layout.is_none());
        assert!(matches!(slot.status, InlineStatus::Error(_)));
    }

    #[test]
    fn deactivate_and_budget_evict_ready_slots_back_to_pending() {
        let doc = render_markdown("![a](a.png)\n");
        let mut state = MarkdownImagesState::new();
        let mut next = 0;
        state.ensure_slots(&doc, &mut next, true);
        let layout = ImageLayout {
            rows: 1,
            cols: 2,
            width_px: 16,
            height_px: 16,
        };
        state.slots.insert(0, ready_slot(0, "a", layout));
        state.slots.get_mut(&0).unwrap().fetched = Some(FetchedHandle {
            key: "k".into(),
            bytes: Arc::new(vec![0u8; 1024]),
            final_url: "https://example.com/a.png".into(),
            version: 1,
        });
        state.usage = 4;
        state.slots.get_mut(&0).unwrap().last_used = 4;
        state.deactivate();
        let slot = &state.slots[&0];
        assert!(matches!(slot.status, InlineStatus::Pending));
        assert!(slot.rendered.is_none());
        assert!(slot.layout.is_none());
        assert!(slot.fetched.is_none());
        assert!(slot.render_request.is_none());
        assert!(slot.fetch_request.is_none());

        // More than 8 ready slots: least recently used slots are evicted.
        let mut state = MarkdownImagesState::new();
        state.slots.clear();
        for index in 0..10 {
            let mut slot = ready_slot(index, &format!("i{index}"), layout);
            slot.last_used = (index + 1) as u64;
            state.slots.insert(index, slot);
        }
        state.usage = 10;
        assert!(state.enforce_budget());
        let ready: Vec<usize> = state
            .slots
            .iter()
            .filter(|(_, slot)| matches!(slot.status, InlineStatus::Ready))
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(ready.len(), MAX_RETAINED_READY);
        assert_eq!(ready, vec![2, 3, 4, 5, 6, 7, 8, 9]);
        let evicted = &state.slots[&0];
        assert!(matches!(evicted.status, InlineStatus::Pending));
        assert!(evicted.rendered.is_none());
        assert!(evicted.layout.is_none());
        assert!(evicted.fetched.is_none());

        // Byte budget evicts a single oversized retained ready slot.
        let mut heavy = MarkdownImagesState::new();
        let mut slot = ready_slot(0, "heavy", layout);
        slot.rendered = Some(still_rendered(
            meta(16, 16),
            1,
            1,
            Arc::new(vec![0u8; IMAGE_MEMORY_BUDGET + 1]),
        ));
        heavy.slots.insert(0, slot);
        assert!(heavy.enforce_budget());
        assert!(matches!(heavy.slots[&0].status, InlineStatus::Pending));
        assert_eq!(heavy.retained_bytes(), 0);
    }

    #[test]
    fn ready_doc_placeholder_renders_screen_style_caption_text() {
        let doc: MarkdownDoc = MarkdownDoc {
            lines: vec![vec![StyledSpan::styled(
                "[image: cap]",
                SpanStyle::new().dim(),
            )]],
            truncated: false,
            images: vec![MarkdownImage {
                id: 0,
                alt: "cap".into(),
                source: "a.png".into(),
                title: None,
                line: 0,
            }],
        };
        let mut state = MarkdownImagesState::new();
        let slot = ready_slot(
            0,
            "cap",
            ImageLayout {
                rows: 1,
                cols: 2,
                width_px: 16,
                height_px: 16,
            },
        );
        state.slots.insert(0, slot);
        let slot = &state.slots[&0];
        assert_eq!(slot.caption_text(), "[image: cap — 16x16 png]");
        let layout = MarkdownLayout::compute(&doc, Some(&state));
        assert_eq!(layout.content_len, 1);
        assert!(!layout.rows.is_empty());
        let _ = StyledLine::new();
    }

    fn slot_fetched(id: usize, bytes: Arc<Vec<u8>>, last_used: u64) -> InlineImageState {
        let mut slot = InlineImageState::new(
            &MarkdownImage {
                id,
                alt: format!("i{id}"),
                source: format!("https://example.com/i{id}.png"),
                title: None,
                line: id,
            },
            id as u64 + 1,
            true,
        );
        slot.status = InlineStatus::Pending;
        slot.fetched = Some(FetchedHandle {
            key: format!("https://example.com/i{id}.png#1"),
            bytes,
            final_url: format!("https://example.com/i{id}.png"),
            version: 1,
        });
        slot.last_used = last_used;
        slot
    }

    fn slot_ready_rendered(id: usize, rgba_bytes: usize, last_used: u64) -> InlineImageState {
        let mut slot = slot_fetched(id, Arc::new(Vec::new()), last_used);
        slot.fetched = None;
        slot.status = InlineStatus::Ready;
        slot.meta = Some(meta(16, 16));
        slot.rendered = Some(still_rendered(
            meta(16, 16),
            16,
            16,
            Arc::new(vec![0u8; rgba_bytes]),
        ));
        slot
    }

    #[test]
    fn retained_bytes_dedupes_fetched_arc_and_pending_render_bytes() {
        let bytes = Arc::new(vec![0u8; 1000]);
        let rgba = Arc::new(vec![0u8; 400]);
        let mut state = MarkdownImagesState::new();
        for id in 0..2 {
            let mut slot = slot_fetched(id, bytes.clone(), id as u64 + 1);
            slot.status = InlineStatus::Ready;
            slot.rendered = Some(still_rendered(meta(16, 16), 16, 16, rgba.clone()));
            let key = slot.fetched.as_ref().unwrap().key.clone();
            let stream = slot.stream;
            slot.render_request = Some(InlineRequest {
                seq: id as u64 + 10,
                generation: 1,
                width: PROBE_WIDTH,
                height: PROBE_HEIGHT,
                key,
                mode: GraphicRenderMode::Still,
            });
            slot.next_generation = 1;
            assert_eq!(stream, id as u64 + 1);
            state.slots.insert(id, slot);
        }
        assert_eq!(state.retained_bytes(), 1400);
        assert_eq!(state.reserved_bytes(), 2 * RENDER_RESERVATION_BYTES);
        assert_eq!(
            state.accounted_bytes(),
            1400 + 2 * RENDER_RESERVATION_BYTES
        );
    }

    #[test]
    fn enforce_budget_evicts_non_ready_fetched_and_mixed_lru_victims() {
        // Six non-ready fetched slots (48 MiB): the two lowest-priority
        // offscreen slots are evicted until 4 unique fetched Arcs (32 MiB)
        // remain; visible slots are protected by last_used.
        {
            let mut state = MarkdownImagesState::new();
            let priorities = [1u64, 2, 10, 11, 12, 13];
            for (id, priority) in priorities.into_iter().enumerate() {
                let bytes = Arc::new(vec![0u8; 8 * 1024 * 1024]);
                state
                    .slots
                    .insert(id, slot_fetched(id, bytes, priority));
            }
            let now = Instant::now();
            assert!(state.enforce_budget_at(now));
            assert_eq!(state.retained_bytes(), 32 * 1024 * 1024);
            assert!(state.accounted_bytes() <= IMAGE_MEMORY_BUDGET);
            for id in 0..2 {
                let slot = &state.slots[&id];
                assert!(matches!(slot.status, InlineStatus::Pending));
                assert!(slot.fetched.is_none());
                assert!(slot.retry_due.is_some());
                assert_eq!(slot.last_used, priorities[id]);
            }
            for id in 2..6 {
                let slot = &state.slots[&id];
                assert!(slot.fetched.is_some(), "visible slot {id} was evicted");
                assert_eq!(slot.last_used, priorities[id]);
            }
        }

        // Mixed Ready + non-ready: LRU across all slots, regardless of status.
        {
            let mut state = MarkdownImagesState::new();
            state
                .slots
                .insert(0, slot_ready_rendered(0, 20 * 1024 * 1024, 5));
            state.slots.insert(
                1,
                slot_fetched(1, Arc::new(vec![0u8; 15 * 1024 * 1024]), 1),
            );
            assert!(state.enforce_budget());
            assert!(state.slots[&1].fetched.is_none());
            assert!(matches!(state.slots[&1].status, InlineStatus::Pending));
            assert!(state.slots[&0].rendered.is_some());
            assert_eq!(state.retained_bytes(), 20 * 1024 * 1024);
        }
        {
            let mut state = MarkdownImagesState::new();
            state
                .slots
                .insert(0, slot_ready_rendered(0, 20 * 1024 * 1024, 1));
            state.slots.insert(
                1,
                slot_fetched(1, Arc::new(vec![0u8; 15 * 1024 * 1024]), 5),
            );
            assert!(state.enforce_budget());
            assert!(state.slots[&0].rendered.is_none());
            assert!(matches!(state.slots[&0].status, InlineStatus::Pending));
            assert!(state.slots[&1].fetched.is_some());
            assert_eq!(state.retained_bytes(), 15 * 1024 * 1024);
        }
    }

    #[test]
    fn eviction_clears_requests_rejects_stale_outcomes_without_geometry() {
        let key = "https://example.com/pic.png#1";
        let url = "https://example.com/pic.png";
        let big = Arc::new(vec![0u8; 40 * 1024 * 1024]);
        let mut state = MarkdownImagesState::new();
        let mut slot = InlineImageState::new(
            &MarkdownImage {
                id: 0,
                alt: "pic".into(),
                source: url.into(),
                title: None,
                line: 0,
            },
            1,
            true,
        );
        slot.fetched = Some(FetchedHandle {
            key: key.into(),
            bytes: big,
            final_url: url.into(),
            version: 1,
        });
        slot.fetch_request = Some(InlineFetchRequest {
            seq: 7,
            request_id: 1,
            url: url.into(),
        });
        slot.render_request = Some(InlineRequest {
            seq: 11,
            generation: 1,
            width: PROBE_WIDTH,
            height: PROBE_HEIGHT,
            key: key.into(),
            mode: GraphicRenderMode::Still,
        });
        slot.next_generation = 1;
        slot.last_used = 42;
        state.slots.insert(0, slot);
        let doc = render_markdown("![pic](https://example.com/pic.png)\n");
        let now = Instant::now();
        // Sync runs this enforcement before its geometry None early return.
        let mut scroll = 0usize;
        let mut blocked = BTreeSet::new();
        assert!(enforce_initial_budget(
            &mut state,
            &doc,
            None,
            &mut scroll,
            now,
            &mut blocked,
        ));
        assert!(blocked.contains(&0));
        let slot = &state.slots[&0];
        assert!(matches!(slot.status, InlineStatus::Pending));
        assert!(slot.rendered.is_none());
        assert!(slot.layout.is_none());
        assert!(slot.fetched.is_none());
        assert!(slot.meta.is_none());
        assert!(slot.fetch_request.is_none());
        assert!(slot.render_request.is_none());
        assert_eq!(slot.last_used, 42);
        assert_eq!(slot.retry_due, Some(now + MAX_POLL));
        assert_eq!(state.retained_bytes(), 0);
        assert_eq!(state.reserved_bytes(), 0);

        let stale_fetch = FetchOutcome {
            epoch: 1,
            seq: 7,
            request_id: 1,
            url: url.into(),
            result: Ok(Arc::new(Fetched {
                bytes: Arc::new(vec![1, 2, 3]),
                final_url: url.into(),
                version: 2,
                content_type: None,
            })),
        };
        assert!(!state.apply_fetch_outcome(&stale_fetch));
        let stale_graphic = GraphicOutcome {
            epoch: 1,
            seq: 11,
            stream: 1,
            generation: 1,
            result: Ok(still_rendered(
                meta(4, 4),
                4,
                4,
                Arc::new(vec![0u8; 4 * 4 * 4]),
            )),
        };
        assert!(!state.apply_graphic_outcome(&stale_graphic, None));
        let slot = &state.slots[&0];
        assert!(matches!(slot.status, InlineStatus::Pending));
        assert!(slot.fetched.is_none());
        assert!(slot.rendered.is_none());
        assert_eq!(state.retained_bytes(), 0);
        assert!(!state.enforce_budget_at(now));

        // Same enforcement runs before the visible_rows == 0 early return.
        let big = Arc::new(vec![0u8; 40 * 1024 * 1024]);
        state
            .slots
            .get_mut(&0)
            .unwrap()
            .fetched = Some(FetchedHandle {
            key: key.into(),
            bytes: big,
            final_url: url.into(),
            version: 1,
        });
        let geometry = MarkdownGeometry {
            content_start: 1,
            content_cols: 80,
            content_rows: 0,
            cell_width: 8,
            cell_height: 16,
        };
        let mut blocked = BTreeSet::new();
        assert!(enforce_initial_budget(
            &mut state,
            &doc,
            Some(geometry),
            &mut scroll,
            now,
            &mut blocked,
        ));
        assert!(state.slots[&0].fetched.is_none());
        assert_eq!(state.retained_bytes(), 0);
    }

    #[test]
    fn reservation_gating_limits_starts_and_make_room_respects_priority() {
        {
            let mut state = MarkdownImagesState::new();
            for id in 0..8 {
                let slot = InlineImageState::new(
                    &MarkdownImage {
                        id,
                        alt: format!("i{id}"),
                        source: format!("https://example.com/i{id}.png"),
                        title: None,
                        line: id,
                    },
                    id as u64 + 1,
                    true,
                );
                state.slots.insert(id, slot);
            }
            let visible: Vec<usize> = (0..8).collect();
            state.touch_visible(&visible);
            let mut accepted = 0;
            for id in visible {
                if state.can_reserve(FETCH_RESERVATION_BYTES) {
                    let slot = state.slots.get_mut(&id).unwrap();
                    let request_id = slot.stream;
                    let url = slot.url.clone().unwrap();
                    slot.fetch_request = Some(InlineFetchRequest {
                        seq: id as u64 + 1,
                        request_id,
                        url,
                    });
                    accepted += 1;
                }
            }
            assert_eq!(accepted, 4);
            assert_eq!(state.reserved_bytes(), 4 * FETCH_RESERVATION_BYTES);
            assert!(state.accounted_bytes() <= IMAGE_MEMORY_BUDGET);
            assert!(!state.can_reserve(FETCH_RESERVATION_BYTES));
        }

        // Lower-priority retained bytes are evicted to make room for a
        // protected visible slot; the victim's request state is cleared and
        // its retry is deferred.
        {
            let now = Instant::now();
            let mut state = MarkdownImagesState::new();
            let mut protect = InlineImageState::new(
                &MarkdownImage {
                    id: 0,
                    alt: "p".into(),
                    source: "https://example.com/p.png".into(),
                    title: None,
                    line: 0,
                },
                1,
                true,
            );
            protect.last_used = 10;
            state.slots.insert(0, protect);
            state.slots.insert(
                1,
                slot_fetched(1, Arc::new(vec![0u8; 30 * 1024 * 1024]), 1),
            );
            let mut blocked = BTreeSet::new();
            assert!(!state.can_reserve(RENDER_RESERVATION_BYTES));
            assert!(state.make_room_for(
                RENDER_RESERVATION_BYTES,
                0,
                now,
                &mut blocked
            ));
            assert!(blocked.contains(&1));
            assert!(state.can_reserve(RENDER_RESERVATION_BYTES));
            let victim = &state.slots[&1];
            assert!(matches!(victim.status, InlineStatus::Pending));
            assert!(victim.fetched.is_none());
            assert_eq!(victim.retry_due, Some(now + MAX_POLL));
            assert!(state.slots[&0].url.is_some());
            assert_eq!(state.retained_bytes(), 0);
        }

        // A lower-priority visible slot cannot evict higher-priority retained
        // bytes or thrash in the same sync.
        {
            let now = Instant::now();
            let mut state = MarkdownImagesState::new();
            let mut protect = InlineImageState::new(
                &MarkdownImage {
                    id: 0,
                    alt: "p".into(),
                    source: "https://example.com/p.png".into(),
                    title: None,
                    line: 0,
                },
                1,
                true,
            );
            protect.last_used = 1;
            state.slots.insert(0, protect);
            state.slots.insert(
                1,
                slot_fetched(1, Arc::new(vec![0u8; 30 * 1024 * 1024]), 5),
            );
            let mut blocked = BTreeSet::new();
            assert!(!state.make_room_for(
                RENDER_RESERVATION_BYTES,
                0,
                now,
                &mut blocked
            ));
            assert!(blocked.is_empty());
            assert!(state.slots[&1].fetched.is_some());
            assert!(!state.can_reserve(RENDER_RESERVATION_BYTES));
        }
    }

    #[test]
    fn animated_layout_uses_per_frame_pixel_cap() {
        let still_meta = meta(960, 960);
        let still = image_layout_for_meta(&still_meta, 20, 20, 60, 60).unwrap();
        assert_eq!(
            still,
            ImageLayout {
                rows: 16,
                cols: 16,
                width_px: 960,
                height_px: 960
            }
        );
        let animated = image_layout_for_meta(&animated_meta(960, 960, 3), 20, 20, 60, 60)
            .ok()
            .expect("animated layout reduces to animation cap");
        assert!(
            u64::from(animated.width_px) * u64::from(animated.height_px)
                <= imaging::GRAPHIC_ANIM_MAX_FRAME_PIXELS
        );
        assert!(animated.width_px < still.width_px);
        assert!(animated.width_px > 0 && animated.height_px > 0);
        assert_eq!(animated.width_px % 60, 0);
        assert_eq!(animated.height_px % 60, 0);

        // A cell that fits the still cap can exceed the animated frame cap.
        let wide_cell_still = image_layout_for_meta(&meta(16, 16), 80, 23, 1000, 1000)
            .expect("1M px cell fits still cap");
        assert_eq!((wide_cell_still.width_px, wide_cell_still.height_px), (1000, 1000));
        assert!(matches!(
            image_layout_for_meta(&animated_meta(16, 16, 2), 80, 23, 1000, 1000),
            Err(LayoutFit::TooLarge(_))
        ));
    }

    #[test]
    fn render_mode_follows_meta_and_animated_probe_still_needs_final() {
        assert_eq!(final_render_mode(&meta(16, 16)), GraphicRenderMode::Still);
        assert_eq!(
            final_render_mode(&animated_meta(16, 16, 3)),
            GraphicRenderMode::Animated
        );
        let mut animated_flag = meta(16, 16);
        animated_flag.animated = true;
        assert_eq!(final_render_mode(&animated_flag), GraphicRenderMode::Animated);

        let geometry = MarkdownGeometry {
            content_start: 1,
            content_cols: 80,
            content_rows: 23,
            cell_width: 8,
            cell_height: 16,
        };

        // Still-mode probe of an animated source whose 64x64 box happens to
        // equal its final layout must not be reused as a finished still image.
        let mut slot = InlineImageState::new(
            &MarkdownImage {
                id: 0,
                alt: "anim".into(),
                source: "anim.gif".into(),
                title: None,
                line: 0,
            },
            1,
            true,
        );
        let probe = still_rendered(
            animated_meta(64, 64, 3),
            64,
            64,
            Arc::new(vec![1u8; 64 * 64 * 4]),
        );
        slot.accept_rendered(probe, Some(geometry));
        assert!(matches!(slot.status, InlineStatus::MetaKnown));
        assert!(slot.rendered.is_none());
        assert_eq!(slot.frame, 0);
        assert_eq!(slot.next_frame_due, None);

        let frames = vec![
            (color_frame(64, 64, [255, 0, 0, 255]), 40),
            (color_frame(64, 64, [0, 255, 0, 255]), 60),
            (color_frame(64, 64, [0, 0, 255, 255]), 100),
        ];
        let final_render = animated_rendered(
            animated_meta(64, 64, 3),
            64,
            64,
            frames,
        );
        slot.accept_rendered(final_render, Some(geometry));
        assert!(matches!(slot.status, InlineStatus::Ready));
        let rendered = slot.rendered.as_ref().unwrap();
        assert_eq!(rendered.frames.len(), 3);
        assert!(Arc::ptr_eq(&rendered.rgba, &rendered.frames[0].rgba));
        assert_eq!(slot.rendered_version, 1);
        assert_eq!((slot.frame, slot.next_frame_due), (0, None));
        assert!(slot.is_animated_rendered());
        assert_eq!(
            slot.caption_text(),
            "[image: anim — 64x64 gif, 3 frames, frame 1/3]"
        );

        // A non-animated source can still reuse a matching still-mode probe.
        let mut still_slot = InlineImageState::new(
            &MarkdownImage {
                id: 1,
                alt: "still".into(),
                source: "still.png".into(),
                title: None,
                line: 1,
            },
            2,
            true,
        );
        let still_probe = still_rendered(
            meta(64, 64),
            64,
            64,
            Arc::new(vec![2u8; 64 * 64 * 4]),
        );
        still_slot.accept_rendered(still_probe, Some(geometry));
        assert!(matches!(still_slot.status, InlineStatus::Ready));
        assert_eq!(still_slot.rendered.as_ref().unwrap().frames.len(), 1);
        assert!(!still_slot.is_animated_rendered());
    }

    #[test]
    fn caption_text_uses_rendered_frames_when_meta_count_differs() {
        let meta = animated_meta(64, 64, 300);
        let frames = vec![
            (color_frame(64, 64, [255, 0, 0, 255]), 40),
            (color_frame(64, 64, [0, 255, 0, 255]), 60),
            (color_frame(64, 64, [0, 0, 255, 255]), 100),
        ];
        let mut slot = InlineImageState::new(
            &MarkdownImage {
                id: 0,
                alt: "anim".into(),
                source: "anim.gif".into(),
                title: None,
                line: 0,
            },
            1,
            true,
        );
        slot.status = InlineStatus::Ready;
        slot.meta = Some(meta.clone());
        slot.rendered = Some(animated_rendered(meta.clone(), 64, 64, frames));
        assert_eq!(
            slot.caption_text(),
            "[image: anim — 64x64 gif, 3 frames, frame 1/3]"
        );
        slot.frame = 4;
        assert_eq!(
            slot.caption_text(),
            "[image: anim — 64x64 gif, 3 frames, frame 2/3]"
        );

        // A single rendered frame suppresses the prepared meta count.
        slot.meta = Some(animated_meta(64, 64, 300));
        slot.rendered = Some(still_rendered(
            animated_meta(64, 64, 300),
            64,
            64,
            Arc::new(vec![0u8; 64 * 64 * 4]),
        ));
        slot.frame = 0;
        assert_eq!(slot.caption_text(), "[image: anim — 64x64 gif]");

        // Without a rendered result the meta frame count is the fallback.
        slot.rendered = None;
        assert_eq!(
            slot.caption_text(),
            "[image: anim — 64x64 gif, 300 frames]"
        );
    }

    #[test]
    fn partial_slot_synced_before_wake_does_not_bump_rendered_version() {
        let layout = ImageLayout {
            rows: 2,
            cols: 2,
            width_px: 16,
            height_px: 32,
        };
        let frames = vec![
            (color_frame(16, 32, [255, 0, 0, 255]), 40),
            (color_frame(16, 32, [0, 255, 0, 255]), 60),
        ];
        let mut state = MarkdownImagesState::new();
        let mut slot = animated_slot(0, layout, frames);
        slot.rendered_version = 1;
        state.slots.insert(0, slot);
        let doc = MarkdownDoc {
            lines: vec![vec![StyledSpan::plain("[image: anim]")]],
            truncated: false,
            images: vec![MarkdownImage {
                id: 0,
                alt: "anim".into(),
                source: "anim.gif".into(),
                title: None,
                line: 0,
            }],
        };
        let layout_map = MarkdownLayout::compute(&doc, Some(&state));
        let placed_at = |scroll: usize, rows: usize| -> Vec<usize> {
            layout_map
                .visible_slots(scroll, rows)
                .into_iter()
                .filter(|id| {
                    layout_map
                        .placement_area(*id, scroll, 1, 80, rows as u16)
                        .is_some()
                })
                .collect()
        };
        assert_eq!(placed_at(0, 4), vec![0]);
        // Scrolling one row makes the two-row slot partially visible.
        assert!(layout_map.visible_slots(1, 4).contains(&0));
        assert!(placed_at(1, 4).is_empty());

        let t0 = Instant::now();
        assert!(state.sync_animation(&placed_at(0, 4), true, t0));
        assert_eq!(
            state.slots[&0].next_frame_due,
            Some(t0 + Duration::from_millis(40))
        );
        let due = t0 + Duration::from_millis(40);
        // Wake syncs visibility first: the partial slot loses its timer, so
        // advancing at the old due instant must not bump rendered_version.
        assert!(state.sync_animation(&placed_at(1, 4), true, due));
        assert_eq!(state.slots[&0].next_frame_due, None);
        assert!(!state.advance_animation(due));
        assert_eq!(state.slots[&0].rendered_version, 1);
        assert_eq!(state.slots[&0].frame, 0);
    }

    #[test]
    fn sync_animation_arms_only_placed_slots_and_pause_clears_timers() {
        let layout = ImageLayout {
            rows: 1,
            cols: 2,
            width_px: 16,
            height_px: 16,
        };
        let make_frames = |delay: u32| {
            vec![
                (color_frame(16, 16, [255, 0, 0, 255]), delay),
                (color_frame(16, 16, [0, 255, 0, 255]), delay + 20),
            ]
        };
        let mut state = MarkdownImagesState::new();
        let mut first = animated_slot(0, layout, make_frames(40));
        first.rendered_version = 1;
        let mut second = animated_slot(1, layout, make_frames(70));
        second.rendered_version = 1;
        let static_slot = ready_slot(2, "still", layout);
        state.slots.insert(0, first);
        state.slots.insert(1, second);
        state.slots.insert(2, static_slot);

        let t0 = Instant::now();
        assert!(state.sync_animation(&[0, 2], true, t0));
        assert_eq!(state.slots[&0].next_frame_due, Some(t0 + Duration::from_millis(40)));
        assert_eq!(state.slots[&1].next_frame_due, None);
        assert_eq!(state.slots[&2].next_frame_due, None);
        assert_eq!(state.slots[&0].rendered_version, 1);
        assert_eq!(state.earliest_frame_due(), Some(t0 + Duration::from_millis(40)));

        // Repeated sync preserves an already-armed timer.
        assert!(!state.sync_animation(&[0, 2], true, t0 + Duration::from_millis(10)));
        assert_eq!(state.slots[&0].next_frame_due, Some(t0 + Duration::from_millis(40)));

        // Slot that scrolls out or becomes partially visible loses its timer
        // without bumping the rendered version.
        assert!(state.sync_animation(&[2], true, t0 + Duration::from_millis(20)));
        assert_eq!(state.slots[&0].next_frame_due, None);
        assert_eq!(state.slots[&0].rendered_version, 1);
        assert_eq!(state.slots[&0].frame, 0);
        assert_eq!(state.earliest_frame_due(), None);

        assert!(state.sync_animation(&[0, 1], true, t0 + Duration::from_millis(30)));
        assert_eq!(state.slots[&0].next_frame_due, Some(t0 + Duration::from_millis(70)));
        assert_eq!(state.slots[&1].next_frame_due, Some(t0 + Duration::from_millis(100)));

        // Disabled animations clear every timer.
        assert!(state.sync_animation(&[0, 1], false, t0 + Duration::from_millis(40)));
        assert_eq!(state.slots[&0].next_frame_due, None);
        assert_eq!(state.slots[&1].next_frame_due, None);
        assert!(!state.sync_animation(&[0, 1], false, t0 + Duration::from_millis(50)));

        assert!(state.sync_animation(&[0, 1], true, t0 + Duration::from_millis(60)));
        state.pause_animations();
        assert_eq!(state.slots[&0].next_frame_due, None);
        assert_eq!(state.slots[&1].next_frame_due, None);
        assert_eq!(state.earliest_frame_due(), None);
    }

    #[test]
    fn advance_animation_uses_cumulative_delays_and_bumps_version_once() {
        let layout = ImageLayout {
            rows: 1,
            cols: 2,
            width_px: 16,
            height_px: 16,
        };
        let frames = vec![
            (color_frame(16, 16, [255, 0, 0, 255]), 40),
            (color_frame(16, 16, [0, 255, 0, 255]), 60),
            (color_frame(16, 16, [0, 0, 255, 255]), 100),
        ];
        let mut slot = animated_slot(0, layout, frames);
        slot.rendered_version = 1;
        let mut state = MarkdownImagesState::new();
        state.slots.insert(0, slot);

        let t0 = Instant::now();
        assert!(!state.advance_animation(t0));
        assert!(state.sync_animation(&[0], true, t0));
        let slot = &state.slots[&0];
        assert_eq!(slot.frame, 0);
        assert_eq!(slot.next_frame_due, Some(t0 + Duration::from_millis(40)));
        let frame0 = slot.rendered_frame().unwrap().clone();
        assert_eq!(&frame0[0..4], &[255, 0, 0, 255]);

        assert!(!state.advance_animation(t0 + Duration::from_millis(39)));
        assert_eq!(state.slots[&0].frame, 0);
        assert_eq!(state.slots[&0].rendered_version, 1);

        assert!(state.advance_animation(t0 + Duration::from_millis(40)));
        let slot = &state.slots[&0];
        assert_eq!(slot.frame, 1);
        assert_eq!(slot.rendered_version, 2);
        assert_eq!(slot.next_frame_due, Some(t0 + Duration::from_millis(100)));
        let frame1 = slot.rendered_frame().unwrap().clone();
        assert_eq!(&frame1[0..4], &[0, 255, 0, 255]);
        assert!(!Arc::ptr_eq(&frame0, &frame1));

        // Late wake skips elapsed steps in one advance and bumps once.
        assert!(state.advance_animation(t0 + Duration::from_millis(210)));
        let slot = &state.slots[&0];
        assert_eq!(slot.frame, 0);
        assert_eq!(slot.rendered_version, 3);
        assert_eq!(slot.next_frame_due, Some(t0 + Duration::from_millis(240)));
        let frame2wrap = slot.rendered_frame().unwrap().clone();
        assert_eq!(&frame2wrap[0..4], &[255, 0, 0, 255]);

        // Very late wake is capped at 1000 skipped steps and clamped past now
        // so wake scheduling never spins at zero delay.
        let far = t0 + Duration::from_secs(1_000_000);
        assert!(state.advance_animation(far));
        let slot = &state.slots[&0];
        assert_eq!(slot.rendered_version, 4);
        let due = slot.next_frame_due.unwrap();
        assert!(due > far, "late clamp must move the next due past now");
        let current_delay = slot
            .rendered
            .as_ref()
            .unwrap()
            .frames[slot.frame]
            .delay_ms;
        assert_eq!(
            due,
            far + Duration::from_millis(u64::from(current_delay.max(1)))
        );

        // A static slot never arms or advances.
        let mut static_state = MarkdownImagesState::new();
        static_state.slots.insert(0, ready_slot(0, "still", layout));
        assert!(!static_state.sync_animation(&[0], true, t0));
        assert_eq!(static_state.slots[&0].next_frame_due, None);
        assert!(!static_state.advance_animation(t0 + Duration::from_secs(10)));
        assert_eq!(static_state.slots[&0].rendered_version, 1);
    }

    #[test]
    fn retained_bytes_counts_unique_animation_frames_once() {
        let layout = ImageLayout {
            rows: 1,
            cols: 2,
            width_px: 16,
            height_px: 16,
        };
        let frame_len = 16 * 16 * 4;
        let frames = vec![
            (color_frame(16, 16, [1, 2, 3, 255]), 10),
            (color_frame(16, 16, [4, 5, 6, 255]), 20),
            (color_frame(16, 16, [7, 8, 9, 255]), 30),
        ];
        let mut first = animated_slot(0, layout, frames.clone());
        first.fetched = Some(FetchedHandle {
            key: "https://example.com/a.gif#1".into(),
            bytes: Arc::new(vec![0u8; 500]),
            final_url: "https://example.com/a.gif".into(),
            version: 1,
        });
        let mut state = MarkdownImagesState::new();
        state.slots.insert(0, first);
        assert_eq!(state.retained_bytes(), frame_len * 3 + 500);

        // A second slot sharing the same rendered Arc does not double count.
        let mut shared = animated_slot(1, layout, frames);
        shared.rendered = state.slots[&0].rendered.clone();
        state.slots.insert(1, shared);
        assert_eq!(state.retained_bytes(), frame_len * 3 + 500);
        let rendered = state.slots[&0].rendered.as_ref().unwrap();
        assert!(Arc::ptr_eq(&rendered.rgba, &rendered.frames[0].rgba));
        assert_eq!(rendered.bytes(), frame_len * 3);
    }

    #[test]
    fn accept_render_deactivate_eviction_and_error_reset_frame_and_due() {
        let layout = ImageLayout {
            rows: 1,
            cols: 2,
            width_px: 16,
            height_px: 16,
        };
        let geometry = MarkdownGeometry {
            content_start: 1,
            content_cols: 80,
            content_rows: 23,
            cell_width: 8,
            cell_height: 16,
        };
        let frames = vec![
            (color_frame(16, 16, [255, 0, 0, 255]), 40),
            (color_frame(16, 16, [0, 255, 0, 255]), 60),
        ];
        let mut slot = animated_slot(0, layout, frames.clone());
        slot.frame = 1;
        slot.next_frame_due = Some(Instant::now());
        let final_render = animated_rendered(animated_meta(16, 16, 2), 16, 16, frames.clone());
        slot.rendered_version = 3;
        slot.accept_rendered(final_render, Some(geometry));
        assert!(matches!(slot.status, InlineStatus::Ready));
        assert_eq!((slot.frame, slot.next_frame_due), (0, None));
        assert_eq!(slot.rendered_version, 4);

        slot.frame = 1;
        slot.next_frame_due = Some(Instant::now());
        slot.fail_render("decode failed");
        assert!(matches!(slot.status, InlineStatus::Error(_)));
        assert_eq!((slot.frame, slot.next_frame_due), (0, None));
        assert!(slot.rendered.is_none());

        // Deactivate clears frame and due.
        let mut state = MarkdownImagesState::new();
        let mut animated = animated_slot(0, layout, frames.clone());
        animated.frame = 1;
        animated.next_frame_due = Some(Instant::now());
        state.slots.insert(0, animated);
        state.deactivate();
        assert_eq!((state.slots[&0].frame, state.slots[&0].next_frame_due), (0, None));
        assert!(state.slots[&0].rendered.is_none());

        // Budget eviction clears frame and due on the evicted slot.
        let mut state = MarkdownImagesState::new();
        for id in 0..10 {
            let mut slot = ready_slot(
                id,
                &format!("i{id}"),
                layout,
            );
            slot.last_used = (id + 1) as u64;
            state.slots.insert(id, slot);
        }
        let mut animated = animated_slot(0, layout, frames);
        animated.last_used = 1;
        animated.frame = 1;
        animated.next_frame_due = Some(Instant::now());
        state.slots.insert(0, animated);
        state.usage = 10;
        assert!(state.enforce_budget());
        let evicted = &state.slots[&0];
        assert!(matches!(evicted.status, InlineStatus::Pending));
        assert_eq!((evicted.frame, evicted.next_frame_due), (0, None));
        assert!(evicted.rendered.is_none());
    }

    #[test]
    fn render_reservation_covers_animated_frame_bytes() {
        assert_eq!(RENDER_RESERVATION_BYTES, 8 * 1024 * 1024);
        assert!(RENDER_RESERVATION_BYTES >= imaging::GRAPHIC_ANIM_MAX_BYTES);
        assert_eq!(IMAGE_MEMORY_BUDGET, 32 * 1024 * 1024);
        assert_eq!(IMAGE_MEMORY_BUDGET / RENDER_RESERVATION_BYTES, 4);
    }
}
