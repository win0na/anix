//! Viewer panel discovery, split anchoring, and the worker open flow shared by
//! every tree action that opens or previews a file.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::{layout, log, proc};

pub const VIEWER_CREATOR: &str = "com.winona.anix.viewer";
pub const VIEWER_FLAVOR: &str = "com.winona.anix.viewer.default";
pub const VIEWER_LABEL: &str = "Viewer";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub anchor_id: Option<String>,
    pub window_id: Option<String>,
    pub kind: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerRequest {
    pub path: Option<String>,
    pub name: Option<String>,
    pub line: Option<u32>,
    pub mode: String,
    pub diff: bool,
    pub force: bool,
    pub focus: bool,
    pub diff_base: Option<String>,
}

impl ViewerRequest {
    pub fn preview(path: String, name: Option<String>, diff_base: Option<String>) -> Self {
        Self {
            path: Some(path),
            name,
            line: None,
            mode: "preview".into(),
            diff: false,
            force: false,
            focus: false,
            diff_base,
        }
    }
}

pub fn window_by_id<'a>(view: &'a Value, window_id: &str) -> Option<&'a Value> {
    view["windows"]
        .as_array()?
        .iter()
        .find(|window| window["window_id"].as_str() == Some(window_id))
}

pub fn layout_contains_block(node: &Value, block_id: &str) -> bool {
    if node["block_id"].as_str() == Some(block_id) {
        return true;
    }
    if let Some(split) = node.get("split") {
        return layout_contains_block(&split["before"], block_id)
            || layout_contains_block(&split["after"], block_id);
    }
    false
}

pub fn window_contains_block(window: &Value, block_id: &str) -> bool {
    let Some(layers) = window["layers"].as_array() else {
        return false;
    };
    for layer in layers {
        if let Some(blocks) = layer["blocks"].as_array()
            && blocks
                .iter()
                .any(|block| block["block_id"].as_str() == Some(block_id))
        {
            return true;
        }
        if layout_contains_block(&layer["layout"], block_id) {
            return true;
        }
    }
    false
}

pub fn window_id_with_block(view: &Value, block_id: &str) -> Option<String> {
    for window in view["windows"].as_array()? {
        if window_contains_block(window, block_id) {
            return window["window_id"].as_str().map(str::to_owned);
        }
    }
    None
}

pub fn viewer_blocks(window: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(layers) = window["layers"].as_array() else {
        return out;
    };
    for layer in layers {
        let Some(blocks) = layer["blocks"].as_array() else {
            continue;
        };
        for block in blocks {
            if block["creator_name"].as_str() == Some(VIEWER_CREATOR)
                && let Some(id) = block["block_id"].as_str()
                && !out.iter().any(|known| known == id)
            {
                out.push(id.to_owned());
            }
        }
    }
    out
}

/// The viewer to reuse in a window: the focused viewer when there is one,
/// otherwise the first viewer in block order.
pub fn find_viewer_in_window(window: &Value) -> Option<String> {
    let viewers = viewer_blocks(window);
    if let Some(focused) = window["focused_block_id"].as_str()
        && viewers.iter().any(|viewer| viewer == focused)
    {
        return Some(focused.to_owned());
    }
    viewers.into_iter().next()
}

#[allow(dead_code)]
pub fn focused_block_id(view: &Value, window_id: &str) -> Option<String> {
    window_by_id(view, window_id)
        .and_then(|window| window["focused_block_id"].as_str())
        .map(str::to_owned)
}

/// Whether an open action should move focus to the viewer. Only the newest
/// action may change focus, and preview opens never do.
pub fn should_focus(request_focus: bool, latest: u64, generation: u64) -> bool {
    request_focus && latest == generation
}

fn is_stale(latest: u64, generation: u64) -> bool {
    latest != generation
}

/// Runs the focus call for a current open action when focus was requested.
/// Returns whether focus was attempted.
fn focus_viewer(
    request_focus: bool,
    latest: u64,
    generation: u64,
    focus: impl FnOnce() -> Result<(), String>,
) -> Result<bool, String> {
    if !should_focus(request_focus, latest, generation) {
        return Ok(false);
    }
    focus().map_err(|error| format!("could not focus viewer: {error}"))?;
    Ok(true)
}

const IPC_FOCUS_MAX_STEPS: usize = 8;
const IPC_FOCUS_POLL_ATTEMPTS: usize = 5;
const IPC_FOCUS_POLL_INTERVAL: Duration = Duration::from_millis(20);
const CLIENT_PERFORM_TIMEOUT_MS: u64 = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneDirection {
    Left,
    Right,
    Up,
    Down,
}

impl PaneDirection {
    fn action(self) -> &'static str {
        match self {
            Self::Left => "pane.focus.left",
            Self::Right => "pane.focus.right",
            Self::Up => "pane.focus.up",
            Self::Down => "pane.focus.down",
        }
    }
}

