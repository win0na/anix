//! Geometry and state for the tree's selected-file thumbnail preview panel.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;
use std::time::Instant;

use rex_block::Room;

use crate::imaging::GraphicRendered;

/// Cheap metadata stamp for the selected preview image. It changes when the
/// file is rewritten, replaced, or its mtime moves, so the thumbnail can be
/// rerendered without relying on the selection or pixel box changing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified_sec: i64,
    pub modified_nsec: i64,
    pub dev: u64,
    pub ino: u64,
}

impl FileStamp {
    /// Reads a stamp for a regular file. `std::fs::metadata` follows symlinks,
    /// but directories, FIFOs, devices, and missing files are refused so the
    /// preview can show a terminal error instead of blocking or looping.
    pub fn read(path: &str) -> Result<Self, String> {
        let meta = fs::metadata(path)
            .map_err(|e| format!("cannot read image metadata {path}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("not a regular file: {path}"));
        }
        Ok(Self {
            len: meta.len(),
            modified_sec: meta.mtime(),
            modified_nsec: meta.mtime_nsec(),
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
}

pub const MIN_COLUMNS: u16 = 16;
pub const MIN_ROWS: u16 = 12;
pub const PANE_MAX_COLS: u16 = 120;

/// Panel geometry in cells. The preview is a bottom panel between the file
/// list and the footer, spanning the full room width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Row of the horizontal separator above the caption.
    pub separator_y: u16,
    /// Row of the filename caption.
    pub caption_y: u16,
    /// First column and column count of the centered thumbnail area.
    pub thumb_x: u16,
    pub pane_cols: u16,
    /// First row and row count of the thumbnail area.
    pub thumb_y: u16,
    pub thumb_rows: u16,
}

impl Layout {
    /// Rows available to the file list between the header and separator.
    pub fn list_rows(self) -> u16 {
        self.separator_y.saturating_sub(1)
    }
}

pub fn layout(room: Room) -> Option<Layout> {
    if room.columns < MIN_COLUMNS || room.rows < MIN_ROWS {
        return None;
    }
    if room.cell_width == 0 || room.cell_height == 0 {
        return None;
    }
    let footer_y = room.rows - 1;
    let panel_height = (room.rows / 4).clamp(8, 14);
    let separator_y = footer_y.checked_sub(panel_height)?;
    let caption_y = separator_y.checked_add(1)?;
    let thumb_y = separator_y.checked_add(2)?;
    let thumb_rows = footer_y.saturating_sub(thumb_y);
    if thumb_rows < 3 {
        return None;
    }
    if separator_y.saturating_sub(1) < 2 {
        return None;
    }

    use crate::imaging::{GRAPHIC_MAX_PIXELS, GRAPHIC_MAX_SIDE};
    let cell_width = u64::from(room.cell_width);
    let cell_height = u64::from(room.cell_height);
    let max_side = u64::from(GRAPHIC_MAX_SIDE);
    let max_cols_by_side = (max_side / cell_width).max(1);
    let max_rows_by_side = (max_side / cell_height).max(1);
    let mut pane_cols = u64::from(room.columns)
        .min(u64::from(PANE_MAX_COLS))
        .min(max_cols_by_side)
        .max(1);
    let mut thumb_rows = u64::from(thumb_rows).min(max_rows_by_side).max(1);
    let pixel_limit = GRAPHIC_MAX_PIXELS as u64;
    while pane_cols > 0 && thumb_rows > 0 {
        let width_px = pane_cols * cell_width;
        let height_px = thumb_rows * cell_height;
        if width_px.saturating_mul(height_px) <= pixel_limit {
            break;
        }
        if pane_cols == 1 && thumb_rows == 1 {
            break;
        }
        if width_px >= height_px && pane_cols > 1 {
            pane_cols -= 1;
        } else if thumb_rows > 1 {
            thumb_rows -= 1;
        } else {
            pane_cols -= 1;
        }
    }
    let pane_cols = u16::try_from(pane_cols).ok()?.max(1).min(room.columns);
    let thumb_rows = u16::try_from(thumb_rows).ok()?.max(1);
    let thumb_x = (room.columns - pane_cols) / 2;
    Some(Layout {
        separator_y,
        caption_y,
        thumb_x,
        pane_cols,
        thumb_y,
        thumb_rows,
    })
}

/// Pixel box requested for the thumbnail area from the room's cell size.
pub fn pixel_box(layout: Layout, room: Room) -> (u32, u32) {
    (
        u32::from(layout.pane_cols).saturating_mul(u32::from(room.cell_width)),
        u32::from(layout.thumb_rows).saturating_mul(u32::from(room.cell_height)),
    )
}

/// Why a pixel box cannot be rendered, matching the imaging worker caps.
pub fn box_error(width: u32, height: u32) -> Option<String> {
    use crate::imaging::{GRAPHIC_MAX_PIXELS, GRAPHIC_MAX_SIDE};
    if width == 0 || height == 0 {
        return Some("thumbnail box has no pixels".into());
    }
    if width > GRAPHIC_MAX_SIDE || height > GRAPHIC_MAX_SIDE {
        return Some(format!(
            "thumbnail box {width}x{height} exceeds {GRAPHIC_MAX_SIDE} px"
        ));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > GRAPHIC_MAX_PIXELS {
        return Some(format!(
            "thumbnail box {width}x{height} exceeds {GRAPHIC_MAX_PIXELS} pixels"
        ));
    }
    None
}

#[derive(Clone, Debug)]
pub enum ThumbnailStatus {
    Loading,
    Ready(Arc<GraphicRendered>),
    Error(String),
}

/// The selected image being previewed and the latest render request state.
/// `width`/`height` are the current target pixel box; `status` may still hold
/// the last Ready/Error result when a new box request is waiting for a retry.
/// `stamp` is `None` when the file metadata could not be read; that is a
/// terminal error until an explicit refresh, a box/selection change, or the
/// file becomes readable again.
#[derive(Debug)]
pub struct ThumbnailState {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub stamp: Option<FileStamp>,
    pub generation: u64,
    pub seq: Option<u64>,
    pub status: ThumbnailStatus,
    pub retry_due: Option<Instant>,
}

impl ThumbnailState {
    /// Whether this state already tracks exactly this path, pixel box, and
    /// file stamp. Matching ready or error states are not resubmitted.
    pub fn matches(
        &self,
        path: &str,
        width: u32,
        height: u32,
        stamp: Option<FileStamp>,
    ) -> bool {
        self.path == path
            && self.width == width
            && self.height == height
            && self.stamp == stamp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(columns: u16, rows: u16) -> Room {
        Room {
            columns,
            rows,
            cell_width: 8,
            cell_height: 16,
        }
    }

    #[test]
    fn layout_is_hidden_below_the_bottom_panel_thresholds() {
        assert!(layout(room(15, 30)).is_none());
        assert!(layout(room(16, 11)).is_none());
        assert!(layout(Room {
            columns: 16,
            rows: 12,
            cell_width: 0,
            cell_height: 16,
        })
        .is_none());
        assert!(layout(Room {
            columns: 16,
            rows: 12,
            cell_width: 8,
            cell_height: 0,
        })
        .is_none());
    }

    #[test]
    fn layout_places_a_bottom_panel_below_the_full_width_list() {
        // Minimum supported room: 16x12.
        let min = layout(room(16, 12)).unwrap();
        assert_eq!(min.separator_y, 3);
        assert_eq!(min.caption_y, 4);
        assert_eq!(min.thumb_y, 5);
        assert_eq!(min.thumb_rows, 6);
        assert_eq!(min.pane_cols, 16);
        assert_eq!(min.thumb_x, 0);
        assert_eq!(min.list_rows(), 2);
        assert_eq!(pixel_box(min, room(16, 12)), (128, 96));

        // Default narrow tree pane (about 20% of a 180-col terminal): 36 cols.
        let narrow_room = room(36, 40);
        let narrow = layout(narrow_room).unwrap();
        assert_eq!(narrow.separator_y, 29);
        assert_eq!(narrow.caption_y, 30);
        assert_eq!(narrow.thumb_y, 31);
        assert_eq!(narrow.thumb_rows, 8);
        assert_eq!(narrow.pane_cols, 36);
        assert_eq!(narrow.thumb_x, 0);
        assert_eq!(narrow.list_rows(), 28);
        assert_eq!(pixel_box(narrow, narrow_room), (288, 128));

        // Wide room: panel still spans the bottom, capped at 120 columns.
        let wide_room = room(120, 30);
        let wide = layout(wide_room).unwrap();
        assert_eq!(wide.separator_y, 21);
        assert_eq!(wide.caption_y, 22);
        assert_eq!(wide.thumb_y, 23);
        assert_eq!(wide.thumb_rows, 6);
        assert_eq!(wide.pane_cols, 120);
        assert_eq!(wide.thumb_x, 0);
        assert_eq!(pixel_box(wide, wide_room), (960, 96));

        let very_wide = layout(room(300, 40)).unwrap();
        assert_eq!(very_wide.pane_cols, PANE_MAX_COLS);
        assert_eq!(very_wide.thumb_x, 90);
        assert_eq!(very_wide.separator_y, 29);
        assert_eq!(very_wide.thumb_rows, 8);
    }

    #[test]
    fn huge_terminals_clamp_the_thumbnail_box_to_graphic_limits() {
        use crate::imaging::{GRAPHIC_MAX_PIXELS, GRAPHIC_MAX_SIDE};
        // Large cells multiply the cell box past the pixel caps.
        let big_room = Room {
            columns: 500,
            rows: 60,
            cell_width: 32,
            cell_height: 128,
        };
        let big = layout(big_room).unwrap();
        let (width, height) = pixel_box(big, big_room);
        assert!(width > 0 && height > 0);
        assert!(width <= GRAPHIC_MAX_SIDE, "{width}");
        assert!(height <= GRAPHIC_MAX_SIDE, "{height}");
        assert!(
            u64::from(width) * u64::from(height) <= u64::from(GRAPHIC_MAX_PIXELS),
            "{width}x{height}"
        );
        assert_eq!(big.thumb_x, (500 - big.pane_cols) / 2);
        assert!(box_error(width, height).is_none());
    }

    #[test]
    fn box_errors_follow_imaging_limits() {
        assert!(box_error(320, 432).is_none());
        assert!(box_error(0, 10).is_some());
        assert!(box_error(10, 0).is_some());
        assert!(box_error(2049, 10).is_some());
        assert!(box_error(1000, 1001).is_some());
    }

    fn temp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "rex-tree-preview-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ))
    }

    #[test]
    fn file_stamp_reads_regular_files_and_detects_changes() {
        let dir = temp_path("stamp");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("image.png");
        fs::write(&path, b"first").unwrap();
        let first = FileStamp::read(path.to_str().unwrap()).unwrap();
        assert_eq!(FileStamp::read(path.to_str().unwrap()).unwrap(), first);
        assert_eq!(first.len, b"first".len() as u64);

        fs::write(&path, b"second-longer").unwrap();
        let second = FileStamp::read(path.to_str().unwrap()).unwrap();
        assert_ne!(second, first);
        assert_eq!(second.len, b"second-longer".len() as u64);

        // An mtime-only change still invalidates the stamp.
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
            .unwrap();
        let third = FileStamp::read(path.to_str().unwrap()).unwrap();
        assert_ne!(third, second);
        assert_eq!(third.len, second.len);
        assert_eq!(third.ino, second.ino);
        assert_ne!(third.modified_sec, second.modified_sec);

        assert!(FileStamp::read(dir.join("missing.png").to_str().unwrap()).is_err());
        assert!(FileStamp::read(dir.to_str().unwrap()).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn thumbnail_state_matches_path_box_and_stamp() {
        let stamp = FileStamp {
            len: 3,
            modified_sec: 10,
            modified_nsec: 20,
            dev: 1,
            ino: 2,
        };
        let state = ThumbnailState {
            path: "/a.png".into(),
            width: 10,
            height: 20,
            stamp: Some(stamp),
            generation: 1,
            seq: None,
            status: ThumbnailStatus::Loading,
            retry_due: None,
        };
        assert!(state.matches("/a.png", 10, 20, Some(stamp)));
        assert!(!state.matches("/b.png", 10, 20, Some(stamp)));
        assert!(!state.matches("/a.png", 11, 20, Some(stamp)));
        assert!(!state.matches("/a.png", 10, 21, Some(stamp)));
        assert!(!state.matches("/a.png", 10, 20, Some(FileStamp { len: 4, ..stamp })));
        assert!(!state.matches("/a.png", 10, 20, None));

        let unavailable = ThumbnailState {
            stamp: None,
            ..state
        };
        assert!(unavailable.matches("/a.png", 10, 20, None));
        assert!(!unavailable.matches("/a.png", 10, 20, Some(stamp)));
    }
}
