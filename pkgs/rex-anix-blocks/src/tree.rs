//! com.winona.anix.tree: a file tree with git status that opens files in the
//! viewer and hands diffs to ttt.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::{Color, Modifier, Style};
use rex_block::ratatui::text::Span;
use rex_block::{Block, Cx, Error, Event, Method, Spec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::git::{self, HandoffPatch, StatusKind, StatusReport};
use crate::handoff::{self, HandoffOutcome};
use crate::icons;
use crate::jobs::Jobs;
use crate::tree::filter::{
    effective_visible_pos, finder_hits, normalized_selection, rel_path, visible_indices,
};
use crate::tree::panel::{ViewerRequest, open_viewer_worker};
use crate::{jobs, layout, log, proc};

mod filter;
mod fuzzy;
mod panel;

pub const CREATOR: &str = "com.winona.anix.tree";
#[allow(dead_code)]
pub const VIEWER_FLAVOR: &str = "com.winona.anix.viewer.default";
pub const OPENER_FLAVOR: &str = "com.winona.anix.opener.default";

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
}

impl Default for TreeOptions {
    fn default() -> Self {
        Self {
            root: None,
            runtime_dir: None,
            icons: true,
        }
    }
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
    message: Option<String>,
    finder: Option<Finder>,
    latest_generation: Arc<AtomicU64>,
    open_wanted: u64,
    diff_wanted: u64,
    jobs: Jobs,
}

