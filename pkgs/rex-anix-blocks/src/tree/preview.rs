//! Geometry and state for the tree's selected-file thumbnail preview pane.

use std::sync::Arc;
use std::time::Instant;

use rex_block::Room;

use crate::imaging::GraphicRendered;

pub const MIN_COLUMNS: u16 = 100;
pub const MIN_ROWS: u16 = 12;
pub const PANE_MIN_COLS: u16 = 24;
pub const PANE_MAX_COLS: u16 = 40;

/// Pane geometry in cells for a wide enough room, or `None` when the room is
/// too narrow, too short, or has no cell size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Columns available to the tree on the left.
    pub left_width: u16,
    /// Column of the vertical separator.
    pub separator_x: u16,
    /// First column of the preview pane.
    pub pane_x: u16,
    pub pane_cols: u16,
    /// Row of the filename caption.
    pub caption_y: u16,
    /// First row and row count of the thumbnail area.
    pub thumb_y: u16,
    pub thumb_rows: u16,
}

pub fn layout(room: Room) -> Option<Layout> {
    if room.columns < MIN_COLUMNS || room.rows < MIN_ROWS {
        return None;
    }
    if room.cell_width == 0 || room.cell_height == 0 {
        return None;
    }
    let pane_cols = (room.columns / 3).clamp(PANE_MIN_COLS, PANE_MAX_COLS);
    if pane_cols >= room.columns {
        return None;
    }
    let separator_x = room.columns - pane_cols - 1;
    if separator_x == 0 {
        return None;
    }
    let thumb_rows = room.rows.saturating_sub(3);
    if thumb_rows == 0 {
        return None;
    }
    Some(Layout {
        left_width: separator_x,
        separator_x,
        pane_x: separator_x + 1,
        pane_cols,
        caption_y: 1,
        thumb_y: 2,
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
#[derive(Debug)]
pub struct ThumbnailState {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub generation: u64,
    pub seq: Option<u64>,
    pub status: ThumbnailStatus,
    pub retry_due: Option<Instant>,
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
    fn layout_is_hidden_below_the_wide_room_thresholds() {
        assert!(layout(room(99, 30)).is_none());
        assert!(layout(room(120, 11)).is_none());
        assert!(layout(Room {
            columns: 120,
            rows: 30,
            cell_width: 0,
            cell_height: 16,
        })
        .is_none());
        assert!(layout(Room {
            columns: 120,
            rows: 30,
            cell_width: 8,
            cell_height: 0,
        })
        .is_none());
    }

    #[test]
    fn layout_splits_wide_rooms_into_tree_separator_and_pane() {
        let wide = layout(room(120, 30)).unwrap();
        assert_eq!(wide.left_width, 79);
        assert_eq!(wide.separator_x, 79);
        assert_eq!(wide.pane_x, 80);
        assert_eq!(wide.pane_cols, 40);
        assert_eq!(wide.caption_y, 1);
        assert_eq!(wide.thumb_y, 2);
        assert_eq!(wide.thumb_rows, 27);
        assert_eq!(pixel_box(wide, room(120, 30)), (320, 432));

        let min = layout(room(100, 12)).unwrap();
        assert_eq!(min.pane_cols, 33);
        assert_eq!(min.separator_x, 66);
        assert_eq!(min.pane_x, 67);
        assert_eq!(min.left_width, 66);
        assert_eq!(min.thumb_rows, 9);

        let wider = layout(room(110, 28)).unwrap();
        assert_eq!(wider.pane_cols, 36);
        assert_eq!(wider.pane_x, 74);
        assert_eq!(wider.thumb_rows, 25);
        assert_eq!(pixel_box(wider, room(110, 28)), (288, 400));

        let clamped = layout(room(300, 40)).unwrap();
        assert_eq!(clamped.pane_cols, PANE_MAX_COLS);
        assert_eq!(clamped.pane_x, 260);
        assert_eq!(clamped.thumb_rows, 37);
        assert_eq!(clamped.left_width + 1 + clamped.pane_cols as u16, 300);
    }

    #[test]
    fn box_errors_follow_imaging_limits() {
        assert!(box_error(320, 432).is_none());
        assert!(box_error(0, 10).is_some());
        assert!(box_error(10, 0).is_some());
        assert!(box_error(2049, 10).is_some());
        assert!(box_error(1000, 1001).is_some());
    }
}
