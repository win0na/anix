//! Shapes shared by open items, layout JSON, and opener command construction.

use std::env;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

pub const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";
pub const TTT_LABEL: &str = "ttt";

#[derive(Clone, Debug, PartialEq)]
pub struct OpenItem {
    pub kind: String,
    pub path: String,
    pub name: String,
    pub mime: Option<String>,
    pub line: Option<u32>,
    pub force: bool,
}

pub fn basename(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".into();
    }
    Path::new(trimmed)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| trimmed.to_owned())
}

fn parse_line(value: &Value) -> Option<u32> {
    match value {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    }
}

/// Reads the item selected by `args.index` from `session.open_items` arguments.
pub fn item_at(args: &Value) -> Result<OpenItem, String> {
    let items = args
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "items must be an array".to_owned())?;
    let index = args.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    let item = items
        .get(index)
        .ok_or_else(|| format!("index {index} is outside items"))?;
    let path = item
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| "item path is missing".to_owned())?
        .to_owned();
    let kind = item
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| basename(&path));
    let mime = item
        .get("mime")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    let line = item
        .get("line")
        .or_else(|| args.get("line"))
        .and_then(parse_line);
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false)
        || item.get("force").and_then(Value::as_bool).unwrap_or(false);
    Ok(OpenItem {
        kind,
        path,
        name,
        mime,
        line,
        force,
    })
}

/// `path` or `path:line`; only adds the suffix when a line was supplied.
pub fn target_arg(item: &OpenItem) -> String {
    match item.line {
        Some(line) => format!("{}:{line}", item.path),
        None => item.path.clone(),
    }
}

fn parent_or_cwd(path: &str) -> PathBuf {
    match Path::new(path).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
    }
}

/// Directories are both cwd and target; files run in their parent directory.
pub fn cwd_for(item: &OpenItem) -> PathBuf {
    if item.kind == "directory" {
        return PathBuf::from(&item.path);
    }
    if item.kind.is_empty() && Path::new(&item.path).is_dir() {
        return PathBuf::from(&item.path);
    }
    parent_or_cwd(&item.path)
}

pub fn is_directory(item: &OpenItem) -> bool {
    item.kind == "directory"
}

pub fn file_item(path: &str, name: Option<&str>) -> Value {
    json!({
        "kind": "file",
        "path": path,
        "name": name.map(str::to_owned).unwrap_or_else(|| basename(path)),
    })
}

pub fn open_items_body(
    session_id: &str,
    opener: &str,
    with: &str,
    items: Value,
    index: u64,
) -> Value {
    json!({
        "session_id": session_id,
        "opener": opener,
        "with": with,
        "items": items,
        "index": index,
    })
}

pub fn new_split_body(
    session_id: &str,
    anchor_id: &str,
    target: &str,
    cwd: &Path,
    runtime_dir: &Path,
    ttt_dir: &Path,
) -> Value {
    json!({
        "session_id": session_id,
        "anchor_id": anchor_id,
        "direction": "vertical",
        "side": "after",
        "ratio": 0.65,
        "focus": true,
        "layout": {
            "block": {
                "flavor": SHELL_FLAVOR,
                "label": TTT_LABEL,
                "options": {
                    "command": ["ttt", target],
                    "cwd": cwd.to_string_lossy(),
                    "env": {"TMPDIR": runtime_dir.to_string_lossy()},
                    "path_prepend": [ttt_dir.to_string_lossy()],
                },
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: &str, path: &str) -> OpenItem {
        OpenItem {
            kind: kind.into(),
            path: path.into(),
            name: basename(path),
            mime: None,
            line: None,
            force: false,
        }
    }

    #[test]
    fn reads_the_item_at_the_index() {
        let args = json!({
            "items": [
                {"kind": "directory", "path": "/tmp/work", "name": "work"},
                {"kind": "file", "path": "/tmp/work/a.txt", "mime": "text/plain", "line": 7},
            ],
            "index": 1,
        });
        let read = item_at(&args).unwrap();
        assert_eq!(read.kind, "file");
        assert_eq!(read.path, "/tmp/work/a.txt");
        assert_eq!(read.name, "a.txt");
        assert_eq!(read.mime.as_deref(), Some("text/plain"));
        assert_eq!(read.line, Some(7));
        assert_eq!(target_arg(&read), "/tmp/work/a.txt:7");
        assert_eq!(cwd_for(&read), Path::new("/tmp/work"));

        let force = item_at(&json!({
            "items": [{"kind": "directory", "path": "/tmp/work"}],
            "force": true,
        }))
        .unwrap();
        assert!(force.force);
        assert_eq!(force.name, "work");
        assert!(item_at(&json!({"items": []})).is_err());
        assert!(item_at(&json!({"items": [{"kind": "file"}]})).is_err());
    }

    #[test]
    fn prefers_the_plain_path_without_a_line() {
        let read = item("file", "/tmp/notes.txt");
        assert_eq!(target_arg(&read), "/tmp/notes.txt");
        let dir = item("directory", "/tmp/dir");
        assert_eq!(target_arg(&dir), "/tmp/dir");
        assert_eq!(cwd_for(&dir), Path::new("/tmp/dir"));
        assert_eq!(basename("/"), "/");
        assert_eq!(basename("/tmp/dir/"), "dir");
    }

    #[test]
    fn builds_layout_and_open_items_json() {
        let split = new_split_body(
            "session:1",
            "block:2",
            "/tmp/notes.txt:9",
            Path::new("/tmp"),
            Path::new("/home/m/.cache/anix/ttt/abc-def"),
            Path::new("/nix/store/ttt/bin"),
        );
        assert_eq!(split["session_id"], "session:1");
        assert_eq!(split["anchor_id"], "block:2");
        assert_eq!(split["direction"], "vertical");
        assert_eq!(split["side"], "after");
        assert_eq!(split["ratio"], 0.65);
        assert_eq!(split["focus"], true);
        let block = &split["layout"]["block"];
        assert_eq!(block["flavor"], SHELL_FLAVOR);
        assert_eq!(block["label"], "ttt");
        let options = &block["options"];
        assert_eq!(options["command"], json!(["ttt", "/tmp/notes.txt:9"]));
        assert_eq!(options["cwd"], "/tmp");
        assert_eq!(options["env"]["TMPDIR"], "/home/m/.cache/anix/ttt/abc-def");
        assert_eq!(options["path_prepend"], json!(["/nix/store/ttt/bin"]));

        let opened = open_items_body(
            "session:1",
            "block:tree",
            "com.winona.anix.viewer.default",
            json!([file_item("/tmp/notes.txt", None)]),
            0,
        );
        assert_eq!(opened["session_id"], "session:1");
        assert_eq!(opened["opener"], "block:tree");
        assert_eq!(opened["with"], "com.winona.anix.viewer.default");
        assert_eq!(opened["items"][0]["kind"], "file");
        assert_eq!(opened["items"][0]["name"], "notes.txt");
        assert_eq!(opened["items"][0]["path"], "/tmp/notes.txt");
        assert_eq!(opened["index"], 0);
    }
}