/// Ordered pane.focus directions that move from `current` toward `target`.
/// Horizontal directions are preferred; the vertical direction is the
/// alternate when both axes differ.
fn direction_candidates(target: [f64; 4], current: [f64; 4]) -> Vec<PaneDirection> {
    let center_x = target[0] + target[2] / 2.0;
    let center_y = target[1] + target[3] / 2.0;
    let mut out = Vec::new();
    if center_x > current[0] + current[2] {
        out.push(PaneDirection::Right);
    } else if center_x < current[0] {
        out.push(PaneDirection::Left);
    }
    if center_y > current[1] + current[3] {
        out.push(PaneDirection::Down);
    } else if center_y < current[1] {
        out.push(PaneDirection::Up);
    }
    out
}

fn client_perform_body(client_id: &str, action: &str, session_id: &str) -> Value {
    json!({
        "client_id": client_id,
        "action": action,
        "session_id": session_id,
        "timeout_ms": CLIENT_PERFORM_TIMEOUT_MS,
    })
}

/// Extracts client ids for app clients on iPadOS attached to `session_id`.
/// Tolerates the observed `{"clients": [...]}` shape as well as a top-level
/// array, a `result.clients` wrapper, flat kind/platform fields, and either
/// `client_id` or `id`.
fn ios_client_ids(response: &Value, session_id: &str) -> Vec<String> {
    let clients = response
        .get("clients")
        .and_then(Value::as_array)
        .or_else(|| response.as_array())
        .or_else(|| {
            response
                .get("result")
                .and_then(|result| result.get("clients"))
                .and_then(Value::as_array)
        });
    let Some(clients) = clients else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for client in clients {
        let info = client.get("info").unwrap_or(client);
        let kind = info
            .get("kind")
            .and_then(Value::as_str)
            .or_else(|| client.get("kind").and_then(Value::as_str));
        let platform = info
            .get("platform")
            .and_then(Value::as_str)
            .or_else(|| client.get("platform").and_then(Value::as_str));
        if kind != Some("app") || platform != Some("ios") {
            continue;
        }
        let sessions = client
            .get("session_ids")
            .and_then(Value::as_array)
            .or_else(|| info.get("session_ids").and_then(Value::as_array))
            .or_else(|| client.get("sessions").and_then(Value::as_array));
        let attached = sessions.is_some_and(|sessions| {
            sessions.iter().any(|entry| {
                entry.as_str() == Some(session_id)
                    || entry.get("session_id").and_then(Value::as_str) == Some(session_id)
            })
        }) || client.get("session_id").and_then(Value::as_str) == Some(session_id);
        if !attached {
            continue;
        }
        let id = client
            .get("client_id")
            .and_then(Value::as_str)
            .or_else(|| client.get("id").and_then(Value::as_str))
            .or_else(|| info.get("client_id").and_then(Value::as_str))
            .or_else(|| info.get("id").and_then(Value::as_str));
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            ids.push(id.to_owned());
        }
    }
    ids
}

fn focus_assist_window<'a>(
    view: &'a Value,
    target_id: &str,
    current_id: &str,
    origin_id: &str,
) -> Option<&'a Value> {
    let windows = view["windows"].as_array()?;
    let has = |window: &Value, block_id: &str| {
        window["layers"].as_array().is_some_and(|layers| {
            layers
                .iter()
                .any(|layer| layout_contains_block(&layer["layout"], block_id))
        })
    };
    windows
        .iter()
        .find(|window| has(window, target_id) && has(window, current_id))
        .or_else(|| windows.iter().find(|window| has(window, target_id) && has(window, origin_id)))
        .or_else(|| windows.iter().find(|window| has(window, target_id)))
        .or_else(|| windows.iter().find(|window| has(window, current_id)))
}

