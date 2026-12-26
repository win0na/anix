//! Diff generation on the worker, capped and lossy so a huge or missing
//! repository never blocks or floods the block.

use std::env;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::{log, proc};

pub const MAX_DIFF_BYTES: usize = 1 << 20;
const GIT_TIMEOUT: Duration = proc::GIT_TIMEOUT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffStats {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

pub fn parse_diff_stats(text: &str) -> DiffStats {
    let mut stats = DiffStats {
        files: 0,
        added: 0,
        removed: 0,
    };
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            stats.files += 1;
        } else if line.starts_with("+++ ") || line.starts_with("--- ") {
            continue;
        } else if line.starts_with('+') {
            stats.added += 1;
        } else if line.starts_with('-') {
            stats.removed += 1;
        }
    }
    stats
}

/// Leaves the first bytes that fit and appends a marker, keeping the result no
/// larger than `max` and on a UTF-8 boundary.
pub fn truncate_diff(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let marker = "\n… diff truncated …\n";
    if max <= marker.len() {
        return (marker.chars().take(max).collect(), true);
    }
    let mut cut = max - marker.len();
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + marker.len());
    out.push_str(&text[..cut]);
    out.push_str(marker);
    (out, true)
}

/// A unified diff for a file that is not tracked yet, so "d" is useful in a
/// fresh repository.
pub fn new_file_diff(path: &str, content: &str, max: usize) -> (String, bool) {
    let name = Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned());
    let lines: Vec<&str> = content.lines().collect();
    let mut text = format!(
        "diff --git a/{name} b/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{name}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    );
    for line in lines {
        text.push('+');
        text.push_str(line);
        text.push('\n');
    }
    if !content.is_empty() && !content.ends_with('\n') {
        text.push_str("\\ No newline at end of file\n");
    }
    truncate_diff(&text, max)
}

fn read_lossy(path: &Path, cap: usize) -> Result<(String, bool), String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take((cap as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let truncated = bytes.len() > cap;
    if truncated {
        bytes.truncate(cap);
    }
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

fn parent_dir(path: &str) -> std::path::PathBuf {
    match Path::new(path).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => env::current_dir().unwrap_or_else(|_| Path::new("/").into()),
    }
}

fn run_git(args: &[String], dir: &Path, cap: usize) -> Result<proc::CmdOutput, String> {
    let git = proc::resolve_bin("REX_ANIX_GIT", "git")?;
    proc::run(git.as_path(), args, Some(dir), &[], GIT_TIMEOUT, cap)
}

/// Runs git for `path` on the worker. Non-repositories and untracked files
/// become ordinary results or readable errors instead of panics.
pub fn diff_for_path(path: &str, max: usize) -> Result<Value, String> {
    let dir = parent_dir(path);
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    let mut args = vec![
        "diff".to_owned(),
        "--no-color".to_owned(),
        "--".to_owned(),
        path.to_owned(),
    ];
    let mut output = run_git(&args, &dir, max)?;
    if output.timed_out {
        return Err("git diff timed out".into());
    }
    if !output.ok {
        let message = output.error_text("git diff");
        log::line(&message);
        return Err(message);
    }

    if output.stdout.trim().is_empty() {
        args = vec![
            "ls-files".to_owned(),
            "--error-unmatch".to_owned(),
            "--".to_owned(),
            path.to_owned(),
        ];
        let listed = run_git(&args, &dir, 64 * 1024)?;
        if !listed.ok {
            let file = Path::new(path);
            if file.is_file() {
                let (content, read_truncated) = read_lossy(file, max)?;
                let (text, wrote_truncated) = new_file_diff(path, &content, max);
                let stats = parse_diff_stats(&text);
                return Ok(json!({
                    "path": path,
                    "text": text,
                    "truncated": read_truncated || wrote_truncated,
                    "added": stats.added,
                    "removed": stats.removed,
                    "files": stats.files,
                    "untracked": true,
                }));
            }
        }
    }

    let (text, cut_truncated) = truncate_diff(&output.stdout, max);
    let truncated = output.stdout_truncated || cut_truncated;
    output.stdout.clear();
    let stats = parse_diff_stats(&text);
    Ok(json!({
        "path": path,
        "text": text,
        "truncated": truncated,
        "added": stats.added,
        "removed": stats.removed,
        "files": stats.files,
        "untracked": false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_added_and_removed_lines() {
        let diff = "\
diff --git a/a.txt b/a.txt
index 111..222 100644
--- a/a.txt
+++ b/a.txt
@@ -1,2 +1,2 @@
 keep
-old
+new
+extra
";
        assert_eq!(
            parse_diff_stats(diff),
            DiffStats {
                files: 1,
                added: 2,
                removed: 1
            }
        );
    }

    #[test]
    fn truncates_on_a_character_boundary() {
        let text = format!("0123456789{}", "é".repeat(20));
        let (short, cut) = truncate_diff(&text, 40);
        assert!(cut);
        assert!(short.len() <= 40);
        assert!(short.ends_with("… diff truncated …\n"));
        assert!(short.contains("0123456789"));
        let (same, cut) = truncate_diff("small", 100);
        assert!(!cut);
        assert_eq!(same, "small");
    }

    #[test]
    fn builds_a_new_file_diff_for_untracked_text() {
        let (diff, cut) = new_file_diff("/tmp/notes.txt", "one\ntwo\n", 4096);
        assert!(!cut);
        assert!(diff.contains("--- /dev/null"));
        assert!(diff.contains("+++ b/notes.txt"));
        assert!(diff.contains("@@ -0,0 +1,2 @@"));
        assert!(diff.contains("+one\n+two\n"));
        assert_eq!(
            parse_diff_stats(&diff),
            DiffStats {
                files: 1,
                added: 2,
                removed: 0
            }
        );
        let (diff, cut) = new_file_diff("/tmp/notes.txt", "one\ntwo\n", 60);
        assert!(cut);
        assert!(diff.len() <= 60);
    }
}
