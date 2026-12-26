//! com.winona.anix.tree: a file tree that opens files in the viewer.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::{Color, Modifier, Style};
use rex_block::{Block, Cx, Error, Event, Method, Spec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::jobs::Jobs;
use crate::{jobs, layout, log, proc};

pub const CREATOR: &str = "com.winona.anix.tree";
pub const VIEWER_FLAVOR: &str = "com.winona.anix.viewer.default";

const MAX_TREE_ENTRIES: usize = 4096;
const MAX_TREE_BYTES: usize = 1 << 20;
const MAX_TREE_DEPTH: usize = 64;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeOptions {
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub runtime_dir: Option<String>,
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TreeRow {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub depth: usize,
    pub expanded: bool,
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

pub fn scan_tree(root: &str, expanded: &BTreeSet<String>) -> Result<Value, String> {
    scan_tree_with(root, expanded, MAX_TREE_ENTRIES, MAX_TREE_BYTES)
}

fn scan_tree_with(
    root: &str,
    expanded: &BTreeSet<String>,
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
    walk(root_path, 0, expanded, &mut rows, &mut budget, true)?;
    Ok(json!({
        "root": root,
        "rows": rows,
        "truncated": budget.truncated,
        "errors": budget.errors,
    }))
}

fn walk(
    dir: &Path,
    depth: usize,
    expanded: &BTreeSet<String>,
    rows: &mut Vec<TreeRow>,
    budget: &mut Budget,
    root: bool,
) -> Result<(), String> {
    if depth > MAX_TREE_DEPTH {
        budget.truncated = true;
        return Ok(());
    }
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        Err(e) if root => return Err(format!("{}: {e}", dir.display())),
        Err(e) => {
            budget.record(format!("{}: {e}", dir.display()));
            return Ok(());
        }
    };
    let mut entries = Vec::new();
    for entry in read {
        match entry {
            Ok(entry) => entries.push(entry),
            Err(e) => budget.record(format!("{}: {e}", dir.display())),
        }
    }
    entries.sort_by(|a, b| {
        let a_dir = a.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let b_dir = b.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let a_name = a.file_name().to_string_lossy().into_owned();
        let b_name = b.file_name().to_string_lossy().into_owned();
        b_dir
            .cmp(&a_dir)
            .then_with(|| rex_block::files::compare(&a_name, &b_name))
    });

    for entry in entries {
        if budget.entries >= budget.max_entries || budget.bytes >= budget.max_bytes {
            budget.truncated = true;
            return Ok(());
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path().to_string_lossy().into_owned();
        let size = name.len().saturating_add(path.len());
        if budget.bytes.saturating_add(size) > budget.max_bytes {
            budget.truncated = true;
            return Ok(());
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(e) => {
                budget.record(format!("{path}: {e}"));
                continue;
            }
        };
        let is_dir = file_type.is_dir();
        let kind = if is_dir {
            "directory"
        } else if file_type.is_symlink() {
            "symlink"
        } else {
            "file"
        };
        let is_expanded = is_dir && expanded.contains(&path);
        budget.entries += 1;
        budget.bytes = budget.bytes.saturating_add(size);
        rows.push(TreeRow {
            path: path.clone(),
            name,
            kind: kind.into(),
            depth,
            expanded: is_expanded,
        });
        if is_expanded {
            walk(Path::new(&path), depth + 1, expanded, rows, budget, false)?;
        }
    }
    Ok(())
}

pub struct Tree {
    id: String,
    session_id: String,
    _runtime_dir: Option<String>,
    root: String,
    selection: Option<String>,
    expanded: BTreeSet<String>,
    rows: Vec<TreeRow>,
    truncated: bool,
    loading: bool,
    scan_error: Option<String>,
    scan_wanted: u64,
    message: Option<String>,
    jobs: Jobs,
}

impl Tree {
    fn request_scan(&mut self, cx: &mut Cx<'_>) {
        let root = self.root.clone();
        let expanded = self.expanded.clone();
        self.loading = true;
        let started = self
            .jobs
            .start(cx, "tree_scan", move || scan_tree(&root, &expanded));
        match started {
            Some(seq) => self.scan_wanted = seq,
            None => {
                self.loading = false;
                self.scan_error = Some("the worker is not running".into());
            }
        }
    }

    fn effective_index(&self) -> Option<usize> {
        if let Some(selection) = &self.selection
            && let Some(index) = self.rows.iter().position(|row| &row.path == selection)
        {
            return Some(index);
        }
        (!self.rows.is_empty()).then_some(0)
    }

    fn selection_payload(&self) -> Value {
        match self
            .effective_index()
            .and_then(|i| self.rows.get(i).map(|r| (i, r)))
        {
            Some((index, row)) => json!({
                "path": row.path,
                "name": row.name,
                "kind": row.kind,
                "index": index,
            }),
            None => json!({"path": Value::Null, "name": "", "kind": "", "index": -1}),
        }
    }

    fn select_index(&mut self, index: usize, cx: &mut Cx<'_>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let path = row.path.clone();
        if self.selection.as_deref() == Some(path.as_str()) {
            return;
        }
        self.selection = Some(path.clone());
        let payload = self.selection_payload();
        cx.emit("selection_changed", payload);
        cx.redraw();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Cx<'_>) {
        if self.rows.is_empty() {
            return;
        }
        let current = self.effective_index().unwrap_or(0) as isize;
        let last = self.rows.len().saturating_sub(1) as isize;
        let next = (current + delta).clamp(0, last) as usize;
        self.select_index(next, cx);
    }

    fn activate_selected(&mut self, cx: &mut Cx<'_>) {
        let Some(index) = self.effective_index() else {
            return;
        };
        let (kind, path, name) = {
            let row = &self.rows[index];
            (row.kind.clone(), row.path.clone(), row.name.clone())
        };
        self.selection = Some(path.clone());
        if kind == "directory" {
            if !self.expanded.remove(&path) {
                self.expanded.insert(path);
            }
            self.request_scan(cx);
            cx.redraw();
        } else {
            self.open_file(path, name, cx);
        }
    }

    fn open_file(&mut self, path: String, name: String, cx: &mut Cx<'_>) {
        let session_id = self.session_id.clone();
        let opener = self.id.clone();
        self.message = None;
        self.jobs.start(cx, "tree_open_items", move || {
            let items = json!([layout::file_item(&path, Some(&name))]);
            proc::open_items(&session_id, &opener, VIEWER_FLAVOR, &items)?;
            Ok(json!({}))
        });
    }

    fn open_directory(&mut self, path: String, cx: &mut Cx<'_>) {
        self.root = path;
        self.expanded.clear();
        self.selection = None;
        self.rows.clear();
        self.truncated = false;
        self.scan_error = None;
        self.message = None;
        self.request_scan(cx);
        cx.redraw();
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
                let still_there = self
                    .selection
                    .as_ref()
                    .is_some_and(|s| self.rows.iter().any(|r| &r.path == s));
                if !still_there {
                    self.selection = self.rows.first().map(|r| r.path.clone());
                }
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
}

impl Block for Tree {
    type Options = TreeOptions;
    type State = TreeState;

    fn spec() -> Spec {
        Spec::new(
            CREATOR,
            "Tree",
            "Browse directories and open files in the viewer.",
        )
        .options(json!({
            "root": {"type": "string", "description": "Directory shown first."},
            "runtime_dir": {"type": "string"},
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
        .method(Method::new("refresh", "Rescan the tree.").returns_anything())
        .event(
            "selection_changed",
            json!({
                "path": {"type": "string"},
                "name": {"type": "string"},
                "kind": {"type": "string"},
                "index": {"type": "integer"},
            }),
        )
    }

    fn new(options: TreeOptions, saved: Option<TreeState>, cx: &mut Cx<'_>) -> Result<Self, Error> {
        let TreeOptions { root, runtime_dir } = options;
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
            _runtime_dir: runtime_dir,
            root,
            selection: saved.selection,
            expanded: saved.expanded,
            rows: Vec::new(),
            truncated: false,
            loading: true,
            scan_error: None,
            scan_wanted: 0,
            message: None,
            jobs: Jobs::default(),
        };
        tree.request_scan(cx);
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
        let mut header = format!(" {}", rex_block::files::shorten(&self.root));
        if self.loading {
            header.push_str("  (loading…)");
        }
        if self.truncated {
            header.push_str("  (truncated)");
        }
        if let Some(error) = &self.scan_error {
            header.push_str(&format!("  error: {error}"));
        }
        if let Some(message) = &self.message {
            header.push_str(&format!("  {message}"));
        }
        buffer.set_string(0, 0, &header, Style::default().add_modifier(Modifier::BOLD));
        if area.height <= 1 {
            return;
        }
        let visible = usize::from(area.height - 1);
        if self.rows.is_empty() {
            let text = if self.loading {
                " Loading…"
            } else if self.scan_error.is_some() {
                " (no entries)"
            } else {
                " (empty)"
            };
            buffer.set_string(0, 1, text, Style::default().add_modifier(Modifier::DIM));
            return;
        }
        let selected = self.effective_index().unwrap_or(0);
        let offset = if selected >= visible {
            selected + 1 - visible
        } else {
            0
        };
        for line in 0..visible {
            let index = offset + line;
            let Some(row) = self.rows.get(index) else {
                break;
            };
            let is_selected = index == selected;
            let expanded = row.kind == "directory" && self.expanded.contains(&row.path);
            let marker = if row.kind == "directory" {
                if expanded { "▾ " } else { "▸ " }
            } else {
                "  "
            };
            let suffix = if row.kind == "directory" { "/" } else { "" };
            let text = format!(
                " {}{marker}{}{suffix}",
                "  ".repeat(row.depth.min(64)),
                row.name
            );
            let mut style = if row.kind == "directory" {
                Style::default().fg(Color::Blue)
            } else {
                Style::default()
            };
            if is_selected {
                style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            }
            buffer.set_string(0, 1 + line as u16, &text, style);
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
            })),
            "refresh" => {
                self.message = None;
                self.request_scan(cx);
                cx.redraw();
                Ok(json!({}))
            }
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
        match key.name().as_str() {
            "j" | "arrow_down" => self.move_selection(1, cx),
            "k" | "arrow_up" => self.move_selection(-1, cx),
            "g" | "home" => self.select_index(0, cx),
            "G" | "end" => {
                if !self.rows.is_empty() {
                    self.select_index(self.rows.len() - 1, cx);
                }
            }
            "enter" => self.activate_selected(cx),
            "r" => {
                self.message = None;
                self.request_scan(cx);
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
                "tree_open_items" => match result.result {
                    Ok(_) => {
                        if self.message.take().is_some() {
                            cx.redraw();
                        }
                    }
                    Err(e) => {
                        log::line(&format!("{}: open viewer: {e}", self.id));
                        self.message =
                            Some(format!("open failed: {}", proc::truncate_chars(&e, 120)));
                        cx.redraw();
                    }
                },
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

    #[test]
    fn reads_tree_options_strictly() {
        let options: TreeOptions =
            serde_json::from_value(json!({"root": "/tmp", "runtime_dir": "/run/rt"})).unwrap();
        assert_eq!(options.root.as_deref(), Some("/tmp"));
        assert_eq!(options.runtime_dir.as_deref(), Some("/run/rt"));
        let empty: TreeOptions = serde_json::from_value(json!({})).unwrap();
        assert!(empty.root.is_none());
        assert!(serde_json::from_value::<TreeOptions>(json!({"bogus": 1})).is_err());
    }

    #[test]
    fn advertises_its_open_claim_and_methods() {
        let json = <Tree as Block>::spec().to_json();
        assert_eq!(json["name"], CREATOR);
        assert_eq!(
            json["flavors"][0]["open"],
            json!([{"types": ["inode/directory"], "rank": "default"}])
        );
        for method in ["open", "selected", "root", "refresh"] {
            assert!(json["api"]["methods"][method].is_object(), "{method}");
        }
        assert!(json["api"]["events"]["selection_changed"].is_object());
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
}
