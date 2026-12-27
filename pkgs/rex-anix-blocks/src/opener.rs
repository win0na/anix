//! com.winona.anix.opener: a placeholder that opens the item in ttt through
//! the running server's CLI, reusing a live ttt window when possible.

use std::env;
use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use rex_block::ratatui::buffer::Buffer;
use rex_block::ratatui::style::{Color, Modifier, Style};
use rex_block::{Block, Cx, Error, Method, Spec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::jobs::Jobs;
use crate::{jobs, layout, log, paths, proc};

pub const CREATOR: &str = "com.winona.anix.opener";
const POLL_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenerOptions {}

pub struct Opener {
    id: String,
    session_id: String,
    path: Option<String>,
    status: String,
    error: Option<String>,
    wanted: u64,
    jobs: Jobs,
}

impl Opener {
    fn start_open(&mut self, item: layout::OpenItem, cx: &mut Cx<'_>) {
        self.path = Some(item.path.clone());
        self.status = "Opening…".into();
        self.error = None;
        let session_id = self.session_id.clone();
        let placeholder = self.id.clone();
        let started = self.jobs.start(cx, "opener", move || {
            opener_worker(&placeholder, &session_id, &item)
        });
        match started {
            Some(seq) => self.wanted = seq,
            None => {
                self.status = "Error".into();
                self.error = Some("the worker is not running".into());
            }
        }
        cx.redraw();
    }
}

impl Block for Opener {
    type Options = OpenerOptions;
    type State = ();

    fn spec() -> Spec {
        Spec::new(
            CREATOR,
            "Opener",
            "Open an item in ttt, reusing or creating a ttt split.",
        )
        .open(json!([{"types": ["*/*"], "rank": "fallback"}]))
        .method(
            Method::new("open", "Accept an item and open it in ttt.")
                .args(json!({
                    "items": {"type": "array"},
                    "index": {"type": "integer"},
                }))
                .returns_anything(),
        )
    }

    fn new(_: OpenerOptions, _: Option<()>, cx: &mut Cx<'_>) -> Result<Self, Error> {
        let id = cx.id().to_owned();
        jobs::register(&id);
        Ok(Self {
            id,
            session_id: cx.session_id().to_owned(),
            path: None,
            status: "Ready".into(),
            error: None,
            wanted: 0,
            jobs: Jobs::default(),
        })
    }

    fn state(&self) {}

    fn draw(&self, buffer: &mut Buffer) {
        let area = buffer.area;
        if area.height == 0 {
            return;
        }
        let width = usize::from(area.width).max(1);
        let mut header = " Opener".to_owned();
        if let Some(path) = &self.path {
            header.push_str(&format!("  {}", rex_block::files::shorten(path)));
        }
        buffer.set_string(0, 0, &header, Style::default().add_modifier(Modifier::BOLD));
        if area.height <= 1 {
            return;
        }
        let (text, style) = match &self.error {
            Some(error) => (format!("Error: {error}"), Style::default().fg(Color::Red)),
            None => (self.status.clone(), Style::default()),
        };
        let mut y = 1u16;
        let max_y = area.height;
        let chars: Vec<char> = text.chars().collect();
        let mut start = 0;
        loop {
            if y >= max_y {
                break;
            }
            let end = (start + width).min(chars.len());
            let piece: String = chars[start..end].iter().collect();
            buffer.set_string(0, y, &piece, style);
            y += 1;
            if end >= chars.len() {
                break;
            }
            start = end;
        }
    }

    fn call(&mut self, method: &str, args: Value, cx: &mut Cx<'_>) -> Result<Value, Error> {
        match method {
            "open" => {
                let item = layout::item_at(&args).map_err(Error::bad_request)?;
                self.start_open(item, cx);
                Ok(json!({}))
            }
            _ => Err(Error::method_not_found(method)),
        }
    }

    fn wake(&mut self, cx: &mut Cx<'_>) {
        let results = jobs::take_results(&self.id);
        for result in results {
            self.jobs.finish();
            if result.tag != "opener" || result.seq != self.wanted {
                continue;
            }
            match result.result {
                Ok(value) => {
                    self.error = None;
                    if value["close_error"].is_string() {
                        self.status = "Opened (placeholder still open)".into();
                    } else {
                        self.status = "Opened".into();
                    }
                    cx.redraw();
                }
                Err(error) => {
                    log::line(&format!("{}: opener failed: {error}", self.id));
                    self.status = "Error".into();
                    self.error = Some(error);
                    cx.redraw();
                }
            }
        }
        self.jobs.reschedule(cx);
    }
}

impl Drop for Opener {
    fn drop(&mut self) {
        jobs::unregister(&self.id);
    }
}

fn is_ttt_label(label: &str) -> bool {
    label == "ttt" || label.starts_with("ttt · ")
}

fn window_has_block(window: &Value, block_id: &str) -> bool {
    let Some(layers) = window["layers"].as_array() else {
        return false;
    };
    layers
        .iter()
        .any(|layer| layout_has_block(&layer["layout"], block_id))
}

fn layout_has_block(node: &Value, block_id: &str) -> bool {
    if node["block_id"].as_str() == Some(block_id) {
        return true;
    }
    if let Some(split) = node.get("split") {
        return layout_has_block(&split["before"], block_id)
            || layout_has_block(&split["after"], block_id);
    }
    false
}

pub fn find_window<'a>(view: &'a Value, window_id: &str) -> Option<&'a Value> {
    view["windows"]
        .as_array()?
        .iter()
        .find(|win| win["window_id"].as_str() == Some(window_id))
}

