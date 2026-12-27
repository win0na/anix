//! com.winona.anix.tree: a file tree with git status that opens files in the
//! viewer and hands diffs to ttt.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::layout::Rect;
use rex_block::ratatui::style::{Color, Modifier, Style};
use rex_block::ratatui::text::Span;
use rex_block::{
    Block, Click, Cx, Error, Event, GraphicImage, Graphics, Method, Mouse, Placement, Room, Spec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::git::{self, HandoffPatch, StatusKind, StatusReport};
use crate::handoff::{self, HandoffOutcome};
use crate::icons;
use crate::imaging;
use crate::jobs::Jobs;
use crate::tree::filter::{
    effective_visible_pos, finder_hits, normalized_selection, rel_path, visible_indices,
};
use crate::tree::panel::{ViewerRequest, close_preview_worker, open_viewer_worker};
use crate::viewer::image_tab;
use crate::{jobs, layout, log, opener, proc};

mod filter;
mod fuzzy;
pub(crate) mod panel;
mod preview;

pub const CREATOR: &str = "com.winona.anix.tree";
#[allow(dead_code)]
pub const VIEWER_FLAVOR: &str = "com.winona.anix.viewer.default";

const MAX_TREE_ENTRIES: usize = 4096;
const MAX_TREE_BYTES: usize = 1 << 20;
const MAX_TREE_DEPTH: usize = 64;
const HIDDEN_NAMES: [&str; 2] = [".git", ".DS_Store"];

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeOptions {
    #[serde(default)]
    pub root: Option<String>,
    /// Accepted for compatibility with saved options and ignored. The runtime
    /// directory comes from the session and window at handoff time.
    #[serde(default)]
    #[allow(dead_code)]
    pub runtime_dir: Option<String>,
    /// Show file type icons; environment variables can also disable them.
    #[serde(default = "default_true")]
    pub icons: bool,
    /// Show a thumbnail preview pane for the selected image; the
    /// `REX_ANIX_THUMBNAILS` environment variable can also disable it.
    #[serde(default = "default_true")]
    pub thumbnails: bool,
}

impl Default for TreeOptions {
    fn default() -> Self {
        Self {
            root: None,
            runtime_dir: None,
            icons: true,
            thumbnails: true,
        }
    }
}

fn disabled_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Pure option and environment parser for the thumbnail preview pane. The
/// option `false` disables it; an environment value of `0`, `false`, `no` or
/// `off` (trimmed, case-insensitive) disables it; anything else, including an
/// invalid value, leaves it enabled.
pub fn thumbnails_enabled_with(option: bool, env_get: impl Fn(&str) -> Option<String>) -> bool {
    if !option {
        return false;
    }
    !env_get("REX_ANIX_THUMBNAILS").is_some_and(|value| disabled_value(&value))
}

fn thumbnails_enabled(option: bool) -> bool {
    thumbnails_enabled_with(option, |name| env::var(name).ok())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TreeState {
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub selection: Option<String>,
    #[serde(default)]
    pub expanded: BTreeSet<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TreeRow {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub depth: usize,
    pub expanded: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted: bool,
}

#[derive(Default)]
struct Budget {
    entries: usize,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    truncated: bool,
    errors: Vec<String>,
}

impl Budget {
    fn record(&mut self, message: String) {
        if self.errors.len() < 20 {
            self.errors.push(message);
        }
    }
}

struct WalkEntry {
    name: String,
    path: String,
    is_dir: bool,
    is_symlink: bool,
    deleted: bool,
}

#[allow(dead_code)]
pub fn scan_tree(root: &str, expanded: &BTreeSet<String>) -> Result<Value, String> {
    scan_tree_with(root, expanded, MAX_TREE_ENTRIES, MAX_TREE_BYTES)
}

/// Like [`scan_tree`], also showing deleted-but-uncommitted files from git
/// status (and virtual directories leading to them).
pub fn scan_tree_deleted(
    root: &str,
    expanded: &BTreeSet<String>,
    deleted: &[String],
) -> Result<Value, String> {
    scan_tree_full(root, expanded, deleted, MAX_TREE_ENTRIES, MAX_TREE_BYTES)
}

#[allow(dead_code)]
fn scan_tree_with(
    root: &str,
    expanded: &BTreeSet<String>,
    max_entries: usize,
    max_bytes: usize,
) -> Result<Value, String> {
    scan_tree_full(root, expanded, &[], max_entries, max_bytes)
}

fn scan_tree_full(
    root: &str,
    expanded: &BTreeSet<String>,
    deleted: &[String],
    max_entries: usize,
    max_bytes: usize,
) -> Result<Value, String> {
    let root_path = Path::new(root);
    let meta = fs::metadata(root_path).map_err(|e| format!("{}: {e}", root_path.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", root_path.display()));
    }
    let mut rows = Vec::new();
    let mut budget = Budget {
        max_entries,
        max_bytes,
        ..Budget::default()
    };
    walk(
        root_path,
        "",
        0,
        expanded,
        deleted,
        &mut rows,
        &mut budget,
        true,
    )?;
    Ok(json!({
        "root": root,
        "rows": rows,
        "truncated": budget.truncated,
        "errors": budget.errors,
    }))
}

fn has_deleted_under(deleted: &[String], rel_dir: &str) -> bool {
    if rel_dir.is_empty() {
        return !deleted.is_empty();
    }
    deleted.iter().any(|rel| {
        rel.strip_prefix(rel_dir)
            .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn walk(
    dir: &Path,
    rel_dir: &str,
    depth: usize,
    expanded: &BTreeSet<String>,
    deleted: &[String],
    rows: &mut Vec<TreeRow>,
    budget: &mut Budget,
    root: bool,
) -> Result<(), String> {
    if depth > MAX_TREE_DEPTH {
        budget.truncated = true;
        return Ok(());
    }
    let mut entries: Vec<WalkEntry> = Vec::new();
    match fs::read_dir(dir) {
        Ok(read) => {
            for entry in read {
                match entry {
                    Ok(entry) => {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if HIDDEN_NAMES.contains(&name.as_str()) {
                            continue;
                        }
                        let path = entry.path().to_string_lossy().into_owned();
                        let file_type = match entry.file_type() {
                            Ok(file_type) => file_type,
                            Err(e) => {
                                budget.record(format!("{path}: {e}"));
                                continue;
                            }
                        };
                        entries.push(WalkEntry {
                            name,
                            path,
                            is_dir: file_type.is_dir(),
                            is_symlink: file_type.is_symlink(),
                            deleted: false,
                        });
                    }
                    Err(e) => budget.record(format!("{}: {e}", dir.display())),
                }
            }
        }
        Err(e) if root => return Err(format!("{}: {e}", dir.display())),
        Err(e) => {
            // A missing directory can still exist only as a path to deleted
            // tracked files.
            if has_deleted_under(deleted, rel_dir) {
                // No error is recorded for a virtual directory.
            } else {
                budget.record(format!("{}: {e}", dir.display()));
                return Ok(());
            }
        }
    }

    let prefix = if rel_dir.is_empty() {
        String::new()
    } else {
        format!("{rel_dir}/")
    };
    let mut virtual_names: BTreeSet<String> = BTreeSet::new();
    for rel in deleted {
        let Some(rest) = rel.strip_prefix(&prefix) else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        let mut parts = rest.splitn(2, '/');
        let Some(first) = parts.next() else {
            continue;
        };
        let is_virtual_dir = parts.next().is_some();
        if entries.iter().any(|entry| entry.name == first) {
            continue;
        }
        if !virtual_names.insert(first.to_owned()) {
            continue;
        }
        entries.push(WalkEntry {
            name: first.to_owned(),
            path: dir.join(first).to_string_lossy().into_owned(),
            is_dir: is_virtual_dir,
            is_symlink: false,
            deleted: !is_virtual_dir,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| rex_block::files::compare(&a.name, &b.name))
    });

    for entry in entries {
        if budget.entries >= budget.max_entries || budget.bytes >= budget.max_bytes {
            budget.truncated = true;
            return Ok(());
        }
        let size = entry.name.len().saturating_add(entry.path.len());
        if budget.bytes.saturating_add(size) > budget.max_bytes {
            budget.truncated = true;
            return Ok(());
        }
        let kind = if entry.is_dir {
            "directory"
        } else if entry.is_symlink {
            "symlink"
        } else {
            "file"
        };
        let is_expanded = entry.is_dir && expanded.contains(&entry.path);
        budget.entries += 1;
        budget.bytes = budget.bytes.saturating_add(size);
        rows.push(TreeRow {
            path: entry.path.clone(),
            name: entry.name.clone(),
            kind: kind.into(),
            depth,
            expanded: is_expanded,
            deleted: entry.deleted,
        });
        if is_expanded {
            let child_rel = if rel_dir.is_empty() {
                entry.name.clone()
            } else {
                format!("{rel_dir}/{}", entry.name)
            };
            walk(
                Path::new(&entry.path),
                &child_rel,
                depth + 1,
                expanded,
                deleted,
                rows,
                budget,
                false,
            )?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default)]
struct Finder {
    query: String,
    selected: usize,
}

pub struct Tree {
    id: String,
    session_id: String,
    root: String,
    selection: Option<String>,
    expanded: BTreeSet<String>,
    rows: Vec<TreeRow>,
    truncated: bool,
    loading: bool,
    scan_error: Option<String>,
    scan_wanted: u64,
    scan_expanded: BTreeSet<String>,
    scan_deleted: Vec<String>,
    status: StatusReport,
    status_loading: bool,
    status_wanted: u64,
    show_ignored: bool,
    changes_only: bool,
    branch_mode: bool,
    changes_before_branch: bool,
    icons_enabled: bool,
    thumbnails_enabled: bool,
    message: Option<String>,
    finder: Option<Finder>,
    latest_generation: Arc<AtomicU64>,
    open_wanted: u64,
    diff_wanted: u64,
    jobs: Jobs,
    imaging_epoch: u64,
    image_jobs: imaging::Jobs,
    next_image_generation: u64,
    thumbnail: Option<preview::ThumbnailState>,
    room: Option<Room>,
    shown: bool,
    closed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ListGeometry {
    list_top: u16,
    list_height: usize,
    footer_y: Option<u16>,
}

fn list_offset(selected: usize, list_height: usize) -> usize {
    if list_height > 0 && selected >= list_height {
        selected + 1 - list_height
    } else {
        0
    }
}

impl Tree {
    fn next_generation(&mut self) -> u64 {
        self.latest_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn preview_target(&self, room: Option<Room>) -> Option<(TreeRow, preview::Layout)> {
        if !self.thumbnails_enabled || self.finder.is_some() {
            return None;
        }
        let room = room?;
        let layout = preview::layout(room)?;
        let row = self.current_row()?;
        if row.kind != "file" || row.deleted || !image_tab::is_image_path(&row.path) {
            return None;
        }
        Some((row.clone(), layout))
    }

    fn list_geometry(&self, room: Room) -> ListGeometry {
        if let Some((_, layout)) = self.preview_target(Some(room)) {
            ListGeometry {
                list_top: 1,
                list_height: layout.separator_y.saturating_sub(1) as usize,
                footer_y: Some(room.rows.saturating_sub(1)),
            }
        } else if room.rows >= 3 {
            ListGeometry {
                list_top: 1,
                list_height: (room.rows - 2) as usize,
                footer_y: Some(room.rows - 1),
            }
        } else if room.rows == 2 {
            ListGeometry {
                list_top: 1,
                list_height: 1,
                footer_y: None,
            }
        } else {
            ListGeometry {
                list_top: 1,
                list_height: 0,
                footer_y: None,
            }
        }
    }

    fn click_list_row(&mut self, row: u16, room: Room, cx: &mut Cx<'_>) {
        let geometry = self.list_geometry(room);
        if row < geometry.list_top {
            return;
        }
        let line = (row - geometry.list_top) as usize;
        if line >= geometry.list_height {
            return;
        }
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        let selected =
            effective_visible_pos(&self.rows, &visible, self.selection.as_deref()).unwrap_or(0);
        let offset = list_offset(selected, geometry.list_height);
        let natural = offset + line;
        let Some(&row_index) = visible.get(natural) else {
            return;
        };
        let Some(clicked) = self.rows.get(row_index) else {
            return;
        };
        let clicked_path = clicked.path.clone();
        if self.selection.as_deref() == Some(clicked_path.as_str()) {
            self.activate_selected(cx);
        } else {
            self.select_visible_index(natural, cx);
        }
    }

    fn click_finder_row(&mut self, row: u16, room: Room, cx: &mut Cx<'_>) {
        if room.rows < 4 {
            return;
        }
        let footer_y = room.rows - 1;
        let results_top = 2u16;
        if row < results_top || row >= footer_y {
            return;
        }
        let results_height = (footer_y - results_top) as usize;
        let hits = self.finder_hits();
        if hits.is_empty() {
            return;
        }
        let Some(finder) = self.finder.as_ref() else {
            return;
        };
        let selected = finder.selected.min(hits.len() - 1);
        let offset = list_offset(selected, results_height);
        let natural = offset + (row - results_top) as usize;
        if natural >= hits.len() {
            return;
        }
        if let Some(finder) = self.finder.as_mut() {
            finder.selected = natural.min(hits.len() - 1);
        }
        self.choose_finder(cx);
    }

    fn wheel_finder_selection(&mut self, delta: isize, cx: &mut Cx<'_>) {
        let count = self.finder_hits().len();
        let Some(finder) = self.finder.as_mut() else {
            return;
        };
        let selected = if count == 0 {
            0
        } else {
            (finder.selected as isize + delta).clamp(0, count as isize - 1) as usize
        };
        finder.selected = selected;
        cx.redraw();
    }

    fn handle_mouse(&mut self, mouse: Mouse, cx: &mut Cx<'_>) {
        let Some(room) = self.room else {
            return;
        };
        if mouse.column >= room.columns || mouse.row >= room.rows {
            return;
        }
        match mouse.what {
            Click::Left => {
                if self.finder.is_some() {
                    self.click_finder_row(mouse.row, room, cx);
                } else {
                    self.click_list_row(mouse.row, room, cx);
                }
            }
            Click::WheelUp => {
                if self.finder.is_some() {
                    self.wheel_finder_selection(-3, cx);
                } else {
                    self.move_selection(-3, cx);
                }
            }
            Click::WheelDown => {
                if self.finder.is_some() {
                    self.wheel_finder_selection(3, cx);
                } else {
                    self.move_selection(3, cx);
                }
            }
            Click::Right | Click::Middle | Click::Release | Click::Move => {}
        }
    }

    /// Keeps the thumbnail state aimed at the selected image, its pixel box,
    /// and its file stamp, and clears it when the preview should be hidden.
    ///
    /// A thumbnail refreshes when the path, pixel box, or file stamp changes,
    /// or after an explicit user refresh (`r`/`refresh`). Errors stay terminal
    /// for the same path/box/stamp so a broken file does not loop; they retry
    /// after a refresh, a file change, or a selection/box change. Ordinary
    /// redraws, resizes, and rescans with unchanged inputs keep a ready
    /// thumbnail without resubmitting it.
    fn sync_thumbnail(&mut self, cx: &mut Cx<'_>) {
        let Some((row, layout)) = self.preview_target(self.room) else {
            if self.thumbnail.take().is_some() {
                cx.redraw();
            }
            return;
        };
        if !self.shown || self.closed {
            return;
        }
        let room = self.room.expect("preview target needs a room");
        let (width, height) = preview::pixel_box(layout, room);
        let error = preview::box_error(width, height);
        let stamp_result = preview::FileStamp::read(&row.path);
        let current_stamp = stamp_result.as_ref().ok().copied();
        let matches = self
            .thumbnail
            .as_ref()
            .is_some_and(|state| state.matches(&row.path, width, height, current_stamp));
        if !matches {
            let previous = self.thumbnail.take();
            let status = match (previous, &error, &stamp_result) {
                (_, Some(message), _) => preview::ThumbnailStatus::Error(message.clone()),
                (_, None, Err(message)) => preview::ThumbnailStatus::Error(message.clone()),
                (Some(old), None, Ok(_)) if old.path == row.path => old.status,
                (_, None, Ok(_)) => preview::ThumbnailStatus::Loading,
            };
            self.thumbnail = Some(preview::ThumbnailState {
                path: row.path.clone(),
                width,
                height,
                stamp: current_stamp,
                generation: 0,
                seq: None,
                status,
                retry_due: None,
            });
            cx.redraw();
            if error.is_none() && stamp_result.is_ok() {
                self.submit_thumbnail(cx, &row.path, width, height);
            }
            return;
        }
        if error.is_some() || stamp_result.is_err() {
            return;
        }
        let now = Instant::now();
        enum Action {
            Idle,
            Wait(Instant),
            Submit,
        }
        let action = {
            let Some(state) = self.thumbnail.as_ref() else {
                return;
            };
            match &state.status {
                preview::ThumbnailStatus::Loading if state.seq.is_some() => Action::Idle,
                _ => match state.retry_due {
                    Some(due) if due > now => Action::Wait(due),
                    Some(_) => Action::Submit,
                    None if matches!(state.status, preview::ThumbnailStatus::Loading) => {
                        Action::Submit
                    }
                    None => Action::Idle,
                },
            }
        };
        match action {
            Action::Idle => {}
            Action::Wait(due) => cx.wake_in(due.saturating_duration_since(now)),
            Action::Submit => {
                if let Some(state) = self.thumbnail.as_mut() {
                    state.retry_due = None;
                }
                self.submit_thumbnail(cx, &row.path, width, height);
            }
        }
    }

    /// Drops the current thumbnail state so the next sync resubmits it, even
    /// for the same path, pixel box, and file stamp. Only explicit user
    /// refresh uses this; ordinary rescans and redraws keep ready thumbnails
    /// and terminal errors unchanged.
    fn invalidate_thumbnail(&mut self) {
        self.thumbnail = None;
    }

    fn submit_thumbnail(&mut self, cx: &mut Cx<'_>, path: &str, width: u32, height: u32) {
        let generation = match self.next_image_generation.wrapping_add(1) {
            0 => 1,
            next => next,
        };
        self.next_image_generation = generation;
        let source = imaging::GraphicSource::Local(path.to_owned());
        let seq = self
            .image_jobs
            .render_graphic(cx, 0, generation, &source, width, height);
        let now = Instant::now();
        if let Some(state) = self.thumbnail.as_mut() {
            state.generation = generation;
            match seq {
                Some(seq) => {
                    state.seq = Some(seq);
                    state.status = preview::ThumbnailStatus::Loading;
                    state.retry_due = None;
                }
                None => {
                    state.seq = None;
                    state.retry_due = Some(now + imaging::POLL);
                }
            }
        }
        match seq {
            Some(_) => cx.redraw(),
            None => cx.wake_in(imaging::POLL),
        }
    }

    /// Applies one graphic outcome; returns whether the preview changed.
    fn apply_thumbnail_outcome(&mut self, outcome: imaging::GraphicOutcome) -> bool {
        if outcome.epoch != self.imaging_epoch || outcome.stream != 0 {
            return false;
        }
        let Some(state) = self.thumbnail.as_mut() else {
            return false;
        };
        if state.generation != outcome.generation || state.seq != Some(outcome.seq) {
            return false;
        }
        state.seq = None;
        match outcome.result {
            Ok(rendered) => {
                let expected = (state.width as usize)
                    .checked_mul(state.height as usize)
                    .and_then(|pixels| pixels.checked_mul(4));
                if rendered.width != state.width
                    || rendered.height != state.height
                    || expected != Some(rendered.rgba.len())
                {
                    state.status = preview::ThumbnailStatus::Error(
                        "thumbnail size does not match the preview pane".into(),
                    );
                } else {
                    state.status = preview::ThumbnailStatus::Ready(rendered);
                }
                state.retry_due = None;
                true
            }
            Err(error) if error == "superseded" => {
                state.retry_due = Some(Instant::now() + imaging::POLL);
                false
            }
            Err(error) => {
                state.status = preview::ThumbnailStatus::Error(error);
                state.retry_due = None;
                true
            }
        }
    }

    fn schedule_thumbnail_wake(&self, cx: &mut Cx<'_>) {
        if !self.shown || self.closed {
            return;
        }
        let Some(due) = self
            .thumbnail
            .as_ref()
            .and_then(|state| state.retry_due)
        else {
            return;
        };
        let wait = due.saturating_duration_since(Instant::now());
        let wait = if self.image_jobs.pending() > 0 {
            wait.min(imaging::POLL)
        } else {
            wait
        };
        cx.wake_in(wait);
    }

    fn rel(&self, path: &str) -> String {
        rel_path(&self.root, path)
    }

    fn visible_indices(&self) -> Vec<usize> {
        visible_indices(
            &self.rows,
            &self.root,
            &self.status,
            self.changes_only,
            self.show_ignored,
        )
    }

    fn current_row(&self) -> Option<&TreeRow> {
        let visible = self.visible_indices();
        let position = effective_visible_pos(&self.rows, &visible, self.selection.as_deref())?;
        visible
            .get(position)
            .and_then(|&index| self.rows.get(index))
    }

    fn selection_payload(&self) -> Value {
        let visible = self.visible_indices();
        match effective_visible_pos(&self.rows, &visible, self.selection.as_deref())
            .and_then(|position| visible.get(position).map(|&index| (position, index)))
            .and_then(|(position, index)| self.rows.get(index).map(|row| (position, row)))
        {
            Some((position, row)) => {
                let rel = self.rel(&row.path);
                let is_dir = row.kind == "directory";
                let (kind, code) = self.status.lookup(&rel, is_dir);
                let mut payload = json!({
                    "path": row.path,
                    "name": row.name,
                    "kind": row.kind,
                    "index": position,
                });
                if let Some(kind) = kind {
                    payload["status_kind"] = json!(kind.name());
                    payload["status"] = json!(code);
                }
                if row.deleted {
                    payload["deleted"] = json!(true);
                }
                payload
            }
            None => json!({"path": Value::Null, "name": "", "kind": "", "index": -1}),
        }
    }

    fn normalize_selection(&mut self) -> bool {
        let visible = self.visible_indices();
        let next = normalized_selection(&self.rows, &visible, self.selection.as_deref());
        if next == self.selection {
            return false;
        }
        self.selection = next;
        true
    }

    fn select_visible_index(&mut self, position: usize, cx: &mut Cx<'_>) {
        let visible = self.visible_indices();
        let Some(&row_index) = visible.get(position) else {
            return;
        };
        let Some((path, name, kind)) = self
            .rows
            .get(row_index)
            .map(|row| (row.path.clone(), row.name.clone(), row.kind.clone()))
        else {
            return;
        };
        if self.selection.as_deref() == Some(path.as_str()) {
            return;
        }
        self.selection = Some(path.clone());
        cx.emit(
            "selection_changed",
            json!({
                "path": path,
                "name": name,
                "kind": kind,
                "index": position,
            }),
        );
        cx.redraw();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Cx<'_>) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        let current = effective_visible_pos(&self.rows, &visible, self.selection.as_deref())
            .unwrap_or(0) as isize;
        let last = visible.len().saturating_sub(1) as isize;
        let next = (current + delta).clamp(0, last) as usize;
        self.select_visible_index(next, cx);
    }

    fn effective_expanded(&self) -> BTreeSet<String> {
        let mut expanded = self.expanded.clone();
        if self.changes_only {
            for rel in &self.status.dirty {
                if !rel.is_empty() {
                    expanded.insert(filter::abs_path(&self.root, rel));
                }
            }
        }
        expanded
    }

    fn deleted_rel_paths(&self) -> Vec<String> {
        self.status
            .files
            .iter()
            .filter_map(|(rel, entry)| (entry.kind == StatusKind::Deleted).then_some(rel.clone()))
            .collect()
    }

    fn request_scan(&mut self, cx: &mut Cx<'_>) {
        let root = self.root.clone();
        let expanded = self.effective_expanded();
        let deleted = self.deleted_rel_paths();
        self.scan_expanded = expanded.clone();
        self.scan_deleted = deleted.clone();
        self.loading = true;
        let started = self.jobs.start(cx, "tree_scan", move || {
            scan_tree_deleted(&root, &expanded, &deleted)
        });
        match started {
            Some(seq) => self.scan_wanted = seq,
            None => {
                self.loading = false;
                self.scan_error = Some("the worker is not running".into());
            }
        }
    }

    fn maybe_rescan(&mut self, cx: &mut Cx<'_>) {
        let expanded = self.effective_expanded();
        let deleted = self.deleted_rel_paths();
        if expanded != self.scan_expanded || deleted != self.scan_deleted {
            self.request_scan(cx);
            cx.redraw();
        }
    }

    fn request_status(&mut self, cx: &mut Cx<'_>) {
        let root = self.root.clone();
        let branch_mode = self.branch_mode;
        self.status_loading = true;
        let started = self.jobs.start(cx, "tree_status", move || {
            let report = git::load_status(&root, branch_mode)?;
            Ok(json!({"root": root, "branch_mode": branch_mode, "report": report}))
        });
        match started {
            Some(seq) => self.status_wanted = seq,
            None => {
                self.status_loading = false;
                if self.message.is_none() {
                    self.message = Some("the worker is not running".into());
                }
            }
        }
    }

    fn apply_scan(&mut self, result: Result<Value, String>, cx: &mut Cx<'_>) {
        match result {
            Ok(value) => {
                if value["root"].as_str() != Some(self.root.as_str()) {
                    return;
                }
                self.loading = false;
                self.truncated = value["truncated"].as_bool().unwrap_or(false);
                self.rows = serde_json::from_value(value["rows"].clone()).unwrap_or_default();
                let errors: Vec<String> =
                    serde_json::from_value(value["errors"].clone()).unwrap_or_default();
                self.scan_error = if errors.is_empty() {
                    None
                } else {
                    Some(errors.join("; "))
                };
                self.normalize_selection();
                cx.redraw();
            }
            Err(e) => {
                self.loading = false;
                self.scan_error = Some(e.clone());
                log::line(&format!("{}: scan {}: {e}", self.id, self.root));
                cx.redraw();
            }
        }
    }

    fn apply_status(&mut self, result: Result<Value, String>, cx: &mut Cx<'_>) {
        self.status_loading = false;
        match result {
            Ok(value) => {
                if value["root"].as_str() != Some(self.root.as_str()) {
                    return;
                }
                if value["branch_mode"].as_bool() != Some(self.branch_mode) {
                    return;
                }
                let report: StatusReport = match serde_json::from_value(value["report"].clone()) {
                    Ok(report) => report,
                    Err(error) => {
                        log::line(&format!("{}: parse status: {error}", self.id));
                        return;
                    }
                };
                let previous_error = self.status.base_error.clone();
                self.status = report;
                if self.branch_mode
                    && self.status.base_error.is_some()
                    && self.status.base_error != previous_error
                    && let Some(error) = &self.status.base_error
                {
                    self.message = Some(error.clone());
                }
                self.normalize_selection();
                self.maybe_rescan(cx);
                cx.redraw();
            }
            Err(error) => {
                log::line(&format!("{}: status: {error}", self.id));
                self.message = Some(format!(
                    "status failed: {}",
                    proc::truncate_chars(&error, 120)
                ));
                cx.redraw();
            }
        }
    }

    fn start_viewer_open(
        &mut self,
        request: ViewerRequest,
        generation: u64,
        cx: &mut Cx<'_>,
    ) -> Option<u64> {
        let session_id = self.session_id.clone();
        let tree_id = self.id.clone();
        let root = self.root.clone();
        let latest = Arc::clone(&self.latest_generation);
        let started = self.jobs.start(cx, "tree_viewer_open", move || {
            open_viewer_worker(&session_id, &tree_id, &root, &request, &latest, generation)
        });
        match started {
            Some(seq) => {
                self.open_wanted = seq;
                Some(seq)
            }
            None => {
                self.message = Some("the worker is not running".into());
                cx.redraw();
                None
            }
        }
    }

    fn open_request(
        &self,
        path: Option<String>,
        name: Option<String>,
        line: Option<u32>,
        mode: &str,
        diff: bool,
        force: bool,
        focus: bool,
    ) -> ViewerRequest {
        ViewerRequest {
            path,
            name,
            line,
            mode: mode.to_owned(),
            diff,
            force,
            focus,
            diff_base: self.diff_base(),
        }
    }

    fn open_file(
        &mut self,
        path: String,
        name: String,
        mode: &str,
        diff: bool,
        focus: bool,
        cx: &mut Cx<'_>,
    ) {
        let request = self.open_request(
            Some(path),
            (!name.is_empty()).then_some(name),
            None,
            mode,
            diff,
            false,
            focus,
        );
        let generation = self.next_generation();
        self.message = None;
        self.start_viewer_open(request, generation, cx);
    }

    fn activate_file_request(&mut self, row: TreeRow) -> Option<ViewerRequest> {
        self.selection = Some(row.path.clone());
        if row.deleted {
            self.message = Some("file is deleted".into());
            return None;
        }
        self.message = None;
        Some(self.open_request(
            Some(row.path),
            Some(row.name),
            None,
            "open",
            false,
            false,
            true,
        ))
    }

    fn activate_selected(&mut self, cx: &mut Cx<'_>) {
        let Some(row) = self.current_row().cloned() else {
            return;
        };
        if row.kind == "directory" {
            self.selection = Some(row.path.clone());
            if !self.expanded.remove(&row.path) {
                self.expanded.insert(row.path.clone());
            }
            self.request_scan(cx);
            cx.redraw();
        } else {
            let Some(request) = self.activate_file_request(row) else {
                cx.redraw();
                return;
            };
            let generation = self.next_generation();
            self.start_viewer_open(request, generation, cx);
        }
    }

    fn preview_selected(&mut self, cx: &mut Cx<'_>) {
        let Some(row) = self.current_row().cloned() else {
            self.message = Some("select a file to preview".into());
            cx.redraw();
            return;
        };
        if row.kind == "directory" {
            self.message = Some("select a file to preview".into());
            cx.redraw();
            return;
        }
        if row.deleted {
            self.message = Some("file is deleted".into());
            cx.redraw();
            return;
        }
        self.selection = Some(row.path.clone());
        let request = ViewerRequest::preview(row.path, Some(row.name), self.diff_base());
        let generation = self.next_generation();
        self.message = None;
        self.start_viewer_open(request, generation, cx);
    }

    fn edit_selected(&mut self, cx: &mut Cx<'_>) {
        let Some(row) = self.current_row().cloned() else {
            self.message = Some("select a file to edit".into());
            cx.redraw();
            return;
        };
        if row.kind == "directory" || row.deleted {
            self.message = Some(if row.deleted {
                "file is deleted".into()
            } else {
                "select a file to edit".into()
            });
            cx.redraw();
            return;
        }
        let item = layout::OpenItem {
            kind: "file".into(),
            path: row.path.clone(),
            name: row.name.clone(),
            mime: None,
            line: None,
            force: false,
        };
        let session_id = self.session_id.clone();
        let tree_id = self.id.clone();
        self.message = None;
        let started = self.jobs.start(cx, "tree_open_items", move || {
            opener::open_from_tree(&session_id, &tree_id, &item)
        });
        if started.is_none() {
            self.message = Some("the worker is not running".into());
            cx.redraw();
        }
    }

    fn start_close_preview(&mut self, cx: &mut Cx<'_>) -> bool {
        let session_id = self.session_id.clone();
        let tree_id = self.id.clone();
        let generation = self.next_generation();
        let latest = Arc::clone(&self.latest_generation);
        self.message = None;
        let started = self.jobs.start(cx, "tree_close_preview", move || {
            close_preview_worker(&session_id, &tree_id, &latest, generation)
        });
        if started.is_none() {
            self.message = Some("the worker is not running".into());
        }
        cx.redraw();
        started.is_some()
    }

    fn diff_base(&self) -> Option<String> {
        if !self.branch_mode {
            return None;
        }
        self.status
            .merge_base
            .clone()
            .or_else(|| self.status.base.clone())
    }

    fn row_has_changes(&self, rel: &str, deleted: bool) -> bool {
        deleted
            || matches!(
                self.status.lookup(rel, false).0,
                Some(kind) if kind != StatusKind::Ignored
            )
    }

    fn viewer_diff_request(path: String, name: String, diff_base: Option<String>) -> ViewerRequest {
        ViewerRequest {
            path: Some(path),
            name: Some(name),
            line: None,
            mode: "open".into(),
            diff: true,
            force: false,
            focus: true,
            diff_base,
        }
    }

    fn diff_selected(&mut self, cx: &mut Cx<'_>) {
        let Some(row) = self.current_row().cloned() else {
            self.message = Some("select a file for diff".into());
            cx.redraw();
            return;
        };
        if row.kind == "directory" {
            self.message = Some("select a file for diff".into());
            cx.redraw();
            return;
        }
        let path = row.path.clone();
        let rel = self.rel(&path);
        let changed = self.row_has_changes(&rel, row.deleted);
        let title = if row.name.is_empty() {
            layout::basename(&path)
        } else {
            row.name.clone()
        };
        let base = self.diff_base();
        let session_id = self.session_id.clone();
        let tree_id = self.id.clone();
        let generation = self.next_generation();
        let latest = Arc::clone(&self.latest_generation);
        self.message = None;
        let started = self.jobs.start(cx, "tree_diff", move || {
            if latest.load(Ordering::SeqCst) != generation {
                return Ok(json!({"outcome": "skipped", "generation": generation}));
            }
            let patch = git::handoff_patch(&path, base.as_deref(), git::MAX_HANDOFF_PATCH_BYTES)?;
            let mut outcome = match patch {
                HandoffPatch::NoDiff => json!({
                    "outcome": "no_diff", "path": path, "name": title, "generation": generation,
                    "changed": changed
                }),
                HandoffPatch::TooLarge => json!({
                    "outcome": "too_large", "path": path, "name": title, "generation": generation
                }),
                HandoffPatch::Patch(patch_text) => {
                    if latest.load(Ordering::SeqCst) != generation {
                        json!({"outcome": "skipped", "generation": generation})
                    } else {
                        match handoff::try_handoff(
                            &session_id, &tree_id, &title, &path, &patch_text,
                        ) {
                            HandoffOutcome::Sent => json!({
                                "outcome": "sent", "path": path, "name": title, "generation": generation
                            }),
                            HandoffOutcome::NoReceiver => json!({
                                "outcome": "no_receiver", "path": path, "name": title, "generation": generation
                            }),
                            HandoffOutcome::TooLarge => json!({
                                "outcome": "too_large", "path": path, "name": title, "generation": generation
                            }),
                            HandoffOutcome::Invalid(error) => json!({
                                "outcome": "invalid", "path": path, "name": title, "error": error, "generation": generation
                            }),
                            HandoffOutcome::Failed(error) => json!({
                                "outcome": "failed", "path": path, "name": title, "error": error, "generation": generation
                            }),
                        }
                    }
                }
            };
            outcome["base"] = json!(base);
            Ok(outcome)
        });
        match started {
            Some(seq) => self.diff_wanted = seq,
            None => {
                self.message = Some("the worker is not running".into());
                cx.redraw();
            }
        }
    }

    fn open_finder(&mut self, cx: &mut Cx<'_>) {
        self.finder = Some(Finder::default());
        self.message = None;
        cx.redraw();
    }

    fn finder_hits(&self) -> Vec<filter::FinderHit> {
        let visible = self.visible_indices();
        let query = self
            .finder
            .as_ref()
            .map(|finder| finder.query.as_str())
            .unwrap_or("");
        finder_hits(&self.rows, &visible, &self.root, query)
    }

    fn finder_key(&mut self, name: &str, cx: &mut Cx<'_>) {
        if self.finder.is_none() {
            return;
        }
        match name {
            "esc" | "escape" => {
                self.finder = None;
                cx.redraw();
            }
            "enter" => self.choose_finder(cx),
            "backspace" | "delete" => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.query.pop();
                    finder.selected = 0;
                }
                cx.redraw();
            }
            "arrow_up" | "up" => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.selected = finder.selected.saturating_sub(1);
                }
                cx.redraw();
            }
            "arrow_down" | "down" => {
                let count = self.finder_hits().len();
                if let Some(finder) = self.finder.as_mut()
                    && count > 0
                {
                    finder.selected = (finder.selected + 1).min(count - 1);
                }
                cx.redraw();
            }
            "ctrl+key_u" => {
                if let Some(finder) = self.finder.as_mut() {
                    finder.query.clear();
                    finder.selected = 0;
                }
                cx.redraw();
            }
            _ => {
                let mut chars = name.chars();
                let Some(ch) = chars.next() else {
                    return;
                };
                if chars.next().is_none() && !ch.is_control() {
                    if let Some(finder) = self.finder.as_mut() {
                        finder.query.push(ch);
                        finder.selected = 0;
                    }
                    cx.redraw();
                }
            }
        }
    }

    fn choose_finder(&mut self, cx: &mut Cx<'_>) {
        let hits = self.finder_hits();
        let Some(finder) = self.finder.as_ref() else {
            return;
        };
        if hits.is_empty() {
            return;
        }
        let selected = finder.selected.min(hits.len() - 1);
        let row_index = hits[selected].row_index;
        let Some(row) = self.rows.get(row_index).cloned() else {
            return;
        };
        self.finder = None;
        let visible = self.visible_indices();
        if let Some(position) = visible
            .iter()
            .position(|&index| self.rows.get(index).is_some_and(|r| r.path == row.path))
        {
            self.select_visible_index(position, cx);
        } else {
            self.selection = Some(row.path.clone());
        }
        if row.kind == "directory" {
            if !self.expanded.remove(&row.path) {
                self.expanded.insert(row.path.clone());
            }
            self.request_scan(cx);
            cx.redraw();
        } else if row.deleted {
            self.message = Some("file is deleted".into());
            cx.redraw();
        } else {
            self.open_file(row.path, row.name, "open", false, true, cx);
        }
    }

    fn toggle_branch(&mut self, cx: &mut Cx<'_>) {
        self.branch_mode = !self.branch_mode;
        if self.branch_mode {
            self.changes_before_branch = self.changes_only;
            self.changes_only = true;
            self.message = Some("comparing with the base branch".into());
        } else {
            self.changes_only = self.changes_before_branch;
            self.message = Some("comparing with HEAD".into());
        }
        self.normalize_selection();
        self.maybe_rescan(cx);
        self.request_status(cx);
        self.emit_filter(cx);
        cx.redraw();
    }

    fn toggle_changes(&mut self, cx: &mut Cx<'_>) {
        self.changes_only = !self.changes_only;
        self.message = Some(if self.changes_only {
            "changes only".into()
        } else {
            "all files".into()
        });
        self.normalize_selection();
        self.maybe_rescan(cx);
        self.emit_filter(cx);
        cx.redraw();
    }

    fn toggle_ignored(&mut self, cx: &mut Cx<'_>) {
        self.show_ignored = !self.show_ignored;
        self.message = Some(if self.show_ignored {
            "ignored shown".into()
        } else {
            "ignored hidden".into()
        });
        self.normalize_selection();
        self.emit_filter(cx);
        cx.redraw();
    }

    fn emit_filter(&self, cx: &mut Cx<'_>) {
        cx.emit(
            "filter_changed",
            json!({
                "changes_only": self.changes_only,
                "show_ignored": self.show_ignored,
                "branch_mode": self.branch_mode,
            }),
        );
    }

    fn set_root_checked(&mut self, path: &str, cx: &mut Cx<'_>) -> Result<(), Error> {
        let raw = path.trim();
        if raw.is_empty() {
            return Err(Error::bad_request("path must not be empty"));
        }
        let candidate = Path::new(raw);
        if !candidate.is_absolute() {
            return Err(Error::bad_request(format!("{raw} is not an absolute path")));
        }
        let meta =
            fs::metadata(candidate).map_err(|e| Error::bad_request(format!("{raw}: {e}")))?;
        if !meta.is_dir() {
            return Err(Error::bad_request(format!("{raw} is not a directory")));
        }
        let mut root = raw.to_owned();
        while root.len() > 1 && root.ends_with('/') {
            root.pop();
        }
        self.apply_root(root, cx);
        Ok(())
    }

    fn apply_root(&mut self, root: String, cx: &mut Cx<'_>) {
        self.root = root;
        self.expanded.clear();
        self.selection = None;
        self.rows.clear();
        self.truncated = false;
        self.scan_error = None;
        self.status = StatusReport::default();
        self.status_wanted = 0;
        self.scan_wanted = 0;
        self.message = None;
        self.finder = None;
        self.scan_expanded.clear();
        self.scan_deleted.clear();
        self.request_scan(cx);
        self.request_status(cx);
        let payload = json!({"root": self.root});
        cx.emit("root_changed", payload);
        cx.redraw();
    }

    fn open_directory(&mut self, path: String, cx: &mut Cx<'_>) {
        let mut root = path;
        while root.len() > 1 && root.ends_with('/') {
            root.pop();
        }
        self.apply_root(root, cx);
    }

    fn open_selected_request(&mut self, focus: bool) -> Option<ViewerRequest> {
        let row = self.current_row().cloned();
        match row {
            Some(row) if row.kind != "directory" => {
                if row.deleted {
                    self.message = Some("file is deleted".into());
                    None
                } else {
                    self.message = None;
                    Some(self.open_request(
                        Some(row.path),
                        Some(row.name),
                        None,
                        "open",
                        false,
                        false,
                        focus,
                    ))
                }
            }
            _ => {
                self.message = None;
                Some(self.open_request(None, None, None, "open", false, false, focus))
            }
        }
    }

    fn open_selected_method(&mut self, args: &Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        let focus = args.get("focus").and_then(Value::as_bool).unwrap_or(true);
        let Some(request) = self.open_selected_request(focus) else {
            cx.redraw();
            return Ok(json!({"queued": false, "deleted": true}));
        };
        let generation = self.next_generation();
        if self.start_viewer_open(request, generation, cx).is_some() {
            Ok(json!({"queued": true}))
        } else {
            Err(Error::internal("the worker is not running"))
        }
    }

    fn open_path_method(&mut self, args: &Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        let raw = args
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .ok_or_else(|| Error::bad_request("open_path needs a path string"))?;
        let path = if Path::new(raw).is_absolute() {
            raw.to_owned()
        } else {
            filter::abs_path(&self.root, raw.trim_start_matches('/'))
        };
        let line = parse_line_arg(args)?;
        let focus = args.get("focus").and_then(Value::as_bool).unwrap_or(true);
        let mode = args
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("open")
            .to_owned();
        if !matches!(mode.as_str(), "open" | "preview" | "tabs") {
            return Err(Error::bad_request(format!("unknown viewer mode {mode:?}")));
        }
        let diff = args.get("diff").and_then(Value::as_bool).unwrap_or(false);
        let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
        let name = layout::basename(&path);
        let request = self.open_request(Some(path), Some(name), line, &mode, diff, force, focus);
        let generation = self.next_generation();
        self.message = None;
        if self.start_viewer_open(request, generation, cx).is_some() {
            Ok(json!({"queued": true}))
        } else {
            Err(Error::internal("the worker is not running"))
        }
    }
}

fn parse_line_arg(args: &Value) -> Result<Option<u32>, Error> {
    match args.get("line") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .map(Some)
            .ok_or_else(|| Error::bad_request("line must be a non-negative integer")),
        Some(Value::String(text)) => text
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| Error::bad_request("line must be a non-negative integer")),
        Some(_) => Err(Error::bad_request("line must be a non-negative integer")),
    }
}

fn status_style(kind: StatusKind) -> Style {
    match kind {
        StatusKind::Added => Style::default().fg(Color::Green),
        StatusKind::Modified | StatusKind::Dirty => Style::default().fg(Color::Yellow),
        StatusKind::Renamed => Style::default().fg(Color::Cyan),
        StatusKind::Unversioned => Style::default().fg(Color::Red),
        StatusKind::Ignored => Style::default().fg(Color::DarkGray),
        StatusKind::Conflict => Style::default().fg(Color::Magenta),
        StatusKind::Deleted => Style::default().fg(Color::DarkGray),
    }
}

fn text_width(text: &str) -> usize {
    Span::raw(text).width()
}

fn char_width(ch: char) -> usize {
    let mut buf = [0u8; 4];
    Span::raw(&*ch.encode_utf8(&mut buf)).width()
}

fn clip_chars(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text_width(text) <= max {
        return text.to_owned();
    }
    if max == 1 {
        return "…".into();
    }
    let budget = max - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let width = char_width(ch);
        if used + width > budget {
            break;
        }
        out.push(ch);
        used += width;
    }
    out.push('…');
    out
}

fn put_line(buffer: &mut Buffer, x: u16, y: u16, text: &str, style: Style) -> u16 {
    let area = buffer.area;
    if y >= area.bottom() || x >= area.right() {
        return x;
    }
    let room = (area.right() - x) as usize;
    let text = clip_chars(text, room);
    let drawn = text_width(&text) as u16;
    buffer.set_string(x, y, &text, style);
    x.saturating_add(drawn)
}

/// Like [`put_line`], also clipping to `max` columns from `x`.
fn put_line_max(buffer: &mut Buffer, x: u16, y: u16, text: &str, style: Style, max: usize) -> u16 {
    let area = buffer.area;
    if y >= area.bottom() || x >= area.right() || max == 0 {
        return x;
    }
    let room = max.min((area.right() - x) as usize);
    if room == 0 {
        return x;
    }
    let text = clip_chars(text, room);
    let drawn = text_width(&text) as u16;
    buffer.set_string(x, y, &text, style);
    x.saturating_add(drawn)
}

fn draw_spans_width(
    buffer: &mut Buffer,
    x0: u16,
    y: u16,
    spans: &[(String, Style)],
    max: usize,
) {
    let area = buffer.area;
    if max == 0 || y >= area.bottom() || x0 >= area.right() {
        return;
    }
    let limit = max.min((area.right() - x0) as usize);
    let mut x = x0;
    let mut remaining = limit;
    for (text, style) in spans {
        if remaining == 0 {
            break;
        }
        let width = text_width(text);
        let clipped;
        let piece = if width <= remaining {
            text.as_str()
        } else {
            clipped = clip_chars(text, remaining);
            clipped.as_str()
        };
        let drawn = text_width(piece);
        x = put_line(buffer, x, y, piece, *style);
        remaining = remaining.saturating_sub(drawn);
        if width > drawn {
            break;
        }
    }
}

/// Draws spans from column 0, clipping to `room` display columns and stopping
/// at the first span that does not fit. Widths come from ratatui's display
/// width, so icon glyphs and wide characters consume the right number of
/// columns.
fn draw_spans_room(buffer: &mut Buffer, y: u16, spans: &[(String, Style)], room: usize) {
    let room = room.min(buffer.area.width as usize);
    if room == 0 || y >= buffer.area.bottom() {
        return;
    }
    let mut x = 0u16;
    let mut remaining = room;
    for (text, style) in spans {
        if remaining == 0 {
            break;
        }
        let width = text_width(text);
        let clipped;
        let piece = if width <= remaining {
            text.as_str()
        } else {
            clipped = clip_chars(text, remaining);
            clipped.as_str()
        };
        let drawn = text_width(piece);
        x = put_line(buffer, x, y, piece, *style);
        remaining = remaining.saturating_sub(drawn);
        if width > drawn {
            break;
        }
    }
}

fn icon_style(rgb: (u8, u8, u8), selected: bool) -> Style {
    let mut style = Style::default().fg(Color::Rgb(rgb.0, rgb.1, rgb.2));
    if selected {
        style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
    }
    style
}

impl Tree {
    fn draw_header(&self, buffer: &mut Buffer, width: usize) {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let dim = Style::default().add_modifier(Modifier::DIM);
        let mut spans: Vec<(String, Style)> =
            vec![(format!(" {}", rex_block::files::shorten(&self.root)), bold)];
        if self.loading {
            spans.push(("  (loading…)".into(), dim));
        }
        if self.truncated {
            spans.push(("  (truncated)".into(), dim));
        }
        if let Some(error) = &self.scan_error {
            spans.push((
                format!("  error: {}", clip_chars(error, 40)),
                Style::default().fg(Color::Red),
            ));
        }
        if self.status.is_repo {
            if let Some(branch) = &self.status.branch {
                spans.push((format!("  {branch}"), Style::default().fg(Color::Cyan)));
            }
            let counts = self.status.counts();
            let items = [
                (counts.added, "+", Color::Green),
                (counts.modified + counts.renamed, "~", Color::Yellow),
                (counts.unversioned, "?", Color::Red),
                (counts.deleted, "-", Color::DarkGray),
                (counts.conflict, "!", Color::Magenta),
            ];
            for (count, symbol, color) in items {
                if count > 0 {
                    spans.push((format!(" {symbol}{count}"), Style::default().fg(color)));
                }
            }
        }
        if self.branch_mode {
            let label = match &self.status.base {
                Some(base) => format!(" vs {}", base.strip_prefix("origin/").unwrap_or(base)),
                None if self.status.base_error.is_some() => " vs ?".to_owned(),
                None => " vs …".to_owned(),
            };
            spans.push((
                label,
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        let mut flags = String::new();
        if self.changes_only {
            flags.push_str(" Δ");
        }
        if !self.show_ignored {
            flags.push_str(" ign");
        }
        if !flags.is_empty() {
            spans.push((flags, dim));
        }
        draw_spans_width(buffer, 0, 0, &spans, width);
    }

    fn draw_footer(&self, buffer: &mut Buffer, y: u16, width: u16) {
        let dim = Style::default().add_modifier(Modifier::DIM);
        if let Some(message) = &self.message {
            put_line_max(
                buffer,
                0,
                y,
                &format!(" {}", message),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
                width as usize,
            );
            return;
        }
        let hints = [
            ("↵", "open"),
            ("o", "preview"),
            ("d", "diff"),
            ("e", "edit"),
            ("/", "find"),
            ("b", "branch"),
            ("c", "changes"),
            ("i", "ignored"),
            ("r", "refresh"),
        ];
        let max = width.saturating_sub(1) as usize;
        let mut text = String::new();
        for (key, label) in hints {
            let segment = if text.is_empty() {
                format!(" {key} {label}")
            } else {
                format!("  {key} {label}")
            };
            if text.chars().count() + segment.chars().count() > max {
                break;
            }
            text.push_str(&segment);
        }
        if text.is_empty() && max > 0 {
            text = clip_chars(" ↵ open  o preview  d diff  / find  r refresh", max);
        }
        put_line(buffer, 0, y, &text, dim);
    }

    #[cfg(test)]
    fn draw_row(&self, buffer: &mut Buffer, y: u16, row: &TreeRow, selected: bool) {
        self.draw_row_width(buffer, y, row, selected, buffer.area.width as usize);
    }

    fn draw_row_width(
        &self,
        buffer: &mut Buffer,
        y: u16,
        row: &TreeRow,
        selected: bool,
        width: usize,
    ) {
        let width = width.min(buffer.area.width as usize);
        if width == 0 {
            return;
        }
        let rel = self.rel(&row.path);
        let is_dir = row.kind == "directory";
        let (kind, code) = self.status.lookup(&rel, is_dir);
        let mut style = match kind {
            Some(kind) => status_style(kind),
            None if is_dir => Style::default().fg(Color::Blue),
            None => Style::default(),
        };
        if kind == Some(StatusKind::Conflict) {
            style = style.add_modifier(Modifier::BOLD);
        }
        if row.deleted {
            style = style.add_modifier(Modifier::DIM);
        }
        if selected {
            style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        let marker = if is_dir {
            if row.expanded { "▾ " } else { "▸ " }
        } else {
            "  "
        };
        let suffix = if is_dir { "/" } else { "" };
        let indent = "  ".repeat(row.depth.min(64));
        let icon = self
            .icons_enabled
            .then(|| icons::icon_for(&row.name, is_dir, is_dir && row.expanded))
            .flatten();
        let code_text = if !code.is_empty() {
            code.to_owned()
        } else if kind == Some(StatusKind::Dirty) {
            "•".into()
        } else {
            String::new()
        };
        let code_chars = text_width(&code_text);
        let code_width = if code_text.is_empty() {
            0
        } else {
            code_chars + 1
        };
        let name_room = width.saturating_sub(code_width.saturating_add(1));
        let room = if name_room == 0 { width } else { name_room };
        let mut spans: Vec<(String, Style)> = Vec::with_capacity(8);
        spans.push((" ".into(), style));
        spans.push((indent, style));
        spans.push((marker.into(), style));
        if let Some((glyph, rgb)) = icon {
            spans.push((glyph.into(), icon_style(rgb, selected)));
            spans.push((" ".into(), style));
        }
        spans.push((format!("{}{suffix}", row.name), style));
        draw_spans_room(buffer, y, &spans, room);
        if !code_text.is_empty() && width > code_chars + 1 {
            let x = (width - code_chars - 1) as u16;
            put_line_max(buffer, x, y, &code_text, style, width - x as usize);
        }
    }

    fn draw_finder(&self, buffer: &mut Buffer) {
        let area = buffer.area;
        let Some(finder) = &self.finder else {
            return;
        };
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let dim = Style::default().add_modifier(Modifier::DIM);
        let hits = self.finder_hits();
        let visible_count = self.visible_indices().len();
        let count = format!("{} of {}", hits.len(), visible_count);
        let title = " Go to file";
        put_line(buffer, 0, 0, title, bold);
        let room =
            (area.width as usize).saturating_sub(title.chars().count() + count.chars().count() + 1);
        if room > 0 {
            let x = (area.width as usize - count.chars().count() - 1) as u16;
            put_line(buffer, x, 0, &count, dim);
        }
        if area.height <= 1 {
            return;
        }
        let query = format!(" ❯ {}▏", finder.query);
        put_line(
            buffer,
            0,
            1,
            &clip_chars(&query, area.width as usize),
            Style::default(),
        );
        if area.height <= 2 {
            return;
        }
        let footer_y = area.height - 1;
        let results_top = 2u16;
        let results_height = if area.height >= 4 {
            (footer_y - results_top) as usize
        } else {
            0
        };
        let selected = if hits.is_empty() {
            0
        } else {
            finder.selected.min(hits.len() - 1)
        };
        let offset = if results_height > 0 && selected >= results_height {
            selected + 1 - results_height
        } else {
            0
        };
        for line in 0..results_height {
            let natural = offset + line;
            let Some(hit) = hits.get(natural) else {
                break;
            };
            let Some(row) = self.rows.get(hit.row_index) else {
                continue;
            };
            let rel = self.rel(&row.path);
            let y = results_top + line as u16;
            let is_dir = row.kind == "directory";
            let (kind, _) = self.status.lookup(&rel, is_dir);
            let selected_hit = natural == selected;
            let mut style = kind.map(status_style).unwrap_or_default();
            if selected_hit {
                style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            }
            let icon = self
                .icons_enabled
                .then(|| icons::icon_for(&row.name, is_dir, is_dir && row.expanded))
                .flatten();
            let mut x = 0u16;
            x = put_line(buffer, x, y, " ", style);
            if let Some((glyph, rgb)) = icon {
                x = put_line(buffer, x, y, glyph, icon_style(rgb, selected_hit));
                x = put_line(buffer, x, y, " ", style);
            }
            if hit.positions.is_empty() {
                let room = (area.width as usize).saturating_sub(x as usize);
                if room > 0 {
                    put_line(buffer, x, y, &clip_chars(&rel, room), style);
                }
            } else {
                let positions: BTreeSet<usize> = hit.positions.iter().copied().collect();
                let hit_style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
                for (index, ch) in rel.chars().enumerate() {
                    if x >= area.width {
                        break;
                    }
                    let cell = ch.to_string();
                    let cell_style = if positions.contains(&index) {
                        hit_style
                    } else {
                        style
                    };
                    let next = put_line(buffer, x, y, &cell, cell_style);
                    if next <= x {
                        break;
                    }
                    x = next;
                }
            }
        }
        if hits.is_empty() && results_height > 0 {
            let room = (area.width as usize).saturating_sub(3).max(1);
            put_line(
                buffer,
                3,
                results_top,
                &clip_chars("no matching files", room),
                dim,
            );
        }
        let hint = " ↵ open  esc cancel";
        put_line(
            buffer,
            0,
            footer_y,
            &clip_chars(hint, area.width as usize),
            dim,
        );
    }

    fn draw_impl(&self, buffer: &mut Buffer, screen: bool, room: Option<Room>) {
        let area = buffer.area;
        if area.height == 0 {
            return;
        }
        if self.finder.is_some() {
            self.draw_finder(buffer);
            return;
        }
        let preview = self.preview_target(room);
        let width = area.width as usize;
        self.draw_header(buffer, width);
        let (list_top, list_height, footer_y) = if let Some((_, layout)) = &preview {
            (
                1u16,
                layout.separator_y.saturating_sub(1) as usize,
                Some(area.height.saturating_sub(1)),
            )
        } else if area.height >= 3 {
            (1u16, (area.height - 2) as usize, Some(area.height - 1))
        } else if area.height == 2 {
            (1u16, 1usize, None)
        } else {
            (1u16, 0usize, None)
        };
        let visible = self.visible_indices();
        if visible.is_empty() {
            if list_height > 0 {
                let text = if self.loading {
                    " Loading…".to_owned()
                } else if self.scan_error.is_some() {
                    " (no entries)".to_owned()
                } else if self.changes_only {
                    if self.branch_mode && self.status.base.is_some() {
                        " no changes against base".to_owned()
                    } else {
                        " no changes".to_owned()
                    }
                } else {
                    " (empty)".to_owned()
                };
                put_line_max(
                    buffer,
                    0,
                    list_top,
                    &text,
                    Style::default().add_modifier(Modifier::DIM),
                    width,
                );
            }
        } else {
            let selected =
                effective_visible_pos(&self.rows, &visible, self.selection.as_deref()).unwrap_or(0);
            let offset = list_offset(selected, list_height);
            for line in 0..list_height {
                let natural = offset + line;
                let Some(&row_index) = visible.get(natural) else {
                    break;
                };
                let Some(row) = self.rows.get(row_index) else {
                    continue;
                };
                self.draw_row_width(
                    buffer,
                    list_top + line as u16,
                    row,
                    natural == selected,
                    width,
                );
            }
        }
        if let Some(y) = footer_y {
            self.draw_footer(buffer, y, width as u16);
        }
        if let Some((row, layout)) = &preview {
            self.draw_preview(buffer, row, *layout, screen);
        }
    }

    fn draw_preview(
        &self,
        buffer: &mut Buffer,
        row: &TreeRow,
        layout: preview::Layout,
        screen: bool,
    ) {
        let area = buffer.area;
        if area.width == 0 || area.height == 0 {
            return;
        }
        let dim = Style::default().add_modifier(Modifier::DIM);
        let bold = Style::default().add_modifier(Modifier::BOLD);
        if layout.separator_y < area.height {
            let line = "─".repeat(area.width as usize);
            put_line_max(
                buffer,
                0,
                layout.separator_y,
                &line,
                dim,
                area.width as usize,
            );
        }
        if layout.caption_y < area.height {
            put_line_max(
                buffer,
                0,
                layout.caption_y,
                &format!(" {}", row.name),
                bold,
                area.width as usize,
            );
        }
        if layout.thumb_y >= area.height || layout.thumb_x >= area.width {
            return;
        }
        let pane_cols = usize::from(layout.pane_cols.min(area.width.saturating_sub(layout.thumb_x)));
        if pane_cols == 0 || layout.thumb_rows == 0 {
            return;
        }
        let thumb_x = layout.thumb_x;
        let thumb_y = layout.thumb_y;
        let status = self
            .thumbnail
            .as_ref()
            .filter(|state| state.path == row.path)
            .map(|state| &state.status);
        match status {
            Some(preview::ThumbnailStatus::Ready(rendered)) => {
                if screen {
                    let meta = &rendered.meta;
                    let frames = if meta.frames == 1 {
                        "1 frame".to_owned()
                    } else {
                        format!("{} frames", meta.frames)
                    };
                    let title = format!(
                        " {}x{} {} {}",
                        meta.width, meta.height, meta.format, frames
                    );
                    put_line_max(buffer, thumb_x, thumb_y, &title, dim, pane_cols);
                    if layout.thumb_rows > 1 && thumb_y + 1 < area.height {
                        put_line_max(
                            buffer,
                            thumb_x,
                            thumb_y + 1,
                            &format!(" {}x{} px", rendered.width, rendered.height),
                            dim,
                            pane_cols,
                        );
                    }
                }
            }
            Some(preview::ThumbnailStatus::Loading) | None => {
                put_line_max(buffer, thumb_x, thumb_y, " Loading…", dim, pane_cols);
            }
            Some(preview::ThumbnailStatus::Error(error)) => {
                put_line_max(
                    buffer,
                    thumb_x,
                    thumb_y,
                    &format!(" error: {error}"),
                    Style::default().fg(Color::Red),
                    pane_cols,
                );
            }
        }
    }
}

impl Block for Tree {
    type Options = TreeOptions;
    type State = TreeState;

    fn spec() -> Spec {
        Spec::new(
            CREATOR,
            "Tree",
            "Browse directories, inspect git status, and open files in the viewer.",
        )
        .options(json!({
            "root": {"type": "string", "description": "Directory shown first."},
            "runtime_dir": {
                "type": "string",
                "description": "Accepted for compatibility and ignored; the runtime directory comes from the session and window.",
            },
            "icons": {
                "type": "boolean",
                "default": true,
                "description": "Show file type icons in the tree and finder.",
            },
            "thumbnails": {
                "type": "boolean",
                "default": true,
                "description": "Show a preview pane with a thumbnail of the selected image.",
            },
        }))
        .open(json!([{"types": ["inode/directory"], "rank": "default"}]))
        .mouse()
        .method(
            Method::new("open", "Accept directories and decline files.")
                .args(json!({
                    "items": {"type": "array"},
                    "index": {"type": "integer"},
                }))
                .returns_anything(),
        )
        .method(Method::new("selected", "The selected row.").returns_anything())
        .method(Method::new("root", "The directory being shown.").returns_anything())
        .method(Method::new("refresh", "Rescan the tree and git status.").returns_anything())
        .method(
            Method::new("set_root", "Show another absolute directory.")
                .args(json!({"path": {"type": "string"}}))
                .returns_anything(),
        )
        .method(
            Method::new(
                "open_selected",
                "Open the selected file, or focus the viewer.",
            )
            .args(json!({"focus": {"type": "boolean"}}))
            .returns_anything(),
        )
        .method(
            Method::new("open_path", "Open a path in the viewer.")
                .args(json!({
                    "path": {"type": "string"},
                    "line": {"type": "integer"},
                    "focus": {"type": "boolean"},
                    "mode": {"type": "string"},
                    "diff": {"type": "boolean"},
                    "force": {"type": "boolean"},
                }))
                .returns_anything(),
        )
        .method(
            Method::new(
                "close_preview",
                "Close the preview tab in the Viewer, closing the Viewer pane when it has no tabs left.",
            )
            .returns_anything(),
        )
        .event(
            "selection_changed",
            json!({
                "path": {"type": "string"},
                "name": {"type": "string"},
                "kind": {"type": "string"},
                "index": {"type": "integer"},
            }),
        )
        .event(
            "filter_changed",
            json!({
                "changes_only": {"type": "boolean"},
                "show_ignored": {"type": "boolean"},
                "branch_mode": {"type": "boolean"},
            }),
        )
        .event(
            "root_changed",
            json!({
                "root": {"type": "string"},
            }),
        )
    }

    fn new(options: TreeOptions, saved: Option<TreeState>, cx: &mut Cx<'_>) -> Result<Self, Error> {
        let TreeOptions {
            root,
            icons,
            thumbnails,
            ..
        } = options;
        let icons_enabled = icons::enabled(icons);
        let thumbnails_enabled = thumbnails_enabled(thumbnails);
        let saved = saved.unwrap_or_default();
        let root = saved
            .root
            .clone()
            .or(root)
            .or_else(|| env::var("HOME").ok().filter(|h| !h.is_empty()))
            .unwrap_or_else(|| "/".into());
        let id = cx.id().to_owned();
        jobs::register(&id);
        let imaging_epoch = imaging::register(&id);
        let mut tree = Self {
            id,
            session_id: cx.session_id().to_owned(),
            root,
            selection: saved.selection,
            expanded: saved.expanded,
            rows: Vec::new(),
            truncated: false,
            loading: true,
            scan_error: None,
            scan_wanted: 0,
            scan_expanded: BTreeSet::new(),
            scan_deleted: Vec::new(),
            status: StatusReport::default(),
            status_loading: false,
            status_wanted: 0,
            show_ignored: true,
            changes_only: false,
            branch_mode: false,
            changes_before_branch: false,
            icons_enabled,
            thumbnails_enabled,
            message: None,
            finder: None,
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
            imaging_epoch,
            image_jobs: imaging::Jobs::new(imaging_epoch),
            next_image_generation: 0,
            thumbnail: None,
            room: None,
            shown: true,
            closed: false,
        };
        tree.request_scan(cx);
        tree.request_status(cx);
        Ok(tree)
    }

    fn state(&self) -> TreeState {
        TreeState {
            root: Some(self.root.clone()),
            selection: self.selection.clone(),
            expanded: self.expanded.clone(),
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

    fn graphics(&self, room: Room) -> Option<Graphics> {
        let (row, layout) = self.preview_target(Some(room))?;
        let state = self.thumbnail.as_ref()?;
        if state.path != row.path {
            return None;
        }
        let (width, height) = preview::pixel_box(layout, room);
        if state.width != width || state.height != height {
            return None;
        }
        let preview::ThumbnailStatus::Ready(rendered) = &state.status else {
            return None;
        };
        if rendered.width != width || rendered.height != height {
            return None;
        }
        let expected = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if rendered.rgba.len() != expected {
            return None;
        }
        Some(Graphics {
            images: vec![GraphicImage {
                id: 0,
                version: state.generation,
                width: rendered.width,
                height: rendered.height,
                rgba: rendered.rgba.clone(),
            }],
            placements: vec![Placement {
                image: 0,
                placement: 0,
                area: Rect::new(
                    layout.thumb_x,
                    layout.thumb_y,
                    layout.pane_cols,
                    layout.thumb_rows,
                ),
                z: -1,
            }],
        })
    }

    fn resized(&mut self, room: Room, cx: &mut Cx<'_>) {
        self.room = Some(room);
        self.sync_thumbnail(cx);
        self.schedule_thumbnail_wake(cx);
    }

    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        let result = match method {
            "open" => {
                let item = layout::item_at(&args).map_err(Error::bad_request)?;
                if !layout::is_directory(&item) {
                    return Ok(json!({"declined": true}));
                }
                self.open_directory(item.path, cx);
                Ok(json!({}))
            }
            "selected" => Ok(self.selection_payload()),
            "root" => Ok(json!({
                "root": self.root,
                "rows": self.rows.len(),
                "truncated": self.truncated,
                "loading": self.loading,
                "branch": self.status.branch,
                "branch_mode": self.branch_mode,
                "branch_base": self.diff_base(),
                "changes_only": self.changes_only,
                "show_ignored": self.show_ignored,
                "status_loading": self.status_loading,
            })),
            "refresh" => {
                self.message = None;
                self.invalidate_thumbnail();
                self.request_scan(cx);
                self.request_status(cx);
                cx.redraw();
                Ok(json!({}))
            }
            "set_root" => {
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::bad_request("set_root needs a path string"))?;
                self.set_root_checked(path, cx)?;
                Ok(json!({"root": self.root}))
            }
            "open_selected" => self.open_selected_method(&args, cx),
            "open_path" => self.open_path_method(&args, cx),
            "close_preview" => {
                if self.start_close_preview(cx) {
                    Ok(json!({"queued": true}))
                } else {
                    Ok(json!({"queued": false, "skipped": true}))
                }
            }
            _ => Err(Error::method_not_found(method)),
        };
        self.sync_thumbnail(cx);
        result
    }

    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        match event {
            Event::Shown(shown) => {
                self.shown = shown;
                self.sync_thumbnail(cx);
                self.schedule_thumbnail_wake(cx);
                cx.redraw();
                return;
            }
            Event::Closed(closed) => {
                self.closed = closed;
                self.sync_thumbnail(cx);
                self.schedule_thumbnail_wake(cx);
                cx.redraw();
                return;
            }
            Event::Key(key) => {
                if !key.is_down() {
                    return;
                }
                let name = key.name();
                if self.finder.is_some() {
                    self.finder_key(&name, cx);
                } else {
                    match name.as_str() {
                        "j" | "arrow_down" => self.move_selection(1, cx),
                        "k" | "arrow_up" => self.move_selection(-1, cx),
                        "g" | "home" => {
                            if !self.visible_indices().is_empty() {
                                self.select_visible_index(0, cx);
                            }
                        }
                        "G" | "end" => {
                            let visible = self.visible_indices();
                            if !visible.is_empty() {
                                self.select_visible_index(visible.len() - 1, cx);
                            }
                        }
                        "enter" => self.activate_selected(cx),
                        "o" | " " | "space" => self.preview_selected(cx),
                        "esc" | "escape" => {
                            self.start_close_preview(cx);
                        }
                        "d" => self.diff_selected(cx),
                        "e" => self.edit_selected(cx),
                        "/" => self.open_finder(cx),
                        "b" => self.toggle_branch(cx),
                        "c" => self.toggle_changes(cx),
                        "i" => self.toggle_ignored(cx),
                        "r" => {
                            self.message = None;
                            self.invalidate_thumbnail();
                            self.request_scan(cx);
                            self.request_status(cx);
                            cx.redraw();
                        }
                        _ => {}
                    }
                }
            }
            Event::Mouse(mouse) => self.handle_mouse(mouse, cx),
            _ => return,
        }
        self.sync_thumbnail(cx);
        self.schedule_thumbnail_wake(cx);
    }

    fn wake(&mut self, cx: &mut Cx<'_>) {
        let results = jobs::take_results(&self.id);
        for result in results {
            self.jobs.finish();
            match result.tag {
                "tree_scan" => {
                    if result.seq == self.scan_wanted {
                        self.apply_scan(result.result, cx);
                    }
                }
                "tree_status" => {
                    if result.seq == self.status_wanted {
                        self.apply_status(result.result, cx);
                    }
                }
                "tree_open_items" => match result.result {
                    Ok(_) => {
                        if self.message.take().is_some() {
                            cx.redraw();
                        }
                    }
                    Err(e) => {
                        log::line(&format!("{}: open ttt: {e}", self.id));
                        self.message =
                            Some(format!("open failed: {}", proc::truncate_chars(&e, 120)));
                        cx.redraw();
                    }
                },
                "tree_close_preview" => match result.result {
                    Ok(value) => {
                        if value["skipped"].as_bool() == Some(true) {
                            continue;
                        }
                        self.message = None;
                        cx.redraw();
                    }
                    Err(e) => {
                        log::line(&format!("{}: close preview: {e}", self.id));
                        self.message = Some(format!(
                            "close preview failed: {}",
                            proc::truncate_chars(&e, 120)
                        ));
                        cx.redraw();
                    }
                },
                "tree_viewer_open" => {
                    if result.seq != self.open_wanted {
                        continue;
                    }
                    match result.result {
                        Ok(value) => {
                            if value["skipped"].as_bool() == Some(true) {
                                continue;
                            }
                            if self.message.take().is_some() {
                                cx.redraw();
                            }
                        }
                        Err(e) => {
                            log::line(&format!("{}: viewer: {e}", self.id));
                            self.message =
                                Some(format!("viewer failed: {}", proc::truncate_chars(&e, 120)));
                            cx.redraw();
                        }
                    }
                }
                "tree_diff" => {
                    if result.seq != self.diff_wanted {
                        continue;
                    }
                    match result.result {
                        Ok(value) => {
                            let outcome = value["outcome"].as_str().unwrap_or("failed");
                            let generation = value["generation"].as_u64().unwrap_or(0);
                            if outcome == "skipped"
                                || generation != self.latest_generation.load(Ordering::SeqCst)
                            {
                                continue;
                            }
                            let path = value["path"].as_str().unwrap_or_default().to_owned();
                            let name = value["name"].as_str().unwrap_or_default().to_owned();
                            let error = value["error"].as_str().unwrap_or_default().to_owned();
                            let diff_base = value["base"].as_str().map(str::to_owned);
                            match outcome {
                                "sent" => {
                                    self.message = Some(format!("sent diff: {name}"));
                                    cx.redraw();
                                }
                                "no_diff" => {
                                    if value["changed"].as_bool() == Some(true) {
                                        self.message =
                                            Some("no diff hunks; opening diff in Viewer".into());
                                        let request =
                                            Self::viewer_diff_request(path, name, diff_base);
                                        self.start_viewer_open(request, generation, cx);
                                    } else {
                                        self.message = Some("no diff".into());
                                        cx.redraw();
                                    }
                                }
                                "too_large" => {
                                    self.message = Some("diff too large for handoff".into());
                                    cx.redraw();
                                }
                                "invalid" => {
                                    self.message = Some(format!(
                                        "invalid diff: {}",
                                        proc::truncate_chars(&error, 120)
                                    ));
                                    cx.redraw();
                                }
                                "no_receiver" | "failed" => {
                                    let reason = if outcome == "no_receiver" {
                                        "no ttt receiver".to_owned()
                                    } else {
                                        format!(
                                            "handoff failed: {}",
                                            proc::truncate_chars(&error, 80)
                                        )
                                    };
                                    self.message =
                                        Some(format!("{reason}; opening diff in Viewer"));
                                    let request = Self::viewer_diff_request(path, name, diff_base);
                                    self.start_viewer_open(request, generation, cx);
                                }
                                _ => {}
                            }
                        }
                        Err(e) => {
                            log::line(&format!("{}: diff: {e}", self.id));
                            self.message =
                                Some(format!("diff failed: {}", proc::truncate_chars(&e, 120)));
                            cx.redraw();
                        }
                    }
                }
                _ => {}
            }
        }
        let outcomes = imaging::take_graphic_results(&self.id, self.imaging_epoch);
        for outcome in outcomes {
            self.image_jobs.finish();
            if self.apply_thumbnail_outcome(outcome) {
                cx.redraw();
            }
        }
        self.sync_thumbnail(cx);
        self.jobs.reschedule(cx);
        self.image_jobs.reschedule(cx);
        self.schedule_thumbnail_wake(cx);
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        jobs::unregister(&self.id);
        imaging::unregister(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::StatusEntry;
    use rex_block::Plugin;
    use rex_block::ratatui::layout::Rect;
    use rex_block::testing::Rex;
    use std::collections::BTreeMap;
    use std::path::Path;

    // The testing harness gives every Rex instance the same block ids; the
    // plugin worker registries are process-global, so tree image tests
    // serialize.
    static TREE_IMAGE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const DUMMY_CREATOR: &str = "test.tree-dummy";

    /// Consumes Rex block ids without touching the process-global text/imaging
    /// worker registries, so tree tests do not collide with viewer image tests
    /// running on block:1 in parallel.
    struct DummyBlock;

    impl Block for DummyBlock {
        type Options = Value;
        type State = Value;

        fn spec() -> Spec {
            Spec::new(DUMMY_CREATOR, "Dummy", "Reserves block ids for tree tests.")
        }

        fn new(
            _options: Value,
            _saved: Option<Value>,
            _cx: &mut Cx<'_>,
        ) -> Result<Self, Error> {
            Ok(Self)
        }

        fn state(&self) -> Value {
            Value::Null
        }

        fn draw(&self, _buffer: &mut Buffer) {}
    }

    fn test_rex() -> Rex {
        let rex = Rex::start(Plugin::new().block::<DummyBlock>().block::<Tree>());
        for _ in 0..40 {
            rex.create(DUMMY_CREATOR, json!({})).expect("dummy block");
        }
        rex
    }

    #[test]
    fn reads_tree_options_strictly() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let options: TreeOptions =
            serde_json::from_value(json!({"root": "/tmp", "runtime_dir": "/run/rt"})).unwrap();
        assert_eq!(options.root.as_deref(), Some("/tmp"));
        assert_eq!(options.runtime_dir.as_deref(), Some("/run/rt"));
        assert!(options.icons);
        assert!(options.thumbnails);
        let empty: TreeOptions = serde_json::from_value(json!({})).unwrap();
        assert!(empty.root.is_none());
        assert!(empty.icons);
        assert!(empty.thumbnails);
        assert!(TreeOptions::default().icons);
        assert!(TreeOptions::default().thumbnails);
        let off: TreeOptions = serde_json::from_value(json!({"icons": false})).unwrap();
        assert!(!off.icons);
        let on: TreeOptions = serde_json::from_value(json!({"icons": true})).unwrap();
        assert!(on.icons);
        let thumbs_off: TreeOptions =
            serde_json::from_value(json!({"thumbnails": false})).unwrap();
        assert!(!thumbs_off.thumbnails);
        assert!(thumbs_off.icons);
        let thumbs_on: TreeOptions = serde_json::from_value(json!({"thumbnails": true})).unwrap();
        assert!(thumbs_on.thumbnails);
        assert!(serde_json::from_value::<TreeOptions>(json!({"icons": "yes"})).is_err());
        assert!(serde_json::from_value::<TreeOptions>(json!({"thumbnails": "yes"})).is_err());
        assert!(serde_json::from_value::<TreeOptions>(json!({"bogus": 1})).is_err());
        assert!(serde_json::from_value::<TreeOptions>(json!({"icons": false, "bogus": 1})).is_err());
        assert!(
            serde_json::from_value::<TreeOptions>(json!({"thumbnails": false, "bogus": 1}))
                .is_err()
        );
    }

    #[test]
    fn thumbnail_option_and_environment_parser() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        assert!(!thumbnails_enabled_with(false, |_| None));
        assert!(!thumbnails_enabled_with(false, |_| Some("1".into())));
        assert!(thumbnails_enabled_with(true, |_| None));
        assert!(thumbnails_enabled_with(true, |key| {
            (key == "REX_ANIX_ICONS").then(|| "off".to_owned())
        }));
        for value in ["", "1", "true", "yes", "on", "2", " maybe ", "bogus"] {
            let env = |key: &str| (key == "REX_ANIX_THUMBNAILS").then(|| value.to_owned());
            assert!(
                thumbnails_enabled_with(true, env),
                "REX_ANIX_THUMBNAILS={value:?}"
            );
        }
        for value in [
            "0", "false", "FALSE", "False", "no", "NO", "off", "OFF", " 0 ", "\toff\n", "  No  ",
        ] {
            let env = |key: &str| (key == "REX_ANIX_THUMBNAILS").then(|| value.to_owned());
            assert!(
                !thumbnails_enabled_with(true, env),
                "REX_ANIX_THUMBNAILS={value:?}"
            );
        }
    }

    #[test]
    fn advertises_its_open_claim_methods_and_events() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let json = <Tree as Block>::spec().to_json();
        assert_eq!(json["name"], CREATOR);
        assert_eq!(
            json["flavors"][0]["open"],
            json!([{"types": ["inode/directory"], "rank": "default"}])
        );
        let runtime_description = json["flavors"][0]["options_schema"]["properties"]["runtime_dir"]
            ["description"]
            .as_str()
            .unwrap_or_default();
        assert!(runtime_description.contains("ignored"));
        assert_eq!(
            json["flavors"][0]["options_schema"]["properties"]["icons"]["type"],
            "boolean"
        );
        assert_eq!(
            json["flavors"][0]["options_schema"]["properties"]["icons"]["default"],
            true
        );
        let thumbnails_schema = &json["flavors"][0]["options_schema"]["properties"]["thumbnails"];
        assert_eq!(thumbnails_schema["type"], "boolean");
        assert_eq!(thumbnails_schema["default"], true);
        assert!(
            thumbnails_schema["description"]
                .as_str()
                .unwrap_or_default()
                .contains("thumbnail")
        );
        for method in [
            "open",
            "selected",
            "root",
            "refresh",
            "set_root",
            "open_selected",
            "open_path",
            "close_preview",
        ] {
            assert!(json["api"]["methods"][method].is_object(), "{method}");
        }
        assert_eq!(
            json["api"]["methods"]["close_preview"]["description"],
            "Close the preview tab in the Viewer, closing the Viewer pane when it has no tabs left."
        );
        for event in ["selection_changed", "filter_changed", "root_changed"] {
            assert!(json["api"]["events"][event].is_object(), "{event}");
        }
    }

    #[test]
    fn scans_directories_and_expanded_children() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = env::temp_dir().join(format!(
            "rex-anix-tree-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("b")).unwrap();
        fs::create_dir_all(dir.join("c")).unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        fs::write(dir.join("b/2.txt"), "2").unwrap();
        fs::write(dir.join("b/10.txt"), "10").unwrap();
        fs::write(dir.join(".git"), "hidden").unwrap();

        let flat = scan_tree(dir.to_str().unwrap(), &BTreeSet::new()).unwrap();
        let rows: Vec<TreeRow> = serde_json::from_value(flat["rows"].clone()).unwrap();
        let names: Vec<(&str, usize, bool)> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.depth, r.expanded))
            .collect();
        assert_eq!(
            names,
            [("b", 0, false), ("c", 0, false), ("a.txt", 0, false)]
        );

        let mut expanded = BTreeSet::new();
        expanded.insert(dir.join("b").to_string_lossy().into_owned());
        let open = scan_tree(dir.to_str().unwrap(), &expanded).unwrap();
        let rows: Vec<TreeRow> = serde_json::from_value(open["rows"].clone()).unwrap();
        let names: Vec<(&str, usize, bool)> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.depth, r.expanded))
            .collect();
        assert_eq!(
            names,
            [
                ("b", 0, true),
                ("2.txt", 1, false),
                ("10.txt", 1, false),
                ("c", 0, false),
                ("a.txt", 0, false)
            ]
        );

        let capped = scan_tree_with(dir.to_str().unwrap(), &BTreeSet::new(), 2, 1 << 20).unwrap();
        assert_eq!(capped["rows"].as_array().unwrap().len(), 2);
        assert_eq!(capped["truncated"], true);
        let tiny = scan_tree_with(dir.to_str().unwrap(), &BTreeSet::new(), 100, 4).unwrap();
        assert_eq!(tiny["rows"].as_array().unwrap().len(), 0);
        assert_eq!(tiny["truncated"], true);

        assert!(scan_tree(dir.join("missing").to_str().unwrap(), &BTreeSet::new()).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scans_deleted_files_and_virtual_directories() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = env::temp_dir().join(format!(
            "rex-anix-tree-deleted-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("kept.txt"), "kept").unwrap();
        let deleted = vec!["gone.txt".to_owned(), "removed/inner.txt".to_owned()];
        let flat = scan_tree_deleted(dir.to_str().unwrap(), &BTreeSet::new(), &deleted).unwrap();
        let rows: Vec<TreeRow> = serde_json::from_value(flat["rows"].clone()).unwrap();
        let names: Vec<(&str, &str, bool)> = rows
            .iter()
            .map(|row| (row.name.as_str(), row.kind.as_str(), row.deleted))
            .collect();
        assert_eq!(
            names,
            [
                ("removed", "directory", false),
                ("gone.txt", "file", true),
                ("kept.txt", "file", false)
            ]
        );
        assert_eq!(flat["errors"], json!([]));

        let mut expanded = BTreeSet::new();
        expanded.insert(dir.join("removed").to_string_lossy().into_owned());
        let open = scan_tree_deleted(dir.to_str().unwrap(), &expanded, &deleted).unwrap();
        let rows: Vec<TreeRow> = serde_json::from_value(open["rows"].clone()).unwrap();
        let names: Vec<(&str, &str, bool)> = rows
            .iter()
            .map(|row| (row.name.as_str(), row.kind.as_str(), row.deleted))
            .collect();
        assert!(names.contains(&("inner.txt", "file", true)));
        assert_eq!(open["errors"], json!([]));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn selection_payload_is_flat_with_optional_status() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let tree = Tree {
            id: "block:tree".into(),
            session_id: "session:1".into(),
            root: "/repo".into(),
            selection: Some("/repo/b.txt".into()),
            expanded: BTreeSet::new(),
            rows: vec![
                TreeRow {
                    path: "/repo/a.txt".into(),
                    name: "a.txt".into(),
                    kind: "file".into(),
                    depth: 0,
                    expanded: false,
                    deleted: false,
                },
                TreeRow {
                    path: "/repo/b.txt".into(),
                    name: "b.txt".into(),
                    kind: "file".into(),
                    depth: 0,
                    expanded: false,
                    deleted: false,
                },
            ],
            truncated: false,
            loading: false,
            scan_error: None,
            scan_wanted: 0,
            scan_expanded: BTreeSet::new(),
            scan_deleted: Vec::new(),
            status: StatusReport {
                is_repo: true,
                files: BTreeMap::from([(
                    "b.txt".into(),
                    StatusEntry {
                        kind: StatusKind::Modified,
                        code: " M".into(),
                    },
                )]),
                ..StatusReport::default()
            },
            status_loading: false,
            status_wanted: 0,
            show_ignored: true,
            changes_only: false,
            branch_mode: false,
            changes_before_branch: false,
            icons_enabled: true,
            thumbnails_enabled: false,
            message: None,
            finder: None,
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
            imaging_epoch: 0,
            image_jobs: imaging::Jobs::new(0),
            next_image_generation: 0,
            thumbnail: None,
            room: None,
            shown: true,
            closed: false,
        };
        let payload = tree.selection_payload();
        assert_eq!(
            payload,
            json!({
                "path": "/repo/b.txt",
                "name": "b.txt",
                "kind": "file",
                "index": 1,
                "status_kind": "modified",
                "status": " M",
            })
        );

        let mut filtered = tree;
        filtered.status = StatusReport::default();
        filtered.changes_only = true;
        let payload = filtered.selection_payload();
        assert_eq!(payload["path"], Value::Null);
        assert_eq!(payload["index"], -1);
    }

    #[test]
    fn parses_open_path_line_values() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        assert_eq!(parse_line_arg(&json!({})).unwrap(), None);
        assert_eq!(parse_line_arg(&json!({"line": 12})).unwrap(), Some(12));
        assert_eq!(parse_line_arg(&json!({"line": "7"})).unwrap(), Some(7));
        assert!(parse_line_arg(&json!({"line": -1})).is_err());
        assert!(parse_line_arg(&json!({"line": "x"})).is_err());
    }

    #[test]
    fn clamps_rows_and_handles_empty_finder_queries() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let tree = Tree {
            id: "block:tree".into(),
            session_id: "session:1".into(),
            root: "/repo".into(),
            selection: None,
            expanded: BTreeSet::new(),
            rows: Vec::new(),
            truncated: false,
            loading: false,
            scan_error: None,
            scan_wanted: 0,
            scan_expanded: BTreeSet::new(),
            scan_deleted: Vec::new(),
            status: StatusReport::default(),
            status_loading: false,
            status_wanted: 0,
            show_ignored: true,
            changes_only: false,
            branch_mode: false,
            changes_before_branch: false,
            icons_enabled: true,
            thumbnails_enabled: false,
            message: None,
            finder: Some(Finder::default()),
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
            imaging_epoch: 0,
            image_jobs: imaging::Jobs::new(0),
            next_image_generation: 0,
            thumbnail: None,
            room: None,
            shown: true,
            closed: false,
        };
        assert!(tree.finder_hits().is_empty());
        assert_eq!(tree.selection_payload()["index"], -1);
    }

    #[test]
    fn diff_fallback_tracks_changed_rows_and_branch_base() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let tree = Tree {
            id: "block:tree".into(),
            session_id: "session:1".into(),
            root: "/repo".into(),
            selection: Some("/repo/mod.txt".into()),
            expanded: BTreeSet::new(),
            rows: Vec::new(),
            truncated: false,
            loading: false,
            scan_error: None,
            scan_wanted: 0,
            scan_expanded: BTreeSet::new(),
            scan_deleted: Vec::new(),
            status: StatusReport {
                is_repo: true,
                base: Some("main".into()),
                merge_base: Some("mb123".into()),
                files: BTreeMap::from([
                    (
                        "mod.txt".into(),
                        StatusEntry {
                            kind: StatusKind::Modified,
                            code: "M ".into(),
                        },
                    ),
                    (
                        "new.txt".into(),
                        StatusEntry {
                            kind: StatusKind::Unversioned,
                            code: "??".into(),
                        },
                    ),
                    (
                        "gone.txt".into(),
                        StatusEntry {
                            kind: StatusKind::Deleted,
                            code: "D ".into(),
                        },
                    ),
                    (
                        "ignored.txt".into(),
                        StatusEntry {
                            kind: StatusKind::Ignored,
                            code: "!!".into(),
                        },
                    ),
                ]),
                ..StatusReport::default()
            },
            status_loading: false,
            status_wanted: 0,
            show_ignored: true,
            changes_only: false,
            branch_mode: true,
            changes_before_branch: false,
            icons_enabled: true,
            thumbnails_enabled: false,
            message: None,
            finder: None,
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
            imaging_epoch: 0,
            image_jobs: imaging::Jobs::new(0),
            next_image_generation: 0,
            thumbnail: None,
            room: None,
            shown: true,
            closed: false,
        };
        assert_eq!(tree.diff_base().as_deref(), Some("mb123"));
        assert!(tree.row_has_changes("mod.txt", false));
        assert!(tree.row_has_changes("new.txt", false));
        assert!(tree.row_has_changes("gone.txt", false));
        assert!(!tree.row_has_changes("clean.txt", false));
        assert!(!tree.row_has_changes("ignored.txt", false));
        assert!(tree.row_has_changes("virtual.txt", true));
        let request =
            Tree::viewer_diff_request("/repo/mod.txt".into(), "mod.txt".into(), tree.diff_base());
        assert!(request.diff);
        assert_eq!(request.diff_base.as_deref(), Some("mb123"));
        assert_eq!(request.path.as_deref(), Some("/repo/mod.txt"));
    }

    fn sample_repo_tree(
        branch_mode: bool,
        rows: Vec<TreeRow>,
        selection: Option<String>,
        files: BTreeMap<String, StatusEntry>,
    ) -> Tree {
        Tree {
            id: "block:tree".into(),
            session_id: "session:1".into(),
            root: "/repo".into(),
            selection,
            expanded: BTreeSet::new(),
            rows,
            truncated: false,
            loading: false,
            scan_error: None,
            scan_wanted: 0,
            scan_expanded: BTreeSet::new(),
            scan_deleted: Vec::new(),
            status: StatusReport {
                is_repo: true,
                base: Some("main".into()),
                merge_base: Some("mb123".into()),
                files,
                ..StatusReport::default()
            },
            status_loading: false,
            status_wanted: 0,
            show_ignored: true,
            changes_only: false,
            branch_mode,
            changes_before_branch: false,
            icons_enabled: true,
            thumbnails_enabled: false,
            message: None,
            finder: None,
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
            imaging_epoch: 0,
            image_jobs: imaging::Jobs::new(0),
            next_image_generation: 0,
            thumbnail: None,
            room: None,
            shown: true,
            closed: false,
        }
    }

    #[test]
    fn open_requests_carry_branch_base_and_clear_it_when_branch_mode_is_off() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let row = TreeRow {
            path: "/repo/mod.txt".into(),
            name: "mod.txt".into(),
            kind: "file".into(),
            depth: 0,
            expanded: false,
            deleted: false,
        };
        let mut tree = sample_repo_tree(
            true,
            vec![row.clone()],
            Some("/repo/mod.txt".into()),
            BTreeMap::from([(
                "mod.txt".into(),
                StatusEntry {
                    kind: StatusKind::Modified,
                    code: " M".into(),
                },
            )]),
        );

        let opened = tree.open_request(
            Some("/repo/mod.txt".into()),
            Some("mod.txt".into()),
            None,
            "open",
            false,
            false,
            true,
        );
        assert_eq!(opened.diff_base.as_deref(), Some("mb123"));
        assert_eq!(panel::open_args(&opened)["diff_base"], "mb123");

        let preview = ViewerRequest::preview(
            "/repo/mod.txt".into(),
            Some("mod.txt".into()),
            tree.diff_base(),
        );
        assert_eq!(panel::open_args(&preview)["diff_base"], "mb123");

        let activated = tree.activate_file_request(row.clone()).unwrap();
        assert_eq!(activated.diff_base.as_deref(), Some("mb123"));
        assert_eq!(panel::open_args(&activated)["diff_base"], "mb123");

        let selected = tree.open_selected_request(true).unwrap();
        assert_eq!(selected.diff_base.as_deref(), Some("mb123"));
        assert_eq!(panel::open_args(&selected)["diff_base"], "mb123");

        tree.branch_mode = false;
        let opened = tree.open_request(
            Some("/repo/mod.txt".into()),
            Some("mod.txt".into()),
            None,
            "open",
            false,
            false,
            true,
        );
        assert_eq!(opened.diff_base, None);
        let args = panel::open_args(&opened);
        assert!(args.as_object().unwrap().contains_key("diff_base"));
        assert_eq!(args["diff_base"], "");

        let preview = ViewerRequest::preview("/repo/mod.txt".into(), None, tree.diff_base());
        let args = panel::open_args(&preview);
        assert!(args.as_object().unwrap().contains_key("diff_base"));
        assert_eq!(args["diff_base"], "");

        let selected = tree.open_selected_request(true).unwrap();
        assert_eq!(selected.diff_base, None);
        assert!(
            panel::open_args(&selected)
                .as_object()
                .unwrap()
                .contains_key("diff_base")
        );
    }

    #[test]
    fn deleted_ghost_rows_are_refused_with_a_message() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let deleted = TreeRow {
            path: "/repo/gone.txt".into(),
            name: "gone.txt".into(),
            kind: "file".into(),
            depth: 0,
            expanded: false,
            deleted: true,
        };
        let mut tree = sample_repo_tree(
            false,
            vec![deleted.clone()],
            Some("/repo/gone.txt".into()),
            BTreeMap::new(),
        );

        assert!(tree.activate_file_request(deleted).is_none());
        assert_eq!(tree.message.as_deref(), Some("file is deleted"));
        assert_eq!(tree.selection.as_deref(), Some("/repo/gone.txt"));

        tree.message = None;
        assert!(tree.open_selected_request(true).is_none());
        assert_eq!(tree.message.as_deref(), Some("file is deleted"));

        let kept = TreeRow {
            path: "/repo/kept.txt".into(),
            name: "kept.txt".into(),
            kind: "file".into(),
            depth: 0,
            expanded: false,
            deleted: false,
        };
        tree.rows = vec![kept.clone()];
        tree.selection = Some("/repo/kept.txt".into());
        tree.message = None;
        let request = tree.activate_file_request(kept).unwrap();
        assert_eq!(request.path.as_deref(), Some("/repo/kept.txt"));
        assert_eq!(tree.message, None);
        let request = tree.open_selected_request(true).unwrap();
        assert_eq!(request.path.as_deref(), Some("/repo/kept.txt"));
    }

    fn draw_row_buffer(tree: &Tree, row: &TreeRow, selected: bool, width: u16) -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, width, 1));
        tree.draw_row(&mut buffer, 0, row, selected);
        buffer
    }

    fn file_row(path: &str, name: &str, depth: usize) -> TreeRow {
        TreeRow {
            path: path.into(),
            name: name.into(),
            kind: "file".into(),
            depth,
            expanded: false,
            deleted: false,
        }
    }

    fn dir_row(path: &str, name: &str, depth: usize, expanded: bool) -> TreeRow {
        TreeRow {
            path: path.into(),
            name: name.into(),
            kind: "directory".into(),
            depth,
            expanded,
            deleted: false,
        }
    }

    #[test]
    fn renders_file_icons_and_respects_icons_option() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let row = file_row("/repo/main.rs", "main.rs", 0);
        let (glyph, rgb) = icons::icon_for("main.rs", false, false).unwrap();
        let mut tree = sample_repo_tree(false, vec![row.clone()], None, BTreeMap::new());
        let on = draw_row_buffer(&tree, &row, false, 24);
        assert_eq!(
            rex_block::screen::text(&on)[0],
            format!("   {glyph} main.rs")
        );
        let icon_cell = on.cell((3, 0)).unwrap();
        assert_eq!(icon_cell.symbol(), glyph);
        assert_eq!(icon_cell.fg, Color::Rgb(rgb.0, rgb.1, rgb.2));
        assert!(!icon_cell.modifier.contains(Modifier::REVERSED));
        assert_eq!(on.cell((5, 0)).unwrap().symbol(), "m");

        tree.icons_enabled = false;
        let off = draw_row_buffer(&tree, &row, false, 24);
        assert_eq!(rex_block::screen::text(&off)[0], "   main.rs");
        assert_eq!(off.cell((3, 0)).unwrap().symbol(), "m");
    }

    #[test]
    fn renders_folder_icons_for_closed_open_and_nested_rows() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let closed = dir_row("/repo/src", "src", 0, false);
        let open = dir_row("/repo/src", "src", 0, true);
        let nested = file_row("/repo/src/lib.rs", "lib.rs", 1);
        let tree = sample_repo_tree(
            false,
            vec![closed.clone(), open.clone(), nested.clone()],
            None,
            BTreeMap::new(),
        );
        let (closed_glyph, closed_rgb) = icons::icon_for("src", true, false).unwrap();
        let (open_glyph, open_rgb) = icons::icon_for("src", true, true).unwrap();
        assert_ne!(closed_glyph, open_glyph);

        let closed_buf = draw_row_buffer(&tree, &closed, false, 24);
        assert_eq!(
            rex_block::screen::text(&closed_buf)[0],
            format!(" ▸ {closed_glyph} src/")
        );
        let closed_cell = closed_buf.cell((3, 0)).unwrap();
        assert_eq!(closed_cell.symbol(), closed_glyph);
        assert_eq!(
            closed_cell.fg,
            Color::Rgb(closed_rgb.0, closed_rgb.1, closed_rgb.2)
        );

        let open_buf = draw_row_buffer(&tree, &open, false, 24);
        assert_eq!(
            rex_block::screen::text(&open_buf)[0],
            format!(" ▾ {open_glyph} src/")
        );
        let open_cell = open_buf.cell((3, 0)).unwrap();
        assert_eq!(open_cell.symbol(), open_glyph);
        assert_eq!(
            open_cell.fg,
            Color::Rgb(open_rgb.0, open_rgb.1, open_rgb.2)
        );

        let (file_glyph, _) = icons::icon_for("lib.rs", false, false).unwrap();
        let nested_buf = draw_row_buffer(&tree, &nested, false, 30);
        assert_eq!(
            rex_block::screen::text(&nested_buf)[0],
            format!("     {file_glyph} lib.rs")
        );
        assert_eq!(nested_buf.cell((5, 0)).unwrap().symbol(), file_glyph);
    }

    #[test]
    fn selected_and_status_rows_keep_icon_rgb_and_selection_modifiers() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let row = file_row("/repo/main.rs", "main.rs", 0);
        let (glyph, rgb) = icons::icon_for("main.rs", false, false).unwrap();
        let files = BTreeMap::from([(
            "main.rs".into(),
            StatusEntry {
                kind: StatusKind::Modified,
                code: " M".into(),
            },
        )]);
        let tree = sample_repo_tree(false, vec![row.clone()], None, files);

        let plain = draw_row_buffer(&tree, &row, false, 24);
        let line = &rex_block::screen::text(&plain)[0];
        assert!(line.starts_with(&format!("   {glyph} main.rs")), "{line:?}");
        assert!(line.ends_with('M'), "{line:?}");
        let icon = plain.cell((3, 0)).unwrap();
        assert_eq!(icon.fg, Color::Rgb(rgb.0, rgb.1, rgb.2));
        assert!(!icon.modifier.contains(Modifier::REVERSED));
        let name = plain.cell((5, 0)).unwrap();
        assert_eq!(name.fg, Color::Yellow);
        let code = plain.cell((22, 0)).unwrap();
        assert_eq!(code.symbol(), "M");
        assert_eq!(code.fg, Color::Yellow);

        let selected = draw_row_buffer(&tree, &row, true, 24);
        let icon = selected.cell((3, 0)).unwrap();
        assert_eq!(icon.fg, Color::Rgb(rgb.0, rgb.1, rgb.2));
        assert!(
            icon.modifier
                .contains(Modifier::REVERSED | Modifier::BOLD)
        );
        let name = selected.cell((5, 0)).unwrap();
        assert_eq!(name.fg, Color::Yellow);
        assert!(
            name.modifier
                .contains(Modifier::REVERSED | Modifier::BOLD)
        );
    }

    #[test]
    fn renders_dockerfile_prefix_and_case_sensitive_fallback() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let docker_glyph = icons::icon_for("Dockerfile", false, false).unwrap().0;
        let tree = sample_repo_tree(false, Vec::new(), None, BTreeMap::new());
        for name in ["Dockerfile", "Dockerfile.dev", "Dockerfile.prod"] {
            let row = file_row(&format!("/repo/{name}"), name, 0);
            let buffer = draw_row_buffer(&tree, &row, false, 30);
            let icon = buffer.cell((3, 0)).unwrap();
            assert_eq!(icon.symbol(), docker_glyph, "{name}");
            assert_eq!(icon.fg, Color::Rgb(47, 150, 216), "{name}");
        }
        for name in ["dockerfile", "dockerfile.dev"] {
            let row = file_row(&format!("/repo/{name}"), name, 0);
            let buffer = draw_row_buffer(&tree, &row, false, 30);
            let icon = buffer.cell((3, 0)).unwrap();
            assert_ne!(icon.symbol(), docker_glyph, "{name}");
            assert_eq!(icon.fg, Color::Rgb(140, 140, 140), "{name}");
        }
    }

    #[test]
    fn finder_icons_shift_highlights_and_preserve_selection() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = dir_row("/repo/src", "src", 0, false);
        let file = file_row("/repo/src/main.rs", "main.rs", 1);
        let mut tree = sample_repo_tree(false, vec![dir, file], None, BTreeMap::new());
        tree.finder = Some(Finder {
            query: "main".into(),
            selected: 0,
        });
        let hits = tree.finder_hits();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].positions, vec![4, 5, 6, 7]);

        let (glyph, rgb) = icons::icon_for("main.rs", false, false).unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 30, 7));
        tree.draw_finder(&mut buffer);
        let lines = rex_block::screen::text(&buffer);
        assert_eq!(lines[2], format!(" {glyph} src/main.rs"));
        let icon = buffer.cell((1, 2)).unwrap();
        assert_eq!(icon.symbol(), glyph);
        assert_eq!(icon.fg, Color::Rgb(rgb.0, rgb.1, rgb.2));
        assert!(icon.modifier.contains(Modifier::REVERSED | Modifier::BOLD));

        // Highlight positions start after the leading space, icon and spacer.
        for x in 7..=10u16 {
            let cell = buffer.cell((x, 2)).unwrap();
            assert!(cell.modifier.contains(Modifier::UNDERLINED), "x={x}");
            assert!(
                cell.modifier
                    .contains(Modifier::REVERSED | Modifier::BOLD),
                "x={x}"
            );
        }
        let slash = buffer.cell((6, 2)).unwrap();
        assert_eq!(slash.symbol(), "/");
        assert!(!slash.modifier.contains(Modifier::UNDERLINED));
        assert!(
            slash
                .modifier
                .contains(Modifier::REVERSED | Modifier::BOLD)
        );

        tree.icons_enabled = false;
        let mut off = Buffer::empty(Rect::new(0, 0, 30, 7));
        tree.draw_finder(&mut off);
        let lines = rex_block::screen::text(&off);
        assert_eq!(lines[2], " src/main.rs");
        for x in 5..=8u16 {
            assert!(
                off.cell((x, 2))
                    .unwrap()
                    .modifier
                    .contains(Modifier::UNDERLINED),
                "x={x}"
            );
        }
        assert!(
            !off.cell((4, 2))
                .unwrap()
                .modifier
                .contains(Modifier::UNDERLINED)
        );
    }

    #[test]
    fn icon_width_reduces_name_room_before_status_code() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let row = file_row(
            "/repo/abcdefghijklmnop.txt",
            "abcdefghijklmnop.txt",
            0,
        );
        let (glyph, _) = icons::icon_for("abcdefghijklmnop.txt", false, false).unwrap();
        let files = BTreeMap::from([(
            "abcdefghijklmnop.txt".into(),
            StatusEntry {
                kind: StatusKind::Modified,
                code: " M".into(),
            },
        )]);
        let tree = sample_repo_tree(false, vec![row.clone()], None, files);
        let buffer = draw_row_buffer(&tree, &row, false, 14);
        let line = &rex_block::screen::text(&buffer)[0];
        assert_eq!(line, &format!("   {glyph} abcd…  M"));
        assert_eq!(buffer.cell((3, 0)).unwrap().symbol(), glyph);
        assert_eq!(buffer.cell((9, 0)).unwrap().symbol(), "…");
        assert_eq!(buffer.cell((12, 0)).unwrap().symbol(), "M");
    }

    #[test]
    fn row_clipping_is_safe_across_widths() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let row = file_row(
            "/repo/very-long-file-name.rs",
            "very-long-file-name.rs",
            0,
        );
        let files = BTreeMap::from([(
            "very-long-file-name.rs".into(),
            StatusEntry {
                kind: StatusKind::Modified,
                code: " M".into(),
            },
        )]);
        let tree = sample_repo_tree(false, vec![row.clone()], None, files);
        for width in 1..=32u16 {
            for selected in [false, true] {
                let buffer = draw_row_buffer(&tree, &row, selected, width);
                let line = &rex_block::screen::text(&buffer)[0];
                assert!(
                    text_width(line) <= width as usize,
                    "width={width} selected={selected} line={line:?}"
                );
                for x in 0..width {
                    assert!(buffer.cell((x, 0)).is_some());
                }
            }
        }
        // A narrow row clips the prefix itself rather than overflowing.
        let no_code = sample_repo_tree(false, vec![row.clone()], None, BTreeMap::new());
        let three = draw_row_buffer(&no_code, &row, false, 3);
        assert_eq!(rex_block::screen::text(&three)[0], " …");
        let five = draw_row_buffer(&no_code, &row, false, 5);
        let (glyph, _) = icons::icon_for("very-long-file-name.rs", false, false).unwrap();
        assert_eq!(rex_block::screen::text(&five)[0], format!("   {glyph}"));

        // Display width is used for wide characters too.
        let wide_row = file_row("/repo/日本語.txt", "日本語.txt", 0);
        let wide_tree = sample_repo_tree(false, vec![wide_row.clone()], None, BTreeMap::new());
        for width in 1..=16u16 {
            let buffer = draw_row_buffer(&wide_tree, &wide_row, false, width);
            let line = &rex_block::screen::text(&buffer)[0];
            assert!(
                text_width(line) <= width as usize,
                "width={width} line={line:?}"
            );
        }
    }

    fn preview_room() -> Room {
        Room {
            columns: 120,
            rows: 30,
            cell_width: 8,
            cell_height: 16,
        }
    }

    fn sample_meta() -> imaging::Meta {
        imaging::Meta {
            format: "png".into(),
            width: 2,
            height: 1,
            frames: 1,
            animated: false,
            bytes: 69,
        }
    }

    fn rendered_preview(width: u32, height: u32, pixel: [u8; 4]) -> Arc<imaging::GraphicRendered> {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            rgba.extend_from_slice(&pixel);
        }
        let rgba = Arc::new(rgba);
        Arc::new(imaging::GraphicRendered {
            meta: sample_meta(),
            width,
            height,
            rgba: rgba.clone(),
            frames: Arc::new(vec![imaging::GraphicFrame { rgba, delay_ms: 0 }]),
        })
    }

    fn graphic_outcome(
        epoch: u64,
        seq: u64,
        stream: u64,
        generation: u64,
        result: Result<Arc<imaging::GraphicRendered>, String>,
    ) -> imaging::GraphicOutcome {
        imaging::GraphicOutcome {
            epoch,
            seq,
            stream,
            generation,
            result,
        }
    }

    fn thumbnail_tree(status: preview::ThumbnailStatus) -> Tree {
        let room = preview_room();
        let rows = vec![
            file_row("/repo/shot.png", "shot.png", 0),
            file_row("/repo/notes.txt", "notes.txt", 0),
        ];
        let mut tree = sample_repo_tree(
            false,
            rows,
            Some("/repo/shot.png".into()),
            BTreeMap::new(),
        );
        tree.thumbnails_enabled = true;
        tree.room = Some(room);
        tree.imaging_epoch = 7;
        let layout = preview::layout(room).unwrap();
        let (width, height) = preview::pixel_box(layout, room);
        let loading = matches!(status, preview::ThumbnailStatus::Loading);
        tree.thumbnail = Some(preview::ThumbnailState {
            path: "/repo/shot.png".into(),
            width,
            height,
            stamp: None,
            generation: 5,
            seq: loading.then_some(9),
            status,
            retry_due: None,
        });
        tree
    }

    #[test]
    fn thumbnail_outcomes_accept_only_current_epoch_stream_generation_and_seq() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let room = preview_room();
        let tree = thumbnail_tree(preview::ThumbnailStatus::Loading);
        let layout = preview::layout(room).unwrap();
        let (width, height) = preview::pixel_box(layout, room);
        let rendered = rendered_preview(width, height, [10, 20, 30, 255]);

        let mut tree = tree;
        for outcome in [
            graphic_outcome(6, 9, 0, 5, Ok(rendered.clone())),
            graphic_outcome(7, 9, 1, 5, Ok(rendered.clone())),
            graphic_outcome(7, 8, 0, 5, Ok(rendered.clone())),
            graphic_outcome(7, 9, 0, 4, Ok(rendered.clone())),
        ] {
            assert!(!tree.apply_thumbnail_outcome(outcome));
            let state = tree.thumbnail.as_ref().unwrap();
            assert!(matches!(state.status, preview::ThumbnailStatus::Loading));
            assert_eq!(state.seq, Some(9));
            assert!(tree.graphics(room).is_none());
        }
        assert!(tree.apply_thumbnail_outcome(graphic_outcome(
            7,
            9,
            0,
            5,
            Ok(rendered.clone()),
        )));
        let graphics = tree.graphics(room).expect("ready graphics");
        assert_eq!(graphics.images.len(), 1);
        assert_eq!(graphics.images[0].id, 0);
        assert_eq!(graphics.images[0].version, 5);
        assert_eq!(
            (graphics.images[0].width, graphics.images[0].height),
            (width, height)
        );
        assert_eq!(graphics.images[0].rgba, rendered.rgba);
        assert_eq!(graphics.placements.len(), 1);
        assert_eq!(graphics.placements[0].image, 0);
        assert_eq!(graphics.placements[0].placement, 0);
        assert_eq!(
            graphics.placements[0].area,
            Rect::new(layout.thumb_x, layout.thumb_y, layout.pane_cols, layout.thumb_rows)
        );
        assert_eq!(graphics.placements[0].z, -1);
        // The consumed request is stale on a repeated outcome.
        assert!(!tree.apply_thumbnail_outcome(graphic_outcome(
            7,
            9,
            0,
            5,
            Ok(rendered.clone()),
        )));
        // A different room box does not match the ready render.
        assert!(
            tree.graphics(Room {
                columns: 110,
                rows: 28,
                ..room
            })
            .is_none()
        );
        tree.selection = Some("/repo/notes.txt".into());
        assert!(tree.graphics(room).is_none());
        tree.selection = Some("/repo/shot.png".into());

        // A mismatched render size becomes an error, never graphics.
        {
            let state = tree.thumbnail.as_mut().unwrap();
            state.generation = 6;
            state.seq = Some(10);
            state.status = preview::ThumbnailStatus::Loading;
        }
        let small = rendered_preview(width - 8, height, [1, 2, 3, 255]);
        assert!(tree.apply_thumbnail_outcome(graphic_outcome(7, 10, 0, 6, Ok(small))));
        assert!(matches!(
            tree.thumbnail.as_ref().unwrap().status,
            preview::ThumbnailStatus::Error(_)
        ));
        assert!(tree.graphics(room).is_none());

        // A decode error becomes placeholder text and clears graphics.
        {
            let state = tree.thumbnail.as_mut().unwrap();
            state.generation = 7;
            state.seq = Some(11);
            state.status = preview::ThumbnailStatus::Loading;
        }
        assert!(tree.apply_thumbnail_outcome(graphic_outcome(
            7,
            11,
            0,
            7,
            Err("boom".into()),
        )));
        let state = tree.thumbnail.as_ref().unwrap();
        assert!(matches!(&state.status, preview::ThumbnailStatus::Error(message) if message == "boom"));
        assert!(state.retry_due.is_none());
        assert!(tree.graphics(room).is_none());

        // Superseded is never a user error and schedules a retry.
        {
            let state = tree.thumbnail.as_mut().unwrap();
            state.generation = 8;
            state.seq = Some(12);
            state.status = preview::ThumbnailStatus::Loading;
        }
        assert!(!tree.apply_thumbnail_outcome(graphic_outcome(
            7,
            12,
            0,
            8,
            Err("superseded".into()),
        )));
        let state = tree.thumbnail.as_ref().unwrap();
        assert!(matches!(state.status, preview::ThumbnailStatus::Loading));
        assert_eq!(state.seq, None);
        assert!(state.retry_due.is_some());

        // No thumbnail state ignores late outcomes.
        tree.thumbnail = None;
        assert!(!tree.apply_thumbnail_outcome(graphic_outcome(
            7,
            13,
            0,
            9,
            Err("late".into()),
        )));
        assert!(tree.graphics(room).is_none());
    }

    #[test]
    fn draw_and_screen_show_preview_text_with_blank_placement_cells() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let room = preview_room();
        let layout = preview::layout(room).unwrap();
        let (width, height) = preview::pixel_box(layout, room);
        let mut tree = thumbnail_tree(preview::ThumbnailStatus::Ready(rendered_preview(
            width, height, [10, 20, 30, 255],
        )));
        tree.root = format!("/{}", "long".repeat(100));

        let mut buffer = Buffer::empty(Rect::new(0, 0, room.columns, room.rows));
        tree.draw(&mut buffer);
        let lines = rex_block::screen::text(&buffer);
        assert!(lines[1].contains("shot.png"), "{:?}", lines[1]);
        // The preview is a bottom panel with a full-width horizontal separator
        // and a caption row below it.
        for x in 0..room.columns {
            assert_eq!(
                buffer.cell((x, layout.separator_y)).unwrap().symbol(),
                "─",
                "separator should span the full width at x={x}"
            );
        }
        assert!(lines[layout.caption_y as usize].contains("shot.png"));
        // Header remains full width above the panel.
        assert!(lines[0].contains("long"), "{:?}", lines[0]);
        let cell = buffer.cell((layout.thumb_x, layout.thumb_y)).unwrap();
        assert_eq!(cell.symbol(), " ");
        assert_eq!(cell.fg, Color::Reset);
        assert_eq!(cell.bg, Color::Reset);
        assert_eq!(cell.modifier, Modifier::empty());
        assert!(!cell.modifier.contains(Modifier::REVERSED));

        let mut screen = Buffer::empty(Rect::new(0, 0, room.columns, room.rows));
        tree.draw_screen(&mut screen);
        let text = rex_block::screen::text(&screen).join("\n");
        assert!(text.contains("shot.png"), "{text}");
        assert!(text.contains("2x1 png 1 frame"), "{text}");
        assert!(text.contains(&format!("{width}x{height} px")), "{text}");

        // draw_room uses the passed room; draw uses the stored room.
        let mut passed = Buffer::empty(Rect::new(0, 0, room.columns, room.rows));
        tree.room = None;
        tree.draw_room(&mut passed, room);
        assert_eq!(
            passed.cell((0, layout.separator_y)).unwrap().symbol(),
            "─"
        );
        let mut stored = Buffer::empty(Rect::new(0, 0, room.columns, room.rows));
        tree.draw(&mut stored);
        assert_ne!(
            stored.cell((0, layout.separator_y)).unwrap().symbol(),
            "─"
        );

        let loading = thumbnail_tree(preview::ThumbnailStatus::Loading);
        let mut loading_buffer = Buffer::empty(Rect::new(0, 0, room.columns, room.rows));
        loading.draw(&mut loading_buffer);
        let loading_text = rex_block::screen::text(&loading_buffer).join("\n");
        assert!(loading_text.contains("Loading…"), "{loading_text}");

        let mut error = thumbnail_tree(preview::ThumbnailStatus::Error("boom".into()));
        error.room = Some(room);
        let mut error_buffer = Buffer::empty(Rect::new(0, 0, room.columns, room.rows));
        error.draw(&mut error_buffer);
        let error_text = rex_block::screen::text(&error_buffer).join("\n");
        assert!(error_text.contains("error: boom"), "{error_text}");
    }

    #[test]
    fn narrow_rooms_zero_cells_and_disabled_option_hide_the_preview() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let room = preview_room();
        let layout = preview::layout(room).unwrap();
        let (width, height) = preview::pixel_box(layout, room);
        let mut tree = thumbnail_tree(preview::ThumbnailStatus::Ready(rendered_preview(
            width, height, [10, 20, 30, 255],
        )));
        for hidden in [
            Room {
                columns: 15,
                rows: 30,
                ..room
            },
            Room {
                columns: 16,
                rows: 11,
                ..room
            },
            Room {
                columns: 120,
                rows: 30,
                cell_width: 0,
                cell_height: 16,
            },
            Room {
                columns: 120,
                rows: 30,
                cell_width: 8,
                cell_height: 0,
            },
        ] {
            assert!(preview::layout(hidden).is_none());
            assert!(tree.graphics(hidden).is_none());
            tree.room = Some(hidden);
            let mut buffer = Buffer::empty(Rect::new(0, 0, hidden.columns, hidden.rows));
            tree.draw(&mut buffer);
            let text = rex_block::screen::text(&buffer).join("\n");
            assert!(!text.contains('─'), "{text}");
            if hidden.columns >= 8 {
                assert!(text.contains("shot.png"), "{text}");
            }
        }
        tree.room = Some(room);
        tree.thumbnails_enabled = false;
        assert!(tree.graphics(room).is_none());
        let mut buffer = Buffer::empty(Rect::new(0, 0, room.columns, room.rows));
        tree.draw(&mut buffer);
        assert!(!rex_block::screen::text(&buffer).join("\n").contains('─'));
    }

    #[test]
    fn drop_unregisters_imaging_jobs() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let id = format!("block:tree-drop-{}", std::process::id());
        let epoch = imaging::register(&id);
        let mut tree = sample_repo_tree(false, Vec::new(), None, BTreeMap::new());
        tree.id = id.clone();
        tree.imaging_epoch = epoch;
        tree.image_jobs = imaging::Jobs::new(epoch);
        drop(tree);
        let source = imaging::GraphicSource::Bytes {
            key: "after-drop".into(),
            bytes: Arc::new(vec![0]),
        };
        let mut jobs = imaging::Jobs::new(epoch);
        assert!(jobs.submit_graphic(&id, 0, 1, &source, 2, 2).is_none());
    }

    fn image_test_dir(tag: &str) -> std::path::PathBuf {
        let dir = env::temp_dir().join(format!(
            "rex-anix-tree-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_test_png(path: &Path, width: u32, height: u32, rgb: [u8; 3]) {
        let mut bytes = Vec::with_capacity((width * height * 3) as usize);
        for _ in 0..width * height {
            bytes.extend_from_slice(&rgb);
        }
        image::save_buffer(path, &bytes, width, height, image::ColorType::Rgb8).unwrap();
    }

    fn set_test_mtime(path: &Path, secs: u64) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }

    fn seen_pixel(image: &rex_block::testing::SeenImage, x: u32, y: u32) -> [u8; 4] {
        let index = ((y * image.width + x) as usize) * 4;
        [
            image.rgba[index],
            image.rgba[index + 1],
            image.rgba[index + 2],
            image.rgba[index + 3],
        ]
    }

    #[test]
    fn wide_room_previews_selected_image_and_follows_resize_selection_and_room_changes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = TREE_IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = image_test_dir("preview");
        write_test_png(&dir.join("a.png"), 2, 2, [220, 30, 30]);
        write_test_png(&dir.join("b.png"), 1, 1, [30, 200, 60]);
        fs::write(dir.join("notes.txt"), "notes").unwrap();
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(120, 30);
        pane.wait(|pane| pane.graphics().is_some());
        let seen = pane.graphics().unwrap();
        assert_eq!(seen.images.len(), 1);
        assert_eq!((seen.images[0].width, seen.images[0].height), (960, 96));
        assert_eq!(seen_pixel(&seen.images[0], 480, 48), [220, 30, 30, 255]);
        assert_eq!(seen.placements.len(), 1);
        assert_eq!(seen.placements[0].area, Rect::new(0, 23, 120, 6));
        assert_eq!(seen.placements[0].z, -1);
        assert!(pane.text().contains('─'));
        let screen = pane
            .call("screen", json!({"columns": 120, "rows": 30}))
            .expect("screen RPC");
        let screen_text = screen["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen_text.contains("a.png"), "{screen_text}");
        assert!(screen_text.contains("2x2 png 1 frame"), "{screen_text}");
        assert!(screen_text.contains("960x96 px"), "{screen_text}");

        let before = pane.graphics_commands().len();
        pane.resize(110, 28);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|seen| {
                seen.placements.len() == 1
                    && seen.placements[0].area == Rect::new(0, 21, 110, 6)
                    && seen.images.len() == 1
                    && (seen.images[0].width, seen.images[0].height) == (880, 96)
            })
        });
        let resized = pane.graphics().unwrap();
        assert_eq!(seen_pixel(&resized.images[0], 440, 48), [220, 30, 30, 255]);
        let commands = pane.graphics_commands();
        assert!(
            commands[before..]
                .iter()
                .any(|command| command.keys.starts_with("a=t,")),
            "resize should upload a newly rendered box"
        );

        let before = pane.graphics_commands().len();
        let old_wire = resized.images[0].id;
        pane.key("j");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|seen| {
                seen.images.len() == 1
                    && seen.images[0].id != old_wire
                    && seen_pixel(&seen.images[0], 440, 48) == [30, 200, 60, 255]
            })
        });
        let changed = pane.graphics().unwrap();
        assert_eq!(changed.placements.len(), 1);
        assert_eq!(changed.placements[0].area, Rect::new(0, 21, 110, 6));
        assert!(pane.text().contains("b.png"));
        let commands = pane.graphics_commands();
        assert!(
            commands[before..]
                .iter()
                .any(|command| command.keys == format!("a=d,d=I,i={old_wire},q=1"))
                || commands[before..]
                    .iter()
                    .any(|command| command.keys.starts_with("a=d,")),
            "the replaced image should be deleted"
        );

        pane.key("j");
        pane.wait(|pane| pane.graphics().is_none());
        assert!(!pane.text().contains('─'), "{}", pane.text());

        pane.key("k");
        pane.wait(|pane| pane.graphics().is_some());
        pane.resize(80, 11);
        pane.wait(|pane| pane.graphics().is_none());
        assert!(!pane.text().contains('─'));
        pane.resize(120, 30);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|seen| {
                seen.placements.len() == 1 && seen.placements[0].area == Rect::new(0, 23, 120, 6)
            })
        });
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn finder_and_changes_filter_sync_the_thumbnail_preview() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = TREE_IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = image_test_dir("finder");
        write_test_png(&dir.join("only.png"), 1, 1, [200, 100, 20]);
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(120, 30);
        pane.wait(|pane| pane.graphics().is_some());

        pane.key("/");
        pane.wait(|pane| pane.graphics().is_none() && pane.text().contains("Go to file"));
        assert!(!pane.text().contains('─'));
        pane.key("escape");
        pane.wait(|pane| pane.graphics().is_some());

        pane.key("c");
        pane.wait(|pane| pane.graphics().is_none() && pane.text().contains("changes only"));
        pane.key("c");
        pane.wait(|pane| pane.graphics().is_some());
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn decode_error_shows_placeholder_text_without_graphics() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = TREE_IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = image_test_dir("error");
        fs::write(dir.join("bad.png"), b"not an image at all").unwrap();
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(120, 30);
        pane.wait(|pane| pane.text().contains("bad.png") && pane.text().contains("error:"));
        assert!(pane.graphics().is_none());
        assert!(pane.text().contains('─'));
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumbnail_refreshes_on_stamp_change_but_not_on_plain_sync() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = TREE_IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = image_test_dir("stamp-refresh");
        let path = dir.join("pic.png");
        write_test_png(&path, 2, 2, [220, 30, 30]);
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(120, 30);
        pane.wait(|pane| pane.graphics().is_some());
        let first = pane.graphics().unwrap();
        assert_eq!(seen_pixel(&first.images[0], 480, 48), [220, 30, 30, 255]);
        let first_id = first.images[0].id;

        // Unchanged metadata: ordinary calls, keys, wheel and same-box resize
        // syncs do not resubmit a ready thumbnail.
        pane.call("selected", json!({})).expect("selected RPC");
        pane.key("j");
        pane.scroll(1, 4, 5);
        pane.resize(120, 30);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let same = pane.graphics().unwrap();
        assert_eq!(same.images[0].id, first_id);
        assert_eq!(seen_pixel(&same.images[0], 480, 48), [220, 30, 30, 255]);

        // Rewriting the same path with a changed stamp resubmits at the same
        // pixel box and uploads a new rendered version/image id.
        write_test_png(&path, 2, 2, [30, 90, 210]);
        set_test_mtime(&path, 1_700_000_123);
        pane.call("selected", json!({})).expect("selected RPC");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|seen| {
                seen.images.len() == 1
                    && seen.images[0].id != first_id
                    && seen_pixel(&seen.images[0], 480, 48) == [30, 90, 210, 255]
            })
        });
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn explicit_refresh_invalidates_a_ready_thumbnail_without_a_stamp_change() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = TREE_IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = image_test_dir("refresh-thumb");
        let path = dir.join("pic.png");
        write_test_png(&path, 2, 2, [180, 40, 60]);
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(120, 30);
        pane.wait(|pane| pane.graphics().is_some());
        let first_id = pane.graphics().unwrap().images[0].id;

        // `r` clears the state so the same path/box/stamp gets a fresh
        // generation and rendered version.
        pane.key("r");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|seen| {
                seen.images.len() == 1
                    && seen.images[0].id != first_id
                    && seen_pixel(&seen.images[0], 480, 48) == [180, 40, 60, 255]
            })
        });
        let second_id = pane.graphics().unwrap().images[0].id;

        // The explicit refresh method behaves the same way.
        pane.call("refresh", json!({})).expect("refresh RPC");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|seen| {
                seen.images.len() == 1
                    && seen.images[0].id != second_id
                    && seen_pixel(&seen.images[0], 480, 48) == [180, 40, 60, 255]
            })
        });
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_thumbnail_retries_after_refresh_once_file_is_fixed() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = TREE_IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = image_test_dir("error-retry");
        let path = dir.join("bad.png");
        fs::write(&path, b"not an image at all").unwrap();
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(120, 30);
        pane.wait(|pane| pane.text().contains("bad.png") && pane.text().contains("error:"));
        assert!(pane.graphics().is_none());
        assert!(pane.text().contains('─'));

        // A plain sync with the same broken file stays a terminal error.
        pane.call("selected", json!({})).expect("selected RPC");
        std::thread::sleep(std::time::Duration::from_millis(120));
        assert!(pane.graphics().is_none());
        assert!(pane.text().contains("error:"));

        // Fix the file and press r: the invalidated state retries and succeeds.
        write_test_png(&path, 2, 2, [20, 190, 40]);
        set_test_mtime(&path, 1_700_000_456);
        pane.key("r");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|seen| {
                seen.images.len() == 1
                    && seen_pixel(&seen.images[0], 480, 48) == [20, 190, 40, 255]
            })
        });
        pane.wait(|pane| !pane.text().contains("error:"));
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_shows_terminal_metadata_error_until_file_returns() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = TREE_IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = image_test_dir("metadata-error");
        let path = dir.join("pic.png");
        write_test_png(&path, 2, 2, [60, 70, 80]);
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(120, 30);
        pane.wait(|pane| pane.graphics().is_some());

        fs::remove_file(&path).unwrap();
        pane.call("selected", json!({})).expect("selected RPC");
        pane.wait(|pane| pane.text().contains("error:") && pane.graphics().is_none());

        // Repeated syncs while metadata is unavailable stay terminal without
        // looping.
        pane.call("selected", json!({})).expect("selected RPC");
        std::thread::sleep(std::time::Duration::from_millis(120));
        assert!(pane.graphics().is_none());
        assert!(pane.text().contains("error:"));

        // Restoring the file changes the stamp and resubmits on the next sync.
        write_test_png(&path, 2, 2, [60, 70, 80]);
        set_test_mtime(&path, 1_700_000_789);
        pane.call("selected", json!({})).expect("selected RPC");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|seen| {
                seen.images.len() == 1
                    && seen_pixel(&seen.images[0], 480, 48) == [60, 70, 80, 255]
            })
        });
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    fn selected_name(pane: &rex_block::testing::Pane) -> String {
        pane.call("selected", json!({}))
            .ok()
            .and_then(|value| value["name"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    fn selected_path(pane: &rex_block::testing::Pane) -> String {
        pane.call("selected", json!({}))
            .ok()
            .and_then(|value| value["path"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    #[test]
    fn mouse_clicks_select_rows_activate_selected_directory_and_wheel_moves_by_three() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = image_test_dir("mouse-list");
        fs::create_dir(dir.join("folder")).unwrap();
        fs::write(dir.join("folder").join("inside.txt"), "inside").unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"] {
            fs::write(dir.join(name), name).unwrap();
        }
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(60, 20);
        pane.wait(|pane| {
            pane.text().contains("folder")
                && pane.text().contains("a.txt")
                && pane.text().contains("f.txt")
        });

        // Row 1 is the directory, rows 2..7 are a.txt..f.txt.
        pane.click(3, 2);
        pane.wait(|pane| selected_name(pane) == "a.txt");
        pane.click(3, 4);
        pane.wait(|pane| selected_name(pane) == "c.txt");

        // Clicking the already selected directory toggles expansion.
        pane.click(3, 1);
        pane.wait(|pane| selected_name(pane) == "folder");
        pane.click(3, 1);
        pane.wait(|pane| pane.text().contains("inside.txt"));
        let expanded = pane.call("selected", json!({})).unwrap();
        assert_eq!(expanded["name"], "folder");
        pane.click(3, 1);
        pane.wait(|pane| !pane.text().contains("inside.txt"));

        // Wheel moves by three rows in the normal list and clamps naturally.
        pane.scroll(1, 3, 5);
        pane.wait(|pane| selected_name(pane) == "c.txt");
        pane.scroll(-1, 3, 5);
        pane.wait(|pane| selected_name(pane) == "folder");

        // Header, footer and out-of-bounds clicks are ignored.
        let before = selected_path(&pane);
        pane.click(3, 0);
        pane.click(3, 19);
        pane.click(60, 2);
        pane.click(3, 2);
        pane.wait(|pane| selected_path(pane) == format!("{}/a.txt", dir.display()));
        assert_ne!(before, selected_path(&pane));
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mouse_finder_click_selects_and_chooses_the_clicked_hit() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = image_test_dir("mouse-finder-click");
        for name in ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"] {
            fs::create_dir(dir.join(name)).unwrap();
            fs::write(dir.join(name).join(format!("{name}_child.txt")), "child").unwrap();
        }
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(60, 20);
        pane.wait(|pane| pane.text().contains("zeta"));
        pane.key("/");
        pane.wait(|pane| pane.text().contains("Go to file"));

        // Header, query and footer clicks in finder mode do nothing.
        let before = selected_path(&pane);
        pane.click(4, 0);
        pane.click(4, 1);
        pane.click(4, 19);
        assert_eq!(selected_path(&pane), before);
        assert!(pane.text().contains("Go to file"));

        // Result rows start at y=2; clicking y=3 chooses hit index 1 (beta).
        pane.click(4, 3);
        pane.wait(|pane| {
            selected_name(pane) == "beta" && pane.text().contains("beta_child.txt")
        });
        assert!(!pane.text().contains("Go to file"));
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mouse_wheel_in_finder_adjusts_selection_by_three_and_clamps() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = image_test_dir("mouse-finder-wheel");
        for name in ["aa", "bb", "cc", "dd", "ee", "ff"] {
            fs::create_dir(dir.join(name)).unwrap();
            fs::write(dir.join(name).join(format!("{name}_child.txt")), "child").unwrap();
        }
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(60, 20);
        pane.wait(|pane| selected_name(pane) == "aa" && pane.text().contains("ee"));
        pane.key("/");
        pane.wait(|pane| pane.text().contains("Go to file"));

        // One wheel step moves 3 hits: down (+3), up (-3), down (+3) -> dd.
        pane.scroll(1, 4, 5);
        pane.scroll(-1, 4, 5);
        pane.scroll(1, 4, 5);
        pane.key("enter");
        pane.wait(|pane| {
            selected_name(pane) == "dd" && pane.text().contains("dd_child.txt")
        });

        // Up clamps at the first hit when starting from zero.
        pane.key("/");
        pane.wait(|pane| pane.text().contains("Go to file"));
        pane.scroll(-1, 4, 5);
        pane.key("enter");
        pane.wait(|pane| selected_name(pane) == "aa");
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn narrow_tree_room_renders_a_bottom_thumbnail_preview() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = TREE_IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = image_test_dir("narrow-preview");
        write_test_png(&dir.join("pic.png"), 4, 2, [180, 40, 60]);
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(36, 40);
        pane.wait(|pane| pane.graphics().is_some());

        let room = Room {
            columns: 36,
            rows: 40,
            cell_width: 8,
            cell_height: 16,
        };
        let layout = preview::layout(room).unwrap();
        let (width, height) = preview::pixel_box(layout, room);
        assert_eq!(layout.separator_y, 29);
        assert_eq!(layout.thumb_x, 0);
        assert_eq!(layout.thumb_y, 31);
        assert_eq!((width, height), (288, 128));
        let seen = pane.graphics().unwrap();
        assert_eq!(seen.images.len(), 1);
        assert_eq!((seen.images[0].width, seen.images[0].height), (288, 128));
        assert_eq!(seen_pixel(&seen.images[0], 144, 64), [180, 40, 60, 255]);
        assert_eq!(seen.placements.len(), 1);
        assert_eq!(seen.placements[0].area, Rect::new(0, 31, 36, 8));
        assert_eq!(seen.placements[0].z, -1);
        assert!(pane.text().contains('─'));
        assert!(pane.text().contains("pic.png"));
        let screen = pane
            .call("screen", json!({"columns": 36, "rows": 40}))
            .expect("screen RPC");
        let screen_text = screen["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen_text.contains("4x2 png 1 frame"), "{screen_text}");
        assert!(screen_text.contains("288x128 px"), "{screen_text}");
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mouse_clicks_use_preview_list_geometry_and_ignore_panel_rows() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = TREE_IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = image_test_dir("mouse-preview");
        write_test_png(&dir.join("pic.png"), 2, 2, [20, 180, 90]);
        fs::write(dir.join("notes.txt"), "notes").unwrap();
        let rex = test_rex();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.resize(36, 40);
        pane.wait(|pane| pane.text().contains("notes.txt") && pane.text().contains("pic.png"));

        // notes.txt sorts before pic.png: row 1 is notes, row 2 is the image.
        pane.click(2, 2);
        pane.wait(|pane| selected_name(pane) == "pic.png" && pane.graphics().is_some());
        pane.wait(|pane| pane.text().contains('─'));

        // With the bottom panel visible, row 1 is still the notes file.
        pane.click(2, 1);
        pane.wait(|pane| {
            selected_name(pane) == "notes.txt"
                && pane.graphics().is_none()
                && !pane.text().contains('─')
        });

        pane.click(2, 2);
        pane.wait(|pane| selected_name(pane) == "pic.png" && pane.graphics().is_some());
        let before = selected_path(&pane);
        let room = Room {
            columns: 36,
            rows: 40,
            cell_width: 8,
            cell_height: 16,
        };
        let layout = preview::layout(room).unwrap();
        // Clicks on the separator, thumbnail panel and footer do nothing.
        pane.click(2, layout.separator_y);
        pane.click(2, layout.thumb_y);
        pane.click(2, 39);
        pane.click(36, 2);
        assert_eq!(selected_path(&pane), before);
        // The list itself still responds above the separator.
        pane.click(2, 1);
        pane.wait(|pane| selected_name(pane) == "notes.txt");
        let _ = rex;
        let _ = fs::remove_dir_all(&dir);
    }

}
