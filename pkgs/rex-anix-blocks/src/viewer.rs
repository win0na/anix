//! com.winona.anix.viewer: line-numbered text viewer with tabs, markdown
//! preview, syntax highlighting, and git diff views.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::{Color, Modifier, Style};
use rex_block::{Block, Cx, Error, Event, Method, Spec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::git::{self, DiffStats};
use crate::handoff::{self, HandoffOutcome};
use crate::jobs::Jobs;
use crate::{jobs, layout, log, proc};

mod diff;
mod highlight;
mod markdown;
mod style;

pub const CREATOR: &str = "com.winona.anix.viewer";
pub const OPENER_FLAVOR: &str = "com.winona.anix.opener.default";
pub const MAX_VIEW_BYTES: usize = 2 << 20;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewerOptions {
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
        Self {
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
            message: None,
            handoff: None,
            handoff_seq: 0,
            load_wanted: 0,
            diff_wanted: 0,
        }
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
        self.path = path;
        self.name = name;
        self.kind = kind;
        self.scroll = 0;
        self.pending_line = None;
        self.diff = diff;
        self.diff_base = None;
        self.markdown = markdown;
        self.preview = preview;
        self.lines.clear();
        self.loaded = false;
        self.load_error = None;
        self.truncated = false;
        self.bytes = 0;
        self.highlight = None;
        self.markdown_doc = None;
        self.message = None;
        self.handoff = None;
        self.handoff_seq = 0;
        self.load_wanted = 0;
        self.clear_diff();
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
        if self.diff == on {
            return;
        }
        self.diff = on;
        self.clear_diff();
    }

    fn set_diff_base(&mut self, base: Option<String>) {
        if self.diff_base == base {
            return;
        }
        self.diff_base = base;
        self.clear_diff();
    }

    fn is_markdown(&self) -> bool {
        is_markdown_path(&self.path)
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
}

impl Viewer {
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
        if tab.diff {
            tab.diff_doc
                .as_ref()
                .map(|doc| doc.rows.len())
                .or_else(|| tab.diff_text.as_ref().map(|text| text.lines().count()))
                .unwrap_or(0)
        } else if tab.markdown && tab.is_markdown() {
            tab.markdown_doc
                .as_ref()
                .map(|doc| doc.lines.len())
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
        json!({
            "path": tab.map(|t| t.path.clone()).unwrap_or_default(),
            "name": tab.map(|t| t.name.clone()).unwrap_or_default(),
            "kind": tab.map(|t| t.kind.clone()).unwrap_or_default(),
            "index": tab_index,
            "loaded": tab.is_some_and(|t| t.loaded),
            "loading": tab.is_some_and(|t| !t.path.is_empty() && !t.loaded),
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
        let payload = json!({
            "path": tab.path,
            "loaded": tab.loaded && tab.load_error.is_none(),
            "lines": tab.lines.len(),
            "truncated": tab.truncated,
            "error": tab.load_error.clone().unwrap_or_default(),
        });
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
                    if !matches!(kind_raw, "" | "file" | "directory") {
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
                            tab.kind = item.kind.clone();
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
                                tab.kind = item.kind.clone();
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
        let needs = self
            .tabs
            .get(index)
            .is_some_and(|tab| !tab.loaded && tab.load_wanted == 0);
        if needs {
            self.request_load(index, cx);
        }
    }

    fn ensure_diff(&mut self, index: usize, cx: &mut Cx<'_>) {
        let needs = self.tabs.get(index).is_some_and(|tab| {
            tab.diff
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
        tab.diff = on;
        tab.clear_diff();
        if on {
            self.request_diff(index, cx);
        }
        cx.redraw();
    }

    fn toggle_diff(&mut self, cx: &mut Cx<'_>) {
        let Some(index) = self.active_index() else {
            return;
        };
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
        cx.redraw();
    }

    fn reload_active(&mut self, cx: &mut Cx<'_>) {
        let Some(index) = self.active_index() else {
            return;
        };
        let diff_on = self.tabs[index].diff;
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.loaded = false;
            tab.load_error = None;
            tab.load_wanted = 0;
            tab.lines.clear();
            tab.highlight = None;
            tab.markdown_doc = None;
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
        let changed = self.active != index;
        self.active = index;
        if changed {
            self.sync_active_status();
        }
        true
    }

    fn select_and_emit(&mut self, index: usize, cx: &mut Cx<'_>) {
        if index >= self.tabs.len() {
            return;
        }
        let changed = self.active != index;
        self.active = index;
        if changed {
            self.sync_active_status();
        }
        self.ensure_load(index, cx);
        self.ensure_diff(index, cx);
        self.emit_tabs_changed(cx);
        if changed || self.tabs[index].loaded {
            self.emit_file_changed(cx);
        }
        cx.redraw();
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
        self.jobs.start(cx, "viewer_open_opener", move || {
            let items = json!([layout::file_item(&path, Some(&name))]);
            proc::open_items(&session_id, &opener, OPENER_FLAVOR, &items)?;
            Ok(json!({}))
        });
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
        if self.apply_load_result(result).is_some() {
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
            "Read text files in tabs with markdown preview, syntax highlighting, and git diffs.",
        )
        .options(json!({
            "root": {"type": "string", "description": "Base directory for relative paths."},
            "path": {"type": "string", "description": "File to open first."},
        }))
        .open(json!([{"types": ["text/*"], "rank": "default", "many": true}]))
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
                "tabs": {"type": "array"},
            }),
        )
    }

    fn new(
        options: ViewerOptions,
        saved: Option<ViewerState>,
        cx: &mut Cx<'_>,
    ) -> Result<Self, Error> {
        let ViewerOptions { root, path } = options;
        let ViewerState {
            path: saved_path,
            scroll: saved_scroll,
            diff: saved_diff,
            tabs: saved_tabs,
            active_tab,
        } = saved.unwrap_or_default();
        let id = cx.id().to_owned();
        jobs::register(&id);
        let mut tabs = Vec::new();
        let mut next_id = 0u64;
        let resolved_root = root.clone();
        for state in saved_tabs {
            if state.path.trim().is_empty() {
                continue;
            }
            next_id = next_id.wrapping_add(1);
            let resolved = resolve_path(resolved_root.as_deref(), &state.path);
            let name = if state.name.trim().is_empty() {
                layout::basename(&resolved)
            } else {
                state.name
            };
            let kind = normalize_kind(&state.kind, &resolved);
            let mut tab = Tab::fresh(
                next_id,
                resolved,
                name,
                kind,
                state.scroll,
                state.diff,
                state.markdown,
                state.preview,
            );
            tab.diff_base = state.diff_base;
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
        };
        if let Some(index) = viewer.active_index() {
            viewer.ensure_load(index, cx);
            if viewer.tabs[index].diff {
                viewer.ensure_diff(index, cx);
            }
        }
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
                })
                .collect(),
            active_tab: if self.tabs.is_empty() { 0 } else { self.active },
        }
    }

    fn draw(&self, buffer: &mut Buffer) {
        let area = buffer.area;
        if area.height == 0 {
            return;
        }
        let tab_count = self.tabs.len();
        let show_tabbar = tab_count > 1 && area.height > 1;
        let mut header = match self.active_tab() {
            Some(tab) => {
                let mut header = format!(" Viewer  {}", tab.name);
                if tab.preview {
                    header.push_str("  (preview)");
                }
                if tab_count > 1 {
                    header.push_str(&format!("  {}/{}", self.active + 1, tab_count));
                }
                if tab.is_markdown() {
                    if tab.markdown {
                        header.push_str("  [markdown]");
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
                let marker = if index == self.active { '*' } else { ' ' };
                let mut label = format!(" [{}]{marker}{}", index + 1, tab.name);
                if tab.preview {
                    label.push_str(" (preview)");
                }
                label.push(' ');
                let style = if index == self.active {
                    Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                } else if tab.preview {
                    Style::default().add_modifier(Modifier::ITALIC | Modifier::DIM)
                } else {
                    Style::default()
                };
                let (next, _) =
                    buffer.set_stringn(x, 1, &label, width.saturating_sub(x) as usize, style);
                x = next;
                if x >= width {
                    break;
                }
            }
        }
        let content_start = if show_tabbar { 2u16 } else { 1u16 };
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
            let offset = tab.scroll.min(doc.lines.len().saturating_sub(1));
            for line in 0..visible {
                let index = offset + line;
                let Some(styled) = doc.lines.get(index) else {
                    break;
                };
                if area.width > 1 {
                    style::draw_line(buffer, 1, row(line), styled, area.width - 1);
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

    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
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

    fn event(&mut self, event: Event, cx: &mut Cx<'_>) {
        let Event::Key(key) = event else {
            return;
        };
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
            "e" | "enter" => self.open_in_opener(cx),
            "r" => self.reload_active(cx),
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

    fn wake(&mut self, cx: &mut Cx<'_>) {
        let results = jobs::take_results(&self.id);
        for result in results {
            self.jobs.finish();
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
        self.jobs.reschedule(cx);
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        jobs::unregister(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;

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
        let options: ViewerOptions =
            serde_json::from_value(json!({"root": "/work", "path": "a.txt"})).unwrap();
        assert_eq!(options.root.as_deref(), Some("/work"));
        assert_eq!(options.path.as_deref(), Some("a.txt"));
        assert!(serde_json::from_value::<ViewerOptions>(json!({"extra": true})).is_err());
    }

    #[test]
    fn advertises_viewer_claims_and_methods() {
        let json = <Viewer as Block>::spec().to_json();
        assert_eq!(json["name"], CREATOR);
        assert_eq!(
            json["flavors"][0]["open"],
            json!([{"types": ["text/*"], "rank": "default", "many": true}])
        );
        for method in [
            "open",
            "current_file",
            "show_diff",
            "line_range",
            "select_tab",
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
        assert_eq!(resolve_path(Some("/r"), "a.txt"), "/r/a.txt");
        assert_eq!(resolve_path(Some("/r"), "/tmp/a.txt"), "/tmp/a.txt");
        assert_eq!(resolve_path(None, "a.txt"), "a.txt");
    }

    #[test]
    fn opens_tabs_and_dedupes_paths() {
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
    fn declines_directories_and_invalid_kinds_unless_forced() {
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
}