pub fn find_window_with_block(view: &Value, block_id: &str) -> Option<String> {
    for window in view["windows"].as_array()? {
        let Some(window_id) = window["window_id"].as_str() else {
            continue;
        };
        if window_has_block(window, block_id) {
            return Some(window_id.to_owned());
        }
    }
    None
}

pub fn find_window_ttt_block(view: &Value, window_id: &str) -> Option<String> {
    let window = find_window(view, window_id)?;
    for layer in window["layers"].as_array()? {
        let Some(blocks) = layer["blocks"].as_array() else {
            continue;
        };
        for block in blocks {
            let label = block["label"].as_str().unwrap_or_default();
            if is_ttt_label(label)
                && let Some(id) = block["block_id"].as_str()
                && layout_has_block(&layer["layout"], id)
            {
                return Some(id.to_owned());
            }
        }
    }
    None
}

fn is_below(above: [f64; 4], below: [f64; 4]) -> bool {
    (below[0] - above[0]).abs() < 0.001
        && (below[2] - above[2]).abs() < 0.001
        && below[1] > above[1]
}

/// The main pane to split for a new editor: the largest block that is not the
/// opener placeholder, the Tree, or an existing ttt pane.
fn best_ttt_anchor(window: &Value, placeholder: &str) -> Option<String> {
    let mut best: Option<(f64, String)> = None;
    for layer in window["layers"].as_array()? {
        let Some(blocks) = layer["blocks"].as_array() else {
            continue;
        };
        for block in blocks {
            let Some(id) = block["block_id"].as_str().filter(|id| !id.is_empty()) else {
                continue;
            };
            // Closed, hidden, or undone blocks can linger in `blocks`; only
            // blocks in the layer layout are actually visible.
            if !layout_has_block(&layer["layout"], id) {
                continue;
            }
            if id == placeholder
                || block["creator_name"].as_str() == Some(crate::tree::CREATOR)
                || is_ttt_label(block["label"].as_str().unwrap_or_default())
            {
                continue;
            }
            let Some(rect) = crate::tree::panel::block_rect_in_window(window, id) else {
                continue;
            };
            let area = rect[2] * rect[3];
            if area > 0.0 && best.as_ref().is_none_or(|(best_area, _)| area > *best_area) {
                best = Some((area, id.to_owned()));
            }
        }
    }
    best.map(|(_, id)| id)
}

fn move_ttt_body(session_id: &str, ttt: &str, anchor: &str) -> Value {
    json!({
        "session_id": session_id,
        "block_id": ttt,
        "anchor_block_id": anchor,
        "direction": "vertical",
        "side": "after",
        "ratio": 0.65,
    })
}

/// Keeps an existing ttt below the main pane instead of beside or below the
/// Tree. Returns whether a move was attempted.
fn move_ttt_below(session_id: &str, window: &Value, ttt: &str, anchor: &str) -> bool {
    let (Some(agent_rect), Some(ttt_rect)) = (
        crate::tree::panel::block_rect_in_window(window, anchor),
        crate::tree::panel::block_rect_in_window(window, ttt),
    ) else {
        return false;
    };
    if is_below(agent_rect, ttt_rect) {
        return false;
    }
    let body = move_ttt_body(session_id, ttt, anchor);
    match proc::api_call(session_id, "session.move_block", &body, "session.move_block") {
        Ok(_) => true,
        Err(error) => {
            log::line(&format!(
                "{ttt}: could not move ttt below {anchor}: {error}"
            ));
            false
        }
    }
}