impl Tree {
    fn next_generation(&mut self) -> u64 {
        self.latest_generation.fetch_add(1, Ordering::SeqCst) + 1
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
        let path = row.path.clone();
        let name = row.name.clone();
        let session_id = self.session_id.clone();
        let opener = self.id.clone();
        self.message = None;
        let started = self.jobs.start(cx, "tree_open_items", move || {
            let items = json!([layout::file_item(&path, Some(&name))]);
            proc::open_items(&session_id, &opener, OPENER_FLAVOR, &items)?;
            Ok(json!({}))
        });
        if started.is_none() {
            self.message = Some("the worker is not running".into());
            cx.redraw();
        }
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

fn draw_spans(buffer: &mut Buffer, x: u16, y: u16, spans: &[(String, Style)]) {
    let mut x = x;
    for (text, style) in spans {
        if x >= buffer.area.right() || y >= buffer.area.bottom() {
            break;
        }
        x = put_line(buffer, x, y, text, *style);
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
    fn draw_header(&self, buffer: &mut Buffer) {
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
        draw_spans(buffer, 0, 0, &spans);
    }

    fn draw_footer(&self, buffer: &mut Buffer, y: u16, width: u16) {
        let dim = Style::default().add_modifier(Modifier::DIM);
        if let Some(message) = &self.message {
            put_line(
                buffer,
                0,
                y,
                &format!(" {}", message),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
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

    fn draw_row(&self, buffer: &mut Buffer, y: u16, row: &TreeRow, selected: bool) {
        let area = buffer.area;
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
        let name_room = (area.width as usize).saturating_sub(code_width.saturating_add(1));
        let room = if name_room == 0 {
            area.width as usize
        } else {
            name_room
        };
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
        if !code_text.is_empty() && area.width as usize > code_chars + 1 {
            let x = (area.width as usize - code_chars - 1) as u16;
            put_line(buffer, x, y, &code_text, style);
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
        }))
        .open(json!([{"types": ["inode/directory"], "rank": "default"}]))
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
        let TreeOptions { root, icons, .. } = options;
        let icons_enabled = icons::enabled(icons);
        let saved = saved.unwrap_or_default();
        let root = saved
            .root
            .clone()
            .or(root)
            .or_else(|| env::var("HOME").ok().filter(|h| !h.is_empty()))
            .unwrap_or_else(|| "/".into());
        let id = cx.id().to_owned();
        jobs::register(&id);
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
            message: None,
            finder: None,
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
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
        let area = buffer.area;
        if area.height == 0 {
            return;
        }
        if self.finder.is_some() {
            self.draw_finder(buffer);
            return;
        }
        self.draw_header(buffer);
        let (list_top, list_height, footer_y) = if area.height >= 3 {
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
                put_line(
                    buffer,
                    0,
                    list_top,
                    &clip_chars(&text, area.width as usize),
                    Style::default().add_modifier(Modifier::DIM),
                );
            }
        } else {
            let selected =
                effective_visible_pos(&self.rows, &visible, self.selection.as_deref()).unwrap_or(0);
            let offset = if selected >= list_height {
                selected + 1 - list_height
            } else {
                0
            };
            for line in 0..list_height {
                let natural = offset + line;
                let Some(&row_index) = visible.get(natural) else {
                    break;
                };
                let Some(row) = self.rows.get(row_index) else {
                    continue;
                };
                self.draw_row(buffer, list_top + line as u16, row, natural == selected);
            }
        }
        if let Some(y) = footer_y {
            self.draw_footer(buffer, y, area.width);
        }
    }

    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        match method {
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
            _ => Err(Error::method_not_found(method)),
        }
    }

    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        let Event::Key(key) = event else {
            return;
        };
        if !key.is_down() {
            return;
        }
        let name = key.name();
        if self.finder.is_some() {
            self.finder_key(&name, cx);
            return;
        }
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
            "d" => self.diff_selected(cx),
            "e" => self.edit_selected(cx),
            "/" => self.open_finder(cx),
            "b" => self.toggle_branch(cx),
            "c" => self.toggle_changes(cx),
            "i" => self.toggle_ignored(cx),
            "r" => {
                self.message = None;
                self.request_scan(cx);
                self.request_status(cx);
                cx.redraw();
            }
            _ => {}
        }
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
        self.jobs.reschedule(cx);
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        jobs::unregister(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::StatusEntry;
    use rex_block::ratatui::layout::Rect;
    use std::collections::BTreeMap;

    #[test]
    fn reads_tree_options_strictly() {
        let options: TreeOptions =
            serde_json::from_value(json!({"root": "/tmp", "runtime_dir": "/run/rt"})).unwrap();
        assert_eq!(options.root.as_deref(), Some("/tmp"));
        assert_eq!(options.runtime_dir.as_deref(), Some("/run/rt"));
        assert!(options.icons);
        let empty: TreeOptions = serde_json::from_value(json!({})).unwrap();
        assert!(empty.root.is_none());
        assert!(empty.icons);
        assert!(TreeOptions::default().icons);
        let off: TreeOptions = serde_json::from_value(json!({"icons": false})).unwrap();
        assert!(!off.icons);
        let on: TreeOptions = serde_json::from_value(json!({"icons": true})).unwrap();
        assert!(on.icons);
        assert!(serde_json::from_value::<TreeOptions>(json!({"icons": "yes"})).is_err());
        assert!(serde_json::from_value::<TreeOptions>(json!({"bogus": 1})).is_err());
        assert!(serde_json::from_value::<TreeOptions>(json!({"icons": false, "bogus": 1})).is_err());
    }

    #[test]
    fn advertises_its_open_claim_methods_and_events() {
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
        for method in [
            "open",
            "selected",
            "root",
            "refresh",
            "set_root",
            "open_selected",
            "open_path",
        ] {
            assert!(json["api"]["methods"][method].is_object(), "{method}");
        }
        for event in ["selection_changed", "filter_changed", "root_changed"] {
            assert!(json["api"]["events"][event].is_object(), "{event}");
        }
    }

    #[test]
    fn scans_directories_and_expanded_children() {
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
            message: None,
            finder: None,
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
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
        assert_eq!(parse_line_arg(&json!({})).unwrap(), None);
        assert_eq!(parse_line_arg(&json!({"line": 12})).unwrap(), Some(12));
        assert_eq!(parse_line_arg(&json!({"line": "7"})).unwrap(), Some(7));
        assert!(parse_line_arg(&json!({"line": -1})).is_err());
        assert!(parse_line_arg(&json!({"line": "x"})).is_err());
    }

    #[test]
    fn clamps_rows_and_handles_empty_finder_queries() {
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
            message: None,
            finder: Some(Finder::default()),
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
        };
        assert!(tree.finder_hits().is_empty());
        assert_eq!(tree.selection_payload()["index"], -1);
    }

    #[test]
    fn diff_fallback_tracks_changed_rows_and_branch_base() {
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
            message: None,
            finder: None,
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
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
            message: None,
            finder: None,
            latest_generation: Arc::new(AtomicU64::new(0)),
            open_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
        }
    }

    #[test]
    fn open_requests_carry_branch_base_and_clear_it_when_branch_mode_is_off() {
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
}