fn reported_focus(view: &Value, window_id: Option<&str>) -> Option<String> {
    if let Some(window_id) = window_id
        && let Some(focused) = focused_block_id(view, window_id)
    {
        return Some(focused);
    }
    if let Some(active) = view["active_window_id"].as_str()
        && let Some(focused) = focused_block_id(view, active)
    {
        return Some(focused);
    }
    view["windows"].as_array()?.iter().find_map(|window| {
        window["focused_block_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    })
}

fn poll_focus_after_action(
    session_id: &str,
    window_id: &str,
    target_id: &str,
) -> Result<Option<String>, String> {
    let mut last = None;
    for attempt in 0..IPC_FOCUS_POLL_ATTEMPTS {
        let view = proc::session_view(session_id)?;
        let focused = reported_focus(&view, (!window_id.is_empty()).then_some(window_id));
        if focused.as_deref() == Some(target_id) {
            return Ok(focused);
        }
        last = focused;
        if attempt + 1 < IPC_FOCUS_POLL_ATTEMPTS {
            thread::sleep(IPC_FOCUS_POLL_INTERVAL);
        }
    }
    Ok(last)
}

/// Best-effort visual focus assist for iPadOS app clients, whose UI does not
/// follow server focus changes. Drives `client.perform` pane.focus actions from
/// `origin_id` toward `target_id`, which the caller just focused on the server.
/// Returns whether the target focus was observed, or Ok(false) when no unique
/// iPadOS client, blocks, or route are available. Errors are returned for the
/// caller to log and must never fail the open operation.
pub(crate) fn assist_ipados_focus(
    session_id: &str,
    origin_id: &str,
    target_id: &str,
) -> Result<bool, String> {
    let response = proc::api_call(session_id, "client.list", &json!({}), "client.list")?;
    let mut ids = ios_client_ids(&response, session_id);
    if ids.len() > 1 {
        log::line(&format!(
            "ipados focus assist: {} ios clients attached to {session_id}; skipping",
            ids.len()
        ));
        return Ok(false);
    }
    let Some(client_id) = ids.pop() else {
        return Ok(false);
    };
    if origin_id == target_id {
        return Ok(true);
    }

    let mut current = origin_id.to_owned();
    let mut visited = HashSet::new();
    visited.insert(current.clone());
    let mut steps = 0usize;

    while steps < IPC_FOCUS_MAX_STEPS {
        let view = proc::session_view(session_id)?;
        let Some(window) = focus_assist_window(&view, target_id, &current, origin_id) else {
            return Ok(false);
        };
        let window_id = window["window_id"].as_str().unwrap_or_default().to_owned();
        let (Some(target_rect), Some(current_rect)) = (
            block_rect_in_window(window, target_id),
            block_rect_in_window(window, &current),
        ) else {
            return Ok(false);
        };
        let candidates = direction_candidates(target_rect, current_rect);
        if candidates.is_empty() {
            return Ok(false);
        }
        let before = current.clone();
        let mut advanced = false;
        for direction in candidates {
            if steps >= IPC_FOCUS_MAX_STEPS {
                break;
            }
            steps += 1;
            let body = client_perform_body(&client_id, direction.action(), session_id);
            proc::api_call(session_id, "client.perform", &body, "client.perform")?;
            let reported = poll_focus_after_action(session_id, &window_id, target_id)?;
            if let Some(focus) = reported {
                if focus == target_id {
                    return Ok(true);
                }
                if focus != before {
                    current = focus;
                    advanced = true;
                    break;
                }
            }
            // No focus change: try the alternate direction if one exists.
        }
        if !advanced {
            break;
        }
        if !visited.insert(current.clone()) {
            break;
        }
    }
    Ok(false)
}

fn collect_layout_blocks(node: &Value, out: &mut Vec<String>) {
    if let Some(id) = node["block_id"].as_str()
        && !id.is_empty()
    {
        out.push(id.to_owned());
    }
    if let Some(split) = node.get("split") {
        collect_layout_blocks(&split["before"], out);
        collect_layout_blocks(&split["after"], out);
    }
}

pub fn block_rect(node: &Value, block_id: &str) -> Option<[f64; 4]> {
    if node["block_id"].as_str() == Some(block_id) {
        let rect = node["rect"].as_array()?;
        if rect.len() == 4 {
            let mut out = [0.0; 4];
            for (index, value) in rect.iter().enumerate() {
                out[index] = value.as_f64()?;
            }
            return Some(out);
        }
    }
    if let Some(split) = node.get("split") {
        return block_rect(&split["before"], block_id)
            .or_else(|| block_rect(&split["after"], block_id));
    }
    None
}

pub fn block_rect_in_window(window: &Value, block_id: &str) -> Option<[f64; 4]> {
    window["layers"]
        .as_array()?
        .iter()
        .find_map(|layer| block_rect(&layer["layout"], block_id))
}

fn fallback_anchor(window: &Value, layout: &Value, kind: &'static str) -> Anchor {
    if let Some(split_id) = layout["split"]["split_id"]
        .as_str()
        .filter(|id| !id.is_empty())
    {
        return Anchor {
            anchor_id: Some(split_id.to_owned()),
            window_id: None,
            kind,
        };
    }
    if let Some(window_id) = window["window_id"].as_str().filter(|id| !id.is_empty()) {
        return Anchor {
            anchor_id: None,
            window_id: Some(window_id.to_owned()),
            kind: "window",
        };
    }
    Anchor {
        anchor_id: None,
        window_id: None,
        kind: "none",
    }
}

fn anchor_for_layer(window: &Value, layer: &Value, layout: &Value, tree_id: &str) -> Anchor {
    // Prefer a non-tree sibling block so splitting it leaves the tree's own
    // rectangle untouched.
    let mut layout_blocks = Vec::new();
    collect_layout_blocks(layout, &mut layout_blocks);
    if let Some(sibling) = layout_blocks.iter().find(|id| id.as_str() != tree_id) {
        return Anchor {
            anchor_id: Some(sibling.clone()),
            window_id: None,
            kind: "sibling-block",
        };
    }
    if let Some(blocks) = layer["blocks"].as_array()
        && let Some(sibling) = blocks
            .iter()
            .filter_map(|block| block["block_id"].as_str())
            .find(|id| *id != tree_id)
    {
        return Anchor {
            anchor_id: Some(sibling.to_owned()),
            window_id: None,
            kind: "sibling-block",
        };
    }
    if let Some(layers) = window["layers"].as_array() {
        for other in layers {
            let mut ids = Vec::new();
            collect_layout_blocks(&other["layout"], &mut ids);
            if let Some(sibling) = ids.iter().find(|id| id.as_str() != tree_id) {
                return Anchor {
                    anchor_id: Some(sibling.clone()),
                    window_id: None,
                    kind: "sibling-block",
                };
            }
        }
    }
    if let Some(root_block) = layout["block_id"].as_str()
        && root_block != tree_id
        && !root_block.is_empty()
    {
        return Anchor {
            anchor_id: Some(root_block.to_owned()),
            window_id: None,
            kind: "root-block",
        };
    }
    fallback_anchor(window, layout, "root-split")
}

/// Chooses the split anchor for a new viewer next to the tree's window.
/// Anchoring on the tree block itself is avoided when any sibling or split is
/// available so the 20% tree pane is not shrunk.
pub fn viewer_anchor(window: &Value, tree_id: &str) -> Anchor {
    if let Some(layers) = window["layers"].as_array() {
        for layer in layers {
            let layout = &layer["layout"];
            if layout_contains_block(layout, tree_id) {
                return anchor_for_layer(window, layer, layout, tree_id);
            }
        }
    }
    if let Some(layers) = window["layers"].as_array() {
        for layer in layers {
            if let Some(split_id) = layer["layout"]["split"]["split_id"]
                .as_str()
                .filter(|id| !id.is_empty())
            {
                return Anchor {
                    anchor_id: Some(split_id.to_owned()),
                    window_id: None,
                    kind: "root-split",
                };
            }
        }
        for layer in layers {
            if let Some(blocks) = layer["blocks"].as_array()
                && let Some(sibling) = blocks
                    .iter()
                    .filter_map(|block| block["block_id"].as_str())
                    .find(|id| *id != tree_id)
            {
                return Anchor {
                    anchor_id: Some(sibling.to_owned()),
                    window_id: None,
                    kind: "sibling-block",
                };
            }
        }
    }
    if let Some(window_id) = window["window_id"].as_str().filter(|id| !id.is_empty()) {
        return Anchor {
            anchor_id: None,
            window_id: Some(window_id.to_owned()),
            kind: "window",
        };
    }
    Anchor {
        anchor_id: None,
        window_id: None,
        kind: "none",
    }
}

fn file_item_with_line(path: &str, name: Option<&str>, line: Option<u32>) -> Value {
    let mut item = layout::file_item(path, name);
    if let Some(line) = line
        && let Some(object) = item.as_object_mut()
    {
        object.insert("line".into(), json!(line));
    }
    item
}

/// Frozen unified viewer `open` arguments.
pub fn open_args(request: &ViewerRequest) -> Value {
    let items: Vec<Value> = match &request.path {
        Some(path) => vec![file_item_with_line(
            path,
            request.name.as_deref(),
            request.line,
        )],
        None => Vec::new(),
    };
    let mut args = json!({
        "items": items,
        "mode": request.mode,
        "index": 0,
    });
    if request.diff {
        args["diff"] = json!(true);
    }
    if request.force {
        args["force"] = json!(true);
    }
    // Rex validates `diff_base` as a string; send an empty string to clear it
    // instead of null, which the Viewer maps to the same Clear behavior.
    args["diff_base"] = match &request.diff_base {
        Some(base) => json!(base),
        None => json!(""),
    };
    args
}

pub fn new_split_body(
    session_id: &str,
    anchor: &Anchor,
    root: &str,
    path: Option<&str>,
    mode: &str,
    focus: bool,
) -> Value {
    let mut options = serde_json::Map::new();
    options.insert("root".into(), json!(root));
    // A Viewer created with `options.path` starts with a normal tab. Preview
    // opens leave the new Viewer empty so the follow-up open creates the
    // preview tab.
    if mode != "preview"
        && let Some(path) = path
    {
        options.insert("path".into(), json!(path));
    }
    let mut body = json!({
        "session_id": session_id,
        "direction": "vertical",
        "side": "after",
        "ratio": 0.65,
        "focus": focus,
        "layout": {
            "block": {
                "flavor": VIEWER_FLAVOR,
                "label": VIEWER_LABEL,
                "options": Value::Object(options),
            }
        }
    });
    if let Some(anchor_id) = &anchor.anchor_id {
        body["anchor_id"] = json!(anchor_id);
    } else if let Some(window_id) = &anchor.window_id {
        body["window_id"] = json!(window_id);
    }
    body
}

fn call_open(session_id: &str, viewer_id: &str, args: &Value) -> Result<Value, String> {
    let body = json!({
        "session_id": session_id,
        "block_id": viewer_id,
        "method": "open",
        "args": args,
    });
    proc::api_call(session_id, "block.method", &body, "viewer open")
}

/// Runs on the shared worker. Finds or creates the Viewer in the tree's
/// window, sends the frozen `open` arguments, and focuses it only for the
/// newest action generation.
pub fn open_viewer_worker(
    session_id: &str,
    tree_id: &str,
    root: &str,
    request: &ViewerRequest,
    latest_generation: &AtomicU64,
    generation: u64,
) -> Result<Value, String> {
    if latest_generation.load(Ordering::SeqCst) != generation {
        return Ok(json!({"skipped": true}));
    }
    let mut view = proc::session_view(session_id)?;
    let window_id = window_id_with_block(&view, tree_id)
        .ok_or_else(|| format!("tree block {tree_id} is not in a window"))?;
    let args = open_args(request);
    let mut viewer_id: Option<String> = None;
    let mut reused = false;

    if let Some(window) = window_by_id(&view, &window_id)
        && let Some(existing) = find_viewer_in_window(window)
    {
        if request.path.is_none() {
            viewer_id = Some(existing);
            reused = true;
        } else {
            match call_open(session_id, &existing, &args) {
                Ok(_) => {
                    viewer_id = Some(existing);
                    reused = true;
                }
                Err(error) => {
                    log::line(&format!(
                        "{tree_id}: viewer open on {existing} failed: {error}"
                    ));
                    view = proc::session_view(session_id)?;
                    if let Some(fresh_window) = window_by_id(&view, &window_id)
                        && let Some(retry) = find_viewer_in_window(fresh_window)
                        && retry != existing
                    {
                        match call_open(session_id, &retry, &args) {
                            Ok(_) => {
                                viewer_id = Some(retry);
                                reused = true;
                            }
                            Err(error) => {
                                log::line(&format!(
                                    "{tree_id}: viewer open on {retry} failed: {error}"
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    let created;
    if viewer_id.is_none() {
        if latest_generation.load(Ordering::SeqCst) != generation {
            return Ok(json!({"skipped": true}));
        }
        if let Ok(fresh) = proc::session_view(session_id)
            && window_by_id(&fresh, &window_id).is_some()
        {
            view = fresh;
        }
        let window = window_by_id(&view, &window_id)
            .ok_or_else(|| format!("window {window_id} disappeared"))?;
        let anchor = viewer_anchor(window, tree_id);
        if anchor.anchor_id.is_none() && anchor.window_id.is_none() {
            return Err("cannot find a split anchor for the viewer".into());
        }
        let tree_rect_before = block_rect_in_window(window, tree_id);
        let focus_now = request.focus && latest_generation.load(Ordering::SeqCst) == generation;
        let body = new_split_body(
            session_id,
            &anchor,
            root,
            request.path.as_deref(),
            &request.mode,
            focus_now,
        );
        let split = proc::api_call(session_id, "session.new_split", &body, "session.new_split")?;
        let id = split["block_ids"]
            .as_array()
            .and_then(|ids| ids.iter().find_map(Value::as_str))
            .map(str::to_owned)
            .ok_or_else(|| "session.new_split did not return a block id".to_owned())?;
        if request.path.is_some()
            && let Err(error) = call_open(session_id, &id, &args)
        {
            log::line(&format!(
                "{tree_id}: viewer open on new block {id} failed: {error}"
            ));
            return Err(format!("viewer open failed: {error}"));
        }
        if let Ok(fresh) = proc::session_view(session_id)
            && let Some(fresh_window) = window_by_id(&fresh, &window_id)
        {
            if !window_contains_block(fresh_window, &id) {
                return Err(format!("created viewer {id} is not in window {window_id}"));
            }
            if let (Some(before), Some(after)) = (
                tree_rect_before,
                block_rect_in_window(fresh_window, tree_id),
            ) && (before[2] - after[2]).abs() > 0.001
            {
                log::line(&format!(
                    "{tree_id}: tree width changed from {} to {} after creating viewer {id}",
                    before[2], after[2]
                ));
            }
        }
        viewer_id = Some(id);
        created = true;
    } else {
        created = false;
    }

    let viewer = viewer_id.expect("viewer id was found or created");
    let focused = focus_viewer(
        request.focus,
        latest_generation.load(Ordering::SeqCst),
        generation,
        || proc::focus_block(session_id, &viewer),
    )?;
    if focused
        && latest_generation.load(Ordering::SeqCst) == generation
        && let Err(error) = assist_ipados_focus(session_id, tree_id, &viewer)
    {
        log::line(&format!("{tree_id}: ipados focus assist failed: {error}"));
    }
    Ok(json!({
        "viewer_id": viewer,
        "reused": reused,
        "created": created,
        "mode": request.mode,
        "diff": request.diff,
    }))
}

fn close_preview_outcome(payload: &Value) -> (bool, usize) {
    let closed = payload["closed"].as_bool().unwrap_or(false);
    let tab_count = payload["tab_count"].as_u64().unwrap_or(0) as usize;
    (closed, tab_count)
}

fn should_remove_viewer_pane(closed: bool, tab_count: usize) -> bool {
    closed && tab_count == 0
}

/// Runs on the shared worker. Asks the viewer in the tree's window to close
/// its preview tab and closes the viewer pane when no tabs remain. Focus is
/// never moved to the viewer.
pub fn close_preview_worker(
    session_id: &str,
    tree_id: &str,
    latest_generation: &AtomicU64,
    generation: u64,
) -> Result<Value, String> {
    if is_stale(latest_generation.load(Ordering::SeqCst), generation) {
        return Ok(json!({"skipped": true}));
    }
    let view = proc::session_view(session_id)?;
    let window_id = window_id_with_block(&view, tree_id)
        .ok_or_else(|| format!("tree block {tree_id} is not in a window"))?;
    let Some(viewer) = window_by_id(&view, &window_id).and_then(find_viewer_in_window) else {
        return Ok(json!({"closed": false, "missing": true}));
    };
    let body = json!({
        "session_id": session_id,
        "block_id": viewer,
        "method": "close_preview",
        "args": {},
    });
    let payload = proc::api_call(session_id, "block.method", &body, "viewer close_preview")?;
    let (closed, tab_count) = close_preview_outcome(&payload);
    let mut removed_pane = false;
    if should_remove_viewer_pane(closed, tab_count) {
        match proc::block_close(session_id, &viewer) {
            Ok(()) => removed_pane = true,
            Err(error) => {
                log::line(&format!(
                    "{tree_id}: could not close empty viewer {viewer}: {error}"
                ));
            }
        }
    }
    Ok(json!({
        "closed": closed,
        "tab_count": tab_count,
        "removed_pane": removed_pane,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_view() -> Value {
        json!({
            "revision": 4,
            "session_id": "session:1",
            "active_window_id": "window:1",
            "windows": [{
                "window_id": "window:1",
                "label": "work",
                "focused_block_id": "block:tree",
                "layers": [{
                    "layer_id": "layer:1",
                    "kind": "tiled",
                    "bounds": [0, 0, 1, 1],
                    "layout": {
                        "rect": [0, 0, 1, 1],
                        "split": {
                            "split_id": "split:root",
                            "direction": "horizontal",
                            "ratio": 0.2,
                            "before": {
                                "rect": [0, 0, 0.2, 1],
                                "block_id": "block:tree"
                            },
                            "after": {
                                "rect": [0.2, 0, 0.8, 1],
                                "block_id": "block:shell"
                            }
                        }
                    },
                    "blocks": [
                        {"block_id": "block:tree", "label": "Tree", "creator_name": "com.winona.anix.tree", "flavor": "com.winona.anix.tree.default"},
                        {"block_id": "block:shell", "label": "shell", "creator_name": "com.superlogical.terminal", "flavor": "com.superlogical.terminal.shell"}
                    ]
                }]
            }]
        })
    }

    #[test]
    fn finds_windows_and_blocks_in_layouts() {
        let view = sample_view();
        assert_eq!(
            window_id_with_block(&view, "block:tree").as_deref(),
            Some("window:1")
        );
        assert_eq!(window_id_with_block(&view, "block:missing"), None);
        let window = window_by_id(&view, "window:1").unwrap();
        assert!(window_contains_block(window, "block:shell"));
        assert!(!window_contains_block(window, "block:missing"));
        assert_eq!(
            focused_block_id(&view, "window:1").as_deref(),
            Some("block:tree")
        );
        assert_eq!(
            block_rect_in_window(window, "block:tree"),
            Some([0.0, 0.0, 0.2, 1.0])
        );
        assert_eq!(
            block_rect_in_window(window, "block:shell"),
            Some([0.2, 0.0, 0.8, 1.0])
        );
        assert_eq!(block_rect_in_window(window, "block:missing"), None);
    }

    #[test]
    fn finds_and_prefers_the_focused_viewer() {
        let mut view = sample_view();
        let layers = view["windows"][0]["layers"].as_array_mut().unwrap();
        layers[0]["blocks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"block_id": "block:viewer2", "label": "Viewer", "creator_name": VIEWER_CREATOR, "flavor": VIEWER_FLAVOR}));
        layers[0]["blocks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"block_id": "block:viewer1", "label": "Viewer", "creator_name": VIEWER_CREATOR, "flavor": VIEWER_FLAVOR}));
        let window = window_by_id(&view, "window:1").unwrap();
        assert_eq!(
            find_viewer_in_window(window).as_deref(),
            Some("block:viewer2")
        );
        view["windows"][0]["focused_block_id"] = json!("block:viewer1");
        let window = window_by_id(&view, "window:1").unwrap();
        assert_eq!(
            find_viewer_in_window(window).as_deref(),
            Some("block:viewer1")
        );
        let empty = json!({"window_id": "window:2", "layers": []});
        assert_eq!(find_viewer_in_window(&empty), None);
    }

    #[test]
    fn anchors_on_a_sibling_instead_of_the_tree() {
        let view = sample_view();
        let window = window_by_id(&view, "window:1").unwrap();
        let anchor = viewer_anchor(window, "block:tree");
        assert_eq!(anchor.kind, "sibling-block");
        assert_eq!(anchor.anchor_id.as_deref(), Some("block:shell"));
        assert_eq!(anchor.window_id, None);
        assert_ne!(anchor.anchor_id.as_deref(), Some("block:tree"));

        // A window with only the tree falls back to its window id.
        let single = json!({
            "window_id": "window:9",
            "focused_block_id": "block:tree",
            "layers": [{
                "layout": {"rect": [0, 0, 1, 1], "block_id": "block:tree"},
                "blocks": [{"block_id": "block:tree", "creator_name": "com.winona.anix.tree"}]
            }]
        });
        let anchor = viewer_anchor(&single, "block:tree");
        assert_eq!(anchor.kind, "window");
        assert_eq!(anchor.anchor_id, None);
        assert_eq!(anchor.window_id.as_deref(), Some("window:9"));
    }

    #[test]
    fn builds_frozen_open_args_and_split_body() {
        let request = ViewerRequest {
            path: Some("/tmp/a.txt".into()),
            name: Some("a.txt".into()),
            line: Some(12),
            mode: "preview".into(),
            diff: true,
            force: true,
            focus: false,
            diff_base: Some("abc123".into()),
        };
        let args = open_args(&request);
        assert_eq!(args["mode"], "preview");
        assert_eq!(args["index"], 0);
        assert_eq!(args["diff"], true);
        assert_eq!(args["force"], true);
        assert_eq!(args["diff_base"], "abc123");
        assert_eq!(args["items"][0]["kind"], "file");
        assert_eq!(args["items"][0]["path"], "/tmp/a.txt");
        assert_eq!(args["items"][0]["name"], "a.txt");
        assert_eq!(args["items"][0]["line"], 12);

        let plain = ViewerRequest::preview("/tmp/a.txt".into(), None, None);
        let args = open_args(&plain);
        assert_eq!(args["mode"], "preview");
        assert!(args.get("diff").is_none());
        assert!(args.get("force").is_none());
        assert!(args.get("diff_base").is_some());
        assert_eq!(args["diff_base"], "");
        assert!(args["items"][0].get("line").is_none());

        let anchor = Anchor {
            anchor_id: Some("block:shell".into()),
            window_id: None,
            kind: "sibling-block",
        };
        let body = new_split_body(
            "session:1",
            &anchor,
            "/tmp/root",
            Some("/tmp/root/a.txt"),
            "open",
            false,
        );
        assert_eq!(body["session_id"], "session:1");
        assert_eq!(body["anchor_id"], "block:shell");
        assert!(body.get("window_id").is_none());
        assert_eq!(body["direction"], "vertical");
        assert_eq!(body["side"], "after");
        assert_eq!(body["focus"], false);
        let block = &body["layout"]["block"];
        assert_eq!(block["flavor"], VIEWER_FLAVOR);
        assert_eq!(block["label"], VIEWER_LABEL);
        assert_eq!(block["options"]["root"], "/tmp/root");
        assert_eq!(block["options"]["path"], "/tmp/root/a.txt");

        let preview = new_split_body(
            "session:1",
            &anchor,
            "/tmp/root",
            Some("/tmp/root/a.txt"),
            "preview",
            false,
        );
        assert_eq!(preview["layout"]["block"]["options"]["root"], "/tmp/root");
        assert!(preview["layout"]["block"]["options"].get("path").is_none());

        let window_anchor = Anchor {
            anchor_id: None,
            window_id: Some("window:1".into()),
            kind: "window",
        };
        let body = new_split_body("session:1", &window_anchor, "/tmp/root", None, "open", true);
        assert!(body.get("anchor_id").is_none());
        assert_eq!(body["window_id"], "window:1");
        assert_eq!(body["focus"], true);
        assert!(body["layout"]["block"]["options"].get("path").is_none());
    }

    #[test]
    fn open_focus_is_requested_regardless_of_previous_focused_block() {
        let mut view = sample_view();
        for focused in [
            Some("block:tree"),
            Some("block:shell"),
            Some("block:viewer"),
            Some("block:other"),
            None,
        ] {
            match focused {
                Some(id) => view["windows"][0]["focused_block_id"] = json!(id),
                None => {
                    view["windows"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("focused_block_id");
                }
            }
            assert_eq!(focused_block_id(&view, "window:1").as_deref(), focused);
            let mut calls = 0;
            let attempted = focus_viewer(true, 7, 7, || {
                calls += 1;
                Ok(())
            })
            .unwrap();
            assert!(attempted, "focused={focused:?}");
            assert_eq!(calls, 1, "focused={focused:?}");
        }
        assert!(!should_focus(false, 7, 7));
        assert!(!should_focus(true, 8, 7));
        assert!(!should_focus(true, 7, 8));
    }

    #[test]
    fn focus_viewer_leaves_preview_and_stale_actions_alone_and_reports_errors() {
        for (request_focus, latest, generation) in [(false, 7, 7), (true, 8, 7), (true, 7, 8)] {
            let mut calls = 0;
            let attempted = focus_viewer(request_focus, latest, generation, || {
                calls += 1;
                Ok(())
            })
            .unwrap();
            assert!(!attempted);
            assert_eq!(calls, 0);
        }
        let error = focus_viewer(true, 11, 11, || Err("no server".into())).unwrap_err();
        assert_eq!(error, "could not focus viewer: no server");
    }

    #[test]
    fn close_preview_outcome_removes_the_pane_only_when_closed_and_empty() {
        assert!(should_remove_viewer_pane(true, 0));
        assert!(!should_remove_viewer_pane(true, 1));
        assert!(!should_remove_viewer_pane(false, 0));
        assert_eq!(
            close_preview_outcome(&json!({"closed": true, "tab_count": 0})),
            (true, 0)
        );
        assert_eq!(
            close_preview_outcome(&json!({"closed": true, "tab_count": 2})),
            (true, 2)
        );
        assert_eq!(
            close_preview_outcome(&json!({"closed": false, "tab_count": 1})),
            (false, 1)
        );
        assert_eq!(close_preview_outcome(&json!({})), (false, 0));
    }

    #[test]
    fn close_preview_worker_skips_stale_generation_without_network() {
        let latest = AtomicU64::new(5);
        let value = close_preview_worker("session:1", "block:tree", &latest, 4).unwrap();
        assert_eq!(value, json!({"skipped": true}));
        assert!(!is_stale(5, 5));
        assert!(is_stale(6, 5));
    }

    #[test]
    fn selects_only_ipados_app_clients_attached_to_the_session() {
        let response = json!({
            "clients": [
                {"client_id": "client:ipad", "info": {"kind": "app", "platform": "ios"}, "session_ids": ["session:1", "session:2"]},
                {"client_id": "client:mac", "info": {"kind": "app", "platform": "macos"}, "session_ids": ["session:1"]},
                {"client_id": "client:cli", "info": {"kind": "cli", "platform": "ios"}, "session_ids": ["session:1"]},
                {"client_id": "client:other", "info": {"kind": "app", "platform": "ios"}, "session_ids": ["session:2"]},
            ]
        });
        assert_eq!(ios_client_ids(&response, "session:1"), vec!["client:ipad"]);
        assert!(ios_client_ids(&response, "session:3").is_empty());
        assert!(ios_client_ids(&json!({"clients": []}), "session:1").is_empty());

        // Tolerant shapes: top-level array, result wrapper, flat fields, id
        // alias, singular session_id, and object session entries.
        let flat = json!([{
            "id": "client:flat",
            "kind": "app",
            "platform": "ios",
            "session_id": "session:1",
        }]);
        assert_eq!(ios_client_ids(&flat, "session:1"), vec!["client:flat"]);
        let wrapped = json!({
            "result": {"clients": [{
                "client_id": "client:wrapped",
                "info": {"kind": "app", "platform": "ios"},
                "session_ids": [{"session_id": "session:1"}],
            }]}
        });
        assert_eq!(ios_client_ids(&wrapped, "session:1"), vec!["client:wrapped"]);
        let multiple = json!({"clients": [
            {"client_id": "a", "info": {"kind": "app", "platform": "ios"}, "session_ids": ["session:1"]},
            {"client_id": "b", "info": {"kind": "app", "platform": "ios"}, "session_ids": ["session:1"]},
        ]});
        assert_eq!(ios_client_ids(&multiple, "session:1"), vec!["a", "b"]);
    }

    #[test]
    fn chooses_pane_focus_directions_for_the_tree_shell_viewer_layout() {
        let tree = [0.0, 0.0, 0.2, 1.0];
        let shell = [0.2, 0.0, 0.8, 0.65];
        let viewer = [0.2, 0.65, 0.8, 0.35];
        // From Tree, visually pressing right lands on the agent shell; from the
        // shell, pressing down lands on the Viewer.
        assert_eq!(
            direction_candidates(viewer, tree),
            vec![PaneDirection::Right]
        );
        assert_eq!(
            direction_candidates(viewer, shell),
            vec![PaneDirection::Down]
        );
        // Both axes differ: horizontal is preferred, vertical is the alternate.
        assert_eq!(
            direction_candidates([0.5, 0.5, 0.5, 0.5], [0.0, 0.0, 0.5, 0.5]),
            vec![PaneDirection::Right, PaneDirection::Down]
        );
        assert_eq!(
            direction_candidates([0.0, 0.0, 0.5, 0.5], [0.5, 0.5, 0.5, 0.5]),
            vec![PaneDirection::Left, PaneDirection::Up]
        );
        assert_eq!(
            direction_candidates([0.0, 0.0, 0.2, 1.0], [0.2, 0.0, 0.8, 1.0]),
            vec![PaneDirection::Left]
        );
        assert_eq!(
            direction_candidates([0.2, 0.0, 0.8, 0.65], [0.2, 0.65, 0.8, 0.35]),
            vec![PaneDirection::Up]
        );
        assert!(direction_candidates(tree, tree).is_empty());
    }

    #[test]
    fn builds_client_perform_bodies_for_pane_focus_actions() {
        for (direction, action) in [
            (PaneDirection::Left, "pane.focus.left"),
            (PaneDirection::Right, "pane.focus.right"),
            (PaneDirection::Up, "pane.focus.up"),
            (PaneDirection::Down, "pane.focus.down"),
        ] {
            assert_eq!(direction.action(), action);
            let body = client_perform_body("client:ipad", action, "session:1");
            assert_eq!(
                body,
                json!({
                    "client_id": "client:ipad",
                    "action": action,
                    "session_id": "session:1",
                    "timeout_ms": 2000,
                })
            );
        }
    }
}