fn live_ttt_socket(runtime_dir: &Path, uid: u32) -> bool {
    let socket_dir = runtime_dir.join(format!("ttt-{uid}"));
    let Ok(entries) = fs::read_dir(&socket_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("sock") {
            continue;
        }
        if UnixStream::connect(&path).is_ok() {
            return true;
        }
    }
    false
}

fn ttt_bin_dir(ttt: &Path) -> PathBuf {
    let parent = ttt
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent.is_absolute() {
        parent.to_path_buf()
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(parent))
            .unwrap_or_else(|_| parent.to_path_buf())
    }
}

fn wait_for_placeholder(session_id: &str, placeholder: &str) -> Result<(String, Value), String> {
    let deadline = Instant::now() + POLL_TIMEOUT;
    let mut last;
    loop {
        match proc::session_view(session_id) {
            Ok(view) => {
                if let Some(window_id) = find_window_with_block(&view, placeholder) {
                    return Ok((window_id, view));
                }
                last = format!("placeholder {placeholder} is not in a window yet");
            }
            Err(error) => last = error,
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "placeholder block did not appear in a window within 3s: {last}"
            ));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn close_placeholder(session_id: &str, placeholder: &str) -> Result<(), String> {
    match proc::block_close(session_id, placeholder) {
        Ok(()) => Ok(()),
        Err(error) => match proc::session_view(session_id) {
            Ok(view) if find_window_with_block(&view, placeholder).is_none() => {
                log::line(&format!(
                    "{placeholder}: close failed but the block is already gone: {error}"
                ));
                Ok(())
            }
            _ => Err(error),
        },
    }
}

fn forward_to_ttt(ttt: &Path, target: &str, cwd: &Path, runtime_dir: &Path) -> proc::CmdOutput {
    match proc::run(
        ttt,
        &[target.to_owned()],
        Some(cwd),
        &[("TMPDIR".into(), runtime_dir.to_string_lossy().into_owned())],
        proc::TTT_TIMEOUT,
        proc::MAX_TTT_OUTPUT,
    ) {
        Ok(output) => output,
        Err(error) => proc::CmdOutput {
            ok: false,
            code: None,
            stdout: String::new(),
            stderr: error,
            timed_out: false,
            stdout_truncated: false,
        },
    }
}

/// Runs on the shared worker. Returns `{target, reused, close_error?}` or an
/// error describing why nothing was replaced; the placeholder stays open on
/// error.
pub fn opener_worker(
    placeholder: &str,
    session_id: &str,
    item: &layout::OpenItem,
) -> Result<Value, String> {
    let ttt = proc::resolve_bin("REX_ANIX_TTT", "ttt")?;
    let (window_id, view) = wait_for_placeholder(session_id, placeholder)?;
    let runtime_dir = paths::runtime_dir(session_id, &window_id)?;
    paths::ensure_runtime_dir(&runtime_dir)?;

    // Input: the target is path[:line], and a directory is both cwd and target.
    let target = layout::target_arg(item);
    let cwd = layout::cwd_for(item);
    let uid = unsafe { libc::getuid() };
    let live_socket = live_ttt_socket(&runtime_dir, uid);
    let existing_ttt = find_window_ttt_block(&view, &window_id);

    if live_socket {
        if let Some(existing) = existing_ttt.clone() {
            log::line(&format!(
                "{placeholder}: trying existing ttt block {existing} in {window_id}"
            ));
            let forwarded = forward_to_ttt(&ttt, &target, &cwd, &runtime_dir);
            if forwarded.ok {
                let verified = proc::session_view(session_id).ok().is_some_and(|fresh| {
                    find_window(&fresh, &window_id)
                        .is_some_and(|window| window_has_block(window, &existing))
                });
                if verified {
                    if let Some(anchor) = find_window(&view, &window_id)
                        .and_then(|window| best_ttt_anchor(window, placeholder))
                    {
                        if let Some(window) = find_window(&view, &window_id) {
                            move_ttt_below(session_id, window, &existing, &anchor);
                        }
                    }
                    let close_error = match close_placeholder(session_id, placeholder) {
                        Ok(()) => None,
                        Err(error) => {
                            log::line(&format!(
                                "{placeholder}: could not close after reusing ttt: {error}"
                            ));
                            Some(error)
                        }
                    };
                    if let Err(error) = proc::focus_block(session_id, &existing) {
                        log::line(&format!(
                            "{placeholder}: could not focus ttt block {existing}: {error}"
                        ));
                    }
                    return Ok(json!({
                        "reused": true,
                        "target": existing,
                        "close_error": close_error,
                    }));
                }
                log::line(&format!(
                    "{placeholder}: ttt forward exited 0 but {existing} is not in {window_id}; creating a new split"
                ));
            } else {
                log::line(&format!(
                    "{placeholder}: ttt forward failed ({}); creating a new split",
                    forwarded.error_text("ttt")
                ));
            }
        }
    }

    let ttt_dir = ttt_bin_dir(&ttt);
    let anchor = find_window(&view, &window_id)
        .and_then(|window| best_ttt_anchor(window, placeholder))
        .unwrap_or_else(|| placeholder.to_owned());
    let body = layout::new_split_body(
        session_id,
        &anchor,
        &target,
        &cwd,
        &runtime_dir,
        &ttt_dir,
    );
    let split = proc::api_call(session_id, "session.new_split", &body, "session.new_split")?;
    let target_id = split["block_ids"]
        .as_array()
        .and_then(|ids| ids.iter().find_map(Value::as_str))
        .map(str::to_owned)
        .ok_or_else(|| "session.new_split did not return a block id".to_owned())?;
    let fresh = proc::session_view(session_id)
        .map_err(|e| format!("created ttt split but could not verify it: {e}"))?;
    if !find_window(&fresh, &window_id).is_some_and(|window| window_has_block(window, &target_id)) {
        return Err(format!(
            "created ttt split but block {target_id} is not in window {window_id}"
        ));
    }
    let close_error = match close_placeholder(session_id, placeholder) {
        Ok(()) => None,
        Err(error) => {
            log::line(&format!(
                "{placeholder}: could not close after creating ttt split: {error}"
            ));
            Some(error)
        }
    };
    Ok(json!({
        "reused": false,
        "target": target_id,
        "close_error": close_error,
    }))
}

/// Opens an item in ttt directly from the Tree without creating a placeholder
/// pane. A live ttt pane already in the tree window's layout is reused;
/// otherwise a new ttt split is created below the best anchor and focused.
pub(crate) fn open_from_tree(
    session_id: &str,
    tree_id: &str,
    item: &layout::OpenItem,
) -> Result<Value, String> {
    let ttt = proc::resolve_bin("REX_ANIX_TTT", "ttt")?;
    let view = proc::session_view(session_id)?;
    let window_id = find_window_with_block(&view, tree_id)
        .ok_or_else(|| format!("tree block {tree_id} is not in a window"))?;
    let runtime_dir = paths::runtime_dir(session_id, &window_id)?;
    paths::ensure_runtime_dir(&runtime_dir)?;

    let target = layout::target_arg(item);
    let cwd = layout::cwd_for(item);
    let uid = unsafe { libc::getuid() };
    let live_socket = live_ttt_socket(&runtime_dir, uid);
    let existing_ttt = find_window_ttt_block(&view, &window_id);

    if live_socket {
        if let Some(existing) = existing_ttt {
            log::line(&format!(
                "{tree_id}: trying existing ttt block {existing} in {window_id}"
            ));
            let forwarded = forward_to_ttt(&ttt, &target, &cwd, &runtime_dir);
            if forwarded.ok {
                let verified = proc::session_view(session_id).ok().filter(|fresh| {
                    find_window(fresh, &window_id)
                        .is_some_and(|window| window_has_block(window, &existing))
                });
                if let Some(fresh) = verified {
                    if let Some(window) = find_window(&fresh, &window_id) {
                        if let Some(anchor) = best_ttt_anchor(window, tree_id) {
                            move_ttt_below(session_id, window, &existing, &anchor);
                        }
                    }
                    if let Err(error) = proc::focus_block(session_id, &existing) {
                        log::line(&format!(
                            "{tree_id}: could not focus ttt block {existing}: {error}"
                        ));
                    }
                    if let Err(error) =
                        crate::tree::panel::assist_ipados_focus(session_id, tree_id, &existing)
                    {
                        log::line(&format!("{tree_id}: ipados focus assist failed: {error}"));
                    }
                    return Ok(json!({
                        "reused": true,
                        "target": existing,
                    }));
                }
                log::line(&format!(
                    "{tree_id}: ttt forward exited 0 but {existing} is not in {window_id} layout; creating a new split"
                ));
            } else {
                log::line(&format!(
                    "{tree_id}: ttt forward failed ({}); creating a new split",
                    forwarded.error_text("ttt")
                ));
            }
        }
    }

    let ttt_dir = ttt_bin_dir(&ttt);
    let anchor = find_window(&view, &window_id)
        .and_then(|window| best_ttt_anchor(window, tree_id))
        .unwrap_or_else(|| tree_id.to_owned());
    let body = layout::new_split_body(
        session_id,
        &anchor,
        &target,
        &cwd,
        &runtime_dir,
        &ttt_dir,
    );
    let split = proc::api_call(session_id, "session.new_split", &body, "session.new_split")?;
    let target_id = split["block_ids"]
        .as_array()
        .and_then(|ids| ids.iter().find_map(Value::as_str))
        .map(str::to_owned)
        .ok_or_else(|| "session.new_split did not return a block id".to_owned())?;
    let fresh = proc::session_view(session_id)
        .map_err(|e| format!("created ttt split but could not verify it: {e}"))?;
    if !find_window(&fresh, &window_id).is_some_and(|window| window_has_block(window, &target_id)) {
        return Err(format!(
            "created ttt split but block {target_id} is not in window {window_id} layout"
        ));
    }
    if let Err(error) = proc::focus_block(session_id, &target_id) {
        log::line(&format!(
            "{tree_id}: could not focus ttt block {target_id}: {error}"
        ));
    }
    if let Err(error) =
        crate::tree::panel::assist_ipados_focus(session_id, tree_id, &target_id)
    {
        log::line(&format!("{tree_id}: ipados focus assist failed: {error}"));
    }
    Ok(json!({
        "reused": false,
        "target": target_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::time::{SystemTime, UNIX_EPOCH};

    const MAX_SOCKET_PATH_BYTES: usize = 103;

    fn short_temp_root() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
        for _ in 0..64 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;
            let mut value = nanos
                ^ (std::process::id() as u64).rotate_left(17)
                ^ NEXT
                    .fetch_add(1, Ordering::Relaxed)
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut suffix = String::with_capacity(6);
            for _ in 0..6 {
                suffix.push(ALPHABET[(value % 36) as usize] as char);
                value /= 36;
            }
            let path = PathBuf::from(format!("/tmp/rx-{suffix}"));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
                    assert!(path.as_os_str().len() <= 16);
                    return path;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create {}: {error}", path.display()),
            }
        }
        panic!("could not create a unique short temp root under /tmp");
    }

    fn assert_socket_path_fits(path: &Path) {
        assert!(
            path.as_os_str().len() <= MAX_SOCKET_PATH_BYTES,
            "socket path exceeds the 103-byte Darwin sun_path limit: {}",
            path.display()
        );
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            Self(short_temp_root())
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_view() -> Value {
        json!({
            "windows": [{
                "window_id": "window:w1",
                "layers": [{
                    "kind": "tiled",
                    "layout": {
                        "split": {
                            "direction": "horizontal",
                            "before": {"block_id": "block:placeholder"},
                            "after": {"block_id": "block:ttt"}
                        }
                    },
                    "blocks": [
                        {"block_id": "block:placeholder", "label": "opener"},
                        {"block_id": "block:ttt", "label": "ttt · repo"},
                        {"block_id": "block:shell", "label": "shell"}
                    ]
                }]
            }]
        })
    }

    fn layout_view() -> Value {
        json!({
            "windows": [{
                "window_id": "window:w1",
                "layers": [{
                    "kind": "tiled",
                    "layout": {
                        "rect": [0, 0, 1, 1],
                        "split": {
                            "direction": "horizontal",
                            "ratio": 0.2,
                            "before": {
                                "rect": [0, 0, 0.2, 1],
                                "split": {
                                    "direction": "vertical",
                                    "ratio": 0.65,
                                    "before": {
                                        "rect": [0, 0, 0.2, 0.65],
                                        "block_id": "block:tree"
                                    },
                                    "after": {
                                        "rect": [0, 0.65, 0.2, 0.35],
                                        "block_id": "block:placeholder"
                                    }
                                }
                            },
                            "after": {
                                "rect": [0.2, 0, 0.8, 1],
                                "split": {
                                    "direction": "vertical",
                                    "ratio": 0.65,
                                    "before": {
                                        "rect": [0.2, 0, 0.8, 0.65],
                                        "block_id": "block:agent"
                                    },
                                    "after": {
                                        "rect": [0.2, 0.65, 0.8, 0.35],
                                        "block_id": "block:ttt"
                                    }
                                }
                            }
                        }
                    },
                    "blocks": [
                        {"block_id": "block:tree", "label": "Tree", "creator_name": "com.winona.anix.tree"},
                        {"block_id": "block:placeholder", "label": "Opener", "creator_name": "com.winona.anix.opener"},
                        {"block_id": "block:agent", "label": "shell", "creator_name": "com.superlogical.terminal"},
                        {"block_id": "block:ttt", "label": "ttt · anix", "creator_name": "com.superlogical.terminal"}
                    ]
                }]
            }]
        })
    }

    #[test]
    fn chooses_the_agent_pane_not_the_tree_or_ttt() {
        let view = layout_view();
        let window = find_window(&view, "window:w1").unwrap();
        assert_eq!(
            best_ttt_anchor(window, "block:placeholder").as_deref(),
            Some("block:agent")
        );
        let only_tree = json!({
            "layers": [{
                "layout": {
                    "rect": [0, 0, 1, 1],
                    "split": {
                        "direction": "vertical",
                        "before": {"rect": [0, 0, 1, 0.65], "block_id": "block:tree"},
                        "after": {"rect": [0, 0.65, 1, 0.35], "block_id": "block:placeholder"}
                    }
                },
                "blocks": [
                    {"block_id": "block:tree", "label": "Tree", "creator_name": "com.winona.anix.tree"},
                    {"block_id": "block:placeholder", "label": "Opener", "creator_name": "com.winona.anix.opener"}
                ]
            }]
        });
        assert_eq!(best_ttt_anchor(&only_tree, "block:placeholder"), None);
    }

    #[test]
    fn detects_when_ttt_is_not_below_the_agent() {
        let agent = [0.2, 0.0, 0.8, 0.65];
        assert!(is_below(agent, [0.2, 0.65, 0.8, 0.35]));
        assert!(!is_below(
            [0.2, 0.0, 0.8, 1.0],
            [0.0, 0.65, 0.2, 0.35]
        ));
        assert!(!is_below(agent, [0.2, 0.0, 0.8, 0.35]));
        assert!(!is_below(agent, [0.25, 0.65, 0.75, 0.35]));
        let body = move_ttt_body("session:1", "block:ttt", "block:agent");
        assert_eq!(body["session_id"], "session:1");
        assert_eq!(body["block_id"], "block:ttt");
        assert_eq!(body["anchor_block_id"], "block:agent");
        assert_eq!(body["direction"], "vertical");
        assert_eq!(body["side"], "after");
        assert_eq!(body["ratio"], 0.65);
    }

    #[test]
    fn accepts_no_options_and_has_the_open_claim() {
        assert!(serde_json::from_value::<OpenerOptions>(json!({})).is_ok());
        assert!(serde_json::from_value::<OpenerOptions>(json!({"unknown": 1})).is_err());
        let spec = <Opener as Block>::spec().to_json();
        assert_eq!(spec["name"], CREATOR);
        assert_eq!(
            spec["flavors"][0]["open"],
            json!([{"types": ["*/*"], "rank": "fallback"}])
        );
        assert!(spec["api"]["methods"]["open"].is_object());
    }

    #[test]
    fn finds_windows_blocks_and_ttt_labels() {
        let view = sample_view();
        assert_eq!(
            find_window_with_block(&view, "block:placeholder").as_deref(),
            Some("window:w1")
        );
        assert_eq!(find_window_with_block(&view, "block:missing"), None);
        assert_eq!(
            find_window_ttt_block(&view, "window:w1").as_deref(),
            Some("block:ttt")
        );
        assert!(window_has_block(&view["windows"][0], "block:placeholder"));
        assert!(!window_has_block(&view["windows"][0], "block:none"));
        assert!(is_ttt_label("ttt"));
        assert!(is_ttt_label("ttt · project"));
        assert!(!is_ttt_label("ttt-project"));
        assert!(!is_ttt_label("shell"));
        assert_eq!(find_window(&view, "window:missing"), None);
    }

    #[test]
    fn ignores_blocks_absent_from_the_layout() {
        let closed = json!({
            "windows": [{
                "window_id": "window:w1",
                "layers": [{
                    "kind": "tiled",
                    "layout": {
                        "rect": [0, 0, 1, 1],
                        "split": {
                            "direction": "horizontal",
                            "ratio": 0.2,
                            "before": {"rect": [0, 0, 0.2, 1], "block_id": "block:tree"},
                            "after": {"rect": [0.2, 0, 0.8, 1], "block_id": "block:agent"}
                        }
                    },
                    "blocks": [
                        {"block_id": "block:tree", "label": "Tree", "creator_name": "com.winona.anix.tree"},
                        {"block_id": "block:agent", "label": "shell", "creator_name": "com.superlogical.terminal"},
                        {"block_id": "block:ttt", "label": "ttt · anix", "creator_name": "com.superlogical.terminal"}
                    ]
                }]
            }]
        });
        assert_eq!(find_window_ttt_block(&closed, "window:w1"), None);
        assert_eq!(find_window_with_block(&closed, "block:ttt"), None);
        let window = find_window(&closed, "window:w1").unwrap();
        assert!(!window_has_block(window, "block:ttt"));
        // A closed ttt lingering in `blocks` is not reused and does not
        // suppress the anchor for a new ttt split.
        assert_eq!(
            best_ttt_anchor(window, "block:tree").as_deref(),
            Some("block:agent")
        );

        // Closed siblings are ignored for the anchor too; a window with only
        // the tree in its layout falls back to the tree id at the call site.
        let only_tree = json!({
            "windows": [{
                "window_id": "window:w2",
                "layers": [{
                    "layout": {"rect": [0, 0, 1, 1], "block_id": "block:tree"},
                    "blocks": [
                        {"block_id": "block:tree", "label": "Tree", "creator_name": "com.winona.anix.tree"},
                        {"block_id": "block:ttt", "label": "ttt", "creator_name": "com.superlogical.terminal"},
                        {"block_id": "block:agent", "label": "shell", "creator_name": "com.superlogical.terminal"}
                    ]
                }]
            }]
        });
        assert_eq!(find_window_ttt_block(&only_tree, "window:w2"), None);
        let window = find_window(&only_tree, "window:w2").unwrap();
        assert_eq!(best_ttt_anchor(window, "block:tree"), None);

        // Placeholder verification still works when the placeholder is in the
        // layout, and a laid-out ttt pane is detected and excluded from anchors.
        let open = layout_view();
        let window = find_window(&open, "window:w1").unwrap();
        assert!(window_has_block(window, "block:placeholder"));
        assert!(window_has_block(window, "block:ttt"));
        assert_eq!(
            find_window_ttt_block(&open, "window:w1").as_deref(),
            Some("block:ttt")
        );
        assert_eq!(
            find_window_with_block(&open, "block:placeholder").as_deref(),
            Some("window:w1")
        );
        assert_eq!(find_window_ttt_block(&open, "window:missing"), None);
        assert_eq!(
            best_ttt_anchor(window, "block:tree").as_deref(),
            Some("block:agent")
        );
        assert_eq!(
            best_ttt_anchor(window, "block:placeholder").as_deref(),
            Some("block:agent")
        );
    }

    #[test]
    fn probes_live_ttt_sockets() {
        let temp = TempDir::new();
        let dir = &temp.0;
        let uid = unsafe { libc::getuid() };
        fs::create_dir_all(dir.join(format!("ttt-{uid}"))).unwrap();
        assert!(!live_ttt_socket(dir, uid));
        let socket_path = dir.join(format!("ttt-{uid}/1.sock"));
        assert_socket_path_fits(&socket_path);
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        assert!(live_ttt_socket(dir, uid));
        drop(listener);
        fs::remove_file(&socket_path).unwrap();
        fs::write(&socket_path, "stale").unwrap();
        assert!(!live_ttt_socket(dir, uid));
    }
}
