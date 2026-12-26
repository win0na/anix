//! com.winona.anix.viewer: line-numbered text viewer with a git diff view.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::{Color, Modifier, Style};
use rex_block::{Block, Cx, Error, Event, Method, Spec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::git::{self, DiffStats};
use crate::jobs::Jobs;
use crate::{jobs, layout, log, proc};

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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ViewerState {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub scroll: usize,
    #[serde(default)]
    pub diff: bool,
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

pub struct Viewer {
    id: String,
    session_id: String,
    root: Option<String>,
    path: Option<String>,
    lines: Vec<String>,
    loaded: bool,
    load_error: Option<String>,
    truncated: bool,
    bytes: usize,
    scroll: usize,
    diff: bool,
    diff_text: Option<String>,
    diff_error: Option<String>,
    diff_truncated: bool,
    diff_loading: bool,
    diff_stats: Option<DiffStats>,
    message: Option<String>,
    load_wanted: u64,
    diff_wanted: u64,
    jobs: Jobs,
}

impl Viewer {
    fn request_load(&mut self, cx: &mut Cx<'_>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.loaded = false;
        self.load_error = None;
        let started = self.jobs.start(cx, "viewer_load", move || {
            let read = read_file_capped(&path, MAX_VIEW_BYTES)?;
            Ok(json!({
                "path": path,
                "lines": read.lines,
                "truncated": read.truncated,
                "bytes": read.bytes,
            }))
        });
        match started {
            Some(seq) => self.load_wanted = seq,
            None => {
                self.loaded = true;
                self.load_error = Some("the worker is not running".into());
            }
        }
    }

    fn request_diff(&mut self, cx: &mut Cx<'_>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.diff_loading = true;
        self.diff_error = None;
        let started = self.jobs.start(cx, "viewer_diff", move || {
            git::diff_for_path(&path, git::MAX_DIFF_BYTES)
        });
        match started {
            Some(seq) => self.diff_wanted = seq,
            None => {
                self.diff_loading = false;
                self.diff_error = Some("the worker is not running".into());
            }
        }
    }

    fn set_path(&mut self, path: String, cx: &mut Cx<'_>) {
        self.path = Some(path);
        self.lines.clear();
        self.loaded = false;
        self.load_error = None;
        self.truncated = false;
        self.bytes = 0;
        self.scroll = 0;
        self.diff_text = None;
        self.diff_error = None;
        self.diff_truncated = false;
        self.diff_loading = false;
        self.diff_stats = None;
        self.message = None;
        self.diff_wanted = 0;
        self.request_load(cx);
        if self.diff {
            self.request_diff(cx);
        }
        cx.redraw();
    }

    fn clear_diff(&mut self) {
        self.diff_text = None;
        self.diff_error = None;
        self.diff_truncated = false;
        self.diff_loading = false;
        self.diff_stats = None;
    }

    fn toggle_diff(&mut self, cx: &mut Cx<'_>) {
        if self.path.is_none() {
            return;
        }
        if self.diff {
            self.diff = false;
            self.diff_wanted = 0;
            self.clear_diff();
        } else {
            self.diff = true;
            self.clear_diff();
            self.request_diff(cx);
        }
        cx.redraw();
    }

    fn open_in_opener(&mut self, cx: &mut Cx<'_>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let session_id = self.session_id.clone();
        let opener = self.id.clone();
        let name = layout::basename(&path);
        self.message = None;
        self.jobs.start(cx, "viewer_open_opener", move || {
            let items = json!([layout::file_item(&path, Some(&name))]);
            proc::open_items(&session_id, &opener, OPENER_FLAVOR, &items)?;
            Ok(json!({}))
        });
    }

    fn content_len(&self) -> usize {
        if self.diff {
            self.diff_text
                .as_ref()
                .map(|text| text.lines().count())
                .unwrap_or(0)
        } else {
            self.lines.len()
        }
    }

    fn scroll_by(&mut self, delta: isize, cx: &mut Cx<'_>) {
        let len = self.content_len();
        if len == 0 {
            return;
        }
        let current = self.scroll as isize;
        let next = (current + delta).clamp(0, len.saturating_sub(1) as isize);
        let next = next as usize;
        if next != self.scroll {
            self.scroll = next;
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
        let total = self.lines.len();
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
            .map(|i| json!({"number": i + 1, "text": self.lines[i]}))
            .collect();
        let last = if end > start0 {
            end as u64
        } else {
            start.saturating_sub(1)
        };
        json!({
            "path": self.path.clone().unwrap_or_default(),
            "start": start,
            "end": last,
            "total": total,
            "lines": items,
        })
    }

    fn selection_payload(&self) -> Value {
        json!({
            "path": self.path.clone().unwrap_or_default(),
            "loaded": self.loaded,
            "loading": self.path.is_some() && !self.loaded,
            "lines": self.lines.len(),
            "scroll": self.scroll,
            "diff": self.diff,
            "diff_loading": self.diff_loading,
            "truncated": self.truncated,
            "error": self.load_error.clone().unwrap_or_default(),
            "bytes": self.bytes,
        })
    }
}

impl Block for Viewer {
    type Options = ViewerOptions;
    type State = ViewerState;

    fn spec() -> Spec {
        Spec::new(
            CREATOR,
            "Viewer",
            "Read text files with line numbers, and show their git diff.",
        )
        .options(json!({
            "root": {"type": "string"},
            "path": {"type": "string"},
        }))
        .open(json!([{"types": ["text/*"], "rank": "default"}]))
        .method(
            Method::new(
                "open",
                "Read items from session.open_items; decline directories unless forced.",
            )
            .args(json!({
                "items": {"type": "array"},
                "index": {"type": "integer"},
                "force": {"type": "boolean"},
            }))
            .returns_anything(),
        )
        .method(Method::new("current_file", "Describe the open file.").returns_anything())
        .method(
            Method::new("show_diff", "Show or hide the git diff for the file.")
                .args(json!({"on": {"type": "boolean"}}))
                .returns_anything(),
        )
        .method(
            Method::new("line_range", "Return a range of loaded lines.")
                .args(json!({
                    "start": {"type": "integer"},
                    "end": {"type": "integer"},
                    "count": {"type": "integer"},
                }))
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
    }

    fn new(
        options: ViewerOptions,
        saved: Option<ViewerState>,
        cx: &mut Cx<'_>,
    ) -> Result<Self, Error> {
        let ViewerOptions { root, path } = options;
        let saved = saved.unwrap_or_default();
        let resolved = saved
            .path
            .or(path)
            .map(|p| resolve_path(root.as_deref(), &p));
        let id = cx.id().to_owned();
        jobs::register(&id);
        let mut viewer = Self {
            id,
            session_id: cx.session_id().to_owned(),
            root,
            path: resolved,
            lines: Vec::new(),
            loaded: false,
            load_error: None,
            truncated: false,
            bytes: 0,
            scroll: saved.scroll,
            diff: saved.diff,
            diff_text: None,
            diff_error: None,
            diff_truncated: false,
            diff_loading: false,
            diff_stats: None,
            message: None,
            load_wanted: 0,
            diff_wanted: 0,
            jobs: Jobs::default(),
        };
        if viewer.path.is_some() {
            viewer.request_load(cx);
            if viewer.diff {
                viewer.request_diff(cx);
            }
        }
        Ok(viewer)
    }

    fn state(&self) -> ViewerState {
        ViewerState {
            path: self.path.clone(),
            scroll: self.scroll,
            diff: self.diff,
        }
    }

    fn draw(&self, buffer: &mut Buffer) {
        let area = buffer.area;
        if area.height == 0 {
            return;
        }
        let mut header = match &self.path {
            Some(path) => format!(" Viewer  {}", rex_block::files::shorten(path)),
            None => " Viewer — no file".to_owned(),
        };
        if self.path.is_some() {
            if !self.loaded {
                header.push_str("  (loading…)");
            }
            if self.truncated {
                header.push_str("  (truncated)");
            }
            if self.diff {
                header.push_str("  [diff");
                if self.diff_loading {
                    header.push_str(" loading…");
                } else if let Some(stats) = self.diff_stats {
                    header.push_str(&format!(" +{} -{}", stats.added, stats.removed));
                } else if self.diff_error.is_some() {
                    header.push_str(" error");
                }
                header.push(']');
            }
        }
        if let Some(message) = &self.message {
            header.push_str(&format!("  {message}"));
        }
        buffer.set_string(0, 0, &header, Style::default().add_modifier(Modifier::BOLD));
        if area.height <= 1 {
            return;
        }
        let visible = usize::from(area.height - 1);
        let row = |line: usize| 1 + line as u16;

        if self.path.is_none() {
            buffer.set_string(
                0,
                1,
                " No file open",
                Style::default().add_modifier(Modifier::DIM),
            );
            return;
        }

        if self.diff {
            if self.diff_loading && self.diff_text.is_none() {
                buffer.set_string(
                    0,
                    1,
                    " Loading diff…",
                    Style::default().add_modifier(Modifier::DIM),
                );
                return;
            }
            if let Some(error) = &self.diff_error {
                buffer.set_string(
                    0,
                    1,
                    &format!(" Diff error: {error}"),
                    Style::default().fg(Color::Red),
                );
                return;
            }
            let Some(text) = &self.diff_text else {
                buffer.set_string(
                    0,
                    1,
                    " No diff",
                    Style::default().add_modifier(Modifier::DIM),
                );
                return;
            };
            let lines: Vec<&str> = text.lines().collect();
            if lines.is_empty() {
                buffer.set_string(
                    0,
                    1,
                    " No changes",
                    Style::default().add_modifier(Modifier::DIM),
                );
                return;
            }
            let offset = self.scroll.min(lines.len().saturating_sub(1));
            for line in 0..visible {
                let index = offset + line;
                let Some(text) = lines.get(index) else {
                    break;
                };
                let style = if text.starts_with("+++") || text.starts_with("---") {
                    Style::default().add_modifier(Modifier::BOLD)
                } else if text.starts_with('+') {
                    Style::default().fg(Color::Green)
                } else if text.starts_with('-') {
                    Style::default().fg(Color::Red)
                } else if text.starts_with("@@") {
                    Style::default().fg(Color::Cyan)
                } else {
                    Style::default()
                };
                buffer.set_string(0, row(line), text, style);
            }
            return;
        }

        if let Some(error) = &self.load_error {
            buffer.set_string(
                0,
                1,
                &format!(" Cannot open: {error}"),
                Style::default().fg(Color::Red),
            );
            return;
        }
        if !self.loaded {
            buffer.set_string(
                0,
                1,
                " Loading…",
                Style::default().add_modifier(Modifier::DIM),
            );
            return;
        }
        if self.lines.is_empty() {
            buffer.set_string(
                0,
                1,
                " (empty)",
                Style::default().add_modifier(Modifier::DIM),
            );
            return;
        }
        let width = self.lines.len().max(1).to_string().len();
        let offset = self.scroll.min(self.lines.len().saturating_sub(1));
        for line in 0..visible {
            let index = offset + line;
            let Some(text) = self.lines.get(index) else {
                break;
            };
            let number = format!("{:>width$}", index + 1);
            buffer.set_string(
                0,
                row(line),
                &number,
                Style::default().add_modifier(Modifier::DIM),
            );
            let x = (width + 2) as u16;
            if x < area.width {
                buffer.set_string(x, row(line), text, Style::default());
            }
        }
    }

    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        match method {
            "open" => {
                let item = layout::item_at(&args).map_err(Error::bad_request)?;
                if layout::is_directory(&item) && !item.force {
                    return Ok(json!({"declined": true}));
                }
                if !matches!(item.kind.as_str(), "" | "file" | "directory") {
                    return Ok(json!({"declined": true}));
                }
                let path = resolve_path(self.root.as_deref(), &item.path);
                self.set_path(path, cx);
                Ok(json!({}))
            }
            "current_file" => Ok(self.selection_payload()),
            "show_diff" => {
                if self.path.is_none() {
                    return Err(Error::bad_request("no file is open"));
                }
                let on = args.get("on").and_then(Value::as_bool).unwrap_or(true);
                if on {
                    self.diff = true;
                    self.clear_diff();
                    self.request_diff(cx);
                } else {
                    self.diff = false;
                    self.diff_wanted = 0;
                    self.clear_diff();
                }
                cx.redraw();
                Ok(json!({
                    "path": self.path,
                    "diff": self.diff,
                    "pending": self.diff && self.diff_loading,
                }))
            }
            "line_range" => Ok(self.line_range(&args)),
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
            "j" | "arrow_down" => self.scroll_by(1, cx),
            "k" | "arrow_up" => self.scroll_by(-1, cx),
            "page_down" | "space" => self.scroll_by(10, cx),
            "page_up" => self.scroll_by(-10, cx),
            "g" | "home" => {
                if self.scroll != 0 {
                    self.scroll = 0;
                    cx.redraw();
                }
            }
            "G" | "end" => {
                let target = self.content_len().saturating_sub(1);
                if self.scroll != target {
                    self.scroll = target;
                    cx.redraw();
                }
            }
            "d" => self.toggle_diff(cx),
            "e" | "enter" => self.open_in_opener(cx),
            "r" => {
                if self.path.is_some() {
                    self.request_load(cx);
                    cx.redraw();
                }
            }
            _ => {}
        }
    }

    fn wake(&mut self, cx: &mut Cx<'_>) {
        let results = jobs::take_results(&self.id);
        for result in results {
            self.jobs.finish();
            match result.tag {
                "viewer_load" => {
                    if result.seq != self.load_wanted || self.path.is_none() {
                        continue;
                    }
                    let path = self.path.clone().unwrap_or_default();
                    match result.result {
                        Ok(value) if value["path"].as_str() == Some(path.as_str()) => {
                            self.lines =
                                serde_json::from_value(value["lines"].clone()).unwrap_or_default();
                            self.truncated = value["truncated"].as_bool().unwrap_or(false);
                            self.bytes = value["bytes"].as_u64().unwrap_or(0) as usize;
                            self.loaded = true;
                            self.load_error = None;
                            self.scroll = self.scroll.min(self.lines.len().saturating_sub(1));
                            let payload = json!({
                                "path": path,
                                "loaded": true,
                                "lines": self.lines.len(),
                                "truncated": self.truncated,
                                "error": "",
                            });
                            cx.emit("file_changed", payload);
                            cx.redraw();
                        }
                        Ok(_) => continue,
                        Err(error) => {
                            self.lines.clear();
                            self.loaded = true;
                            self.load_error = Some(error.clone());
                            self.truncated = false;
                            self.bytes = 0;
                            let payload = json!({
                                "path": path,
                                "loaded": false,
                                "lines": 0,
                                "truncated": false,
                                "error": error,
                            });
                            cx.emit("file_changed", payload);
                            cx.redraw();
                        }
                    }
                }
                "viewer_diff" => {
                    if result.seq != self.diff_wanted || !self.diff || self.path.is_none() {
                        continue;
                    }
                    let path = self.path.clone().unwrap_or_default();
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
                            self.diff_text = Some(text);
                            self.diff_error = None;
                            self.diff_truncated = truncated;
                            self.diff_loading = false;
                            self.diff_stats = Some(stats);
                            self.scroll = self.scroll.min(self.content_len().saturating_sub(1));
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
                        Ok(_) => continue,
                        Err(error) => {
                            self.diff_text = None;
                            self.diff_error = Some(error.clone());
                            self.diff_loading = false;
                            self.diff_truncated = false;
                            self.diff_stats = None;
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
            json!([{"types": ["text/*"], "rank": "default"}])
        );
        for method in ["open", "current_file", "show_diff", "line_range"] {
            assert!(json["api"]["methods"][method].is_object(), "{method}");
        }
        for event in ["file_changed", "diff_changed"] {
            assert!(json["api"]["events"][event].is_object(), "{event}");
        }
    }

    #[test]
    fn reads_capped_lossy_text() {
        let dir = env::temp_dir().join(format!(
            "rex-anix-viewer-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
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
}
