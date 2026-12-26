//! Git helpers on the worker: capped diffs, hardened handoff patches, and
//! bounded repository status for the tree.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{log, proc};

pub const MAX_DIFF_BYTES: usize = 1 << 20;
pub const MAX_HANDOFF_PATCH_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_STATUS_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_BRANCH_DIFF_BYTES: usize = 4 * 1024 * 1024;
const GIT_TIMEOUT: Duration = proc::GIT_TIMEOUT;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Marker appended by [`truncate_diff`] when a diff is cut short.
pub const DIFF_TRUNCATED_MARKER: &str = "… diff truncated …";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffPatch {
    NoDiff,
    TooLarge,
    Patch(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusKind {
    Added,
    Modified,
    Renamed,
    Unversioned,
    Ignored,
    Conflict,
    Deleted,
    Dirty,
}

impl StatusKind {
    pub fn name(self) -> &'static str {
        match self {
            StatusKind::Added => "added",
            StatusKind::Modified => "modified",
            StatusKind::Renamed => "renamed",
            StatusKind::Unversioned => "unversioned",
            StatusKind::Ignored => "ignored",
            StatusKind::Conflict => "conflict",
            StatusKind::Deleted => "deleted",
            StatusKind::Dirty => "dirty",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusEntry {
    pub kind: StatusKind,
    pub code: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusCounts {
    pub added: usize,
    pub modified: usize,
    pub renamed: usize,
    pub unversioned: usize,
    pub ignored: usize,
    pub conflict: usize,
    pub deleted: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusReport {
    #[serde(default)]
    pub is_repo: bool,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub merge_base: Option<String>,
    #[serde(default)]
    pub base_error: Option<String>,
    #[serde(default)]
    pub files: BTreeMap<String, StatusEntry>,
    #[serde(default)]
    pub dirs: BTreeMap<String, StatusEntry>,
    #[serde(default)]
    pub dirty: BTreeSet<String>,
    #[serde(default)]
    pub error: Option<String>,
}

impl StatusReport {
    /// Status of a path relative to the tree root. Directories inherit the
    /// status of an untracked or ignored ancestor directory, and a directory
    /// holding changes is `Dirty` when it has no status of its own.
    pub fn lookup(&self, rel: &str, is_dir: bool) -> (Option<StatusKind>, &str) {
        if let Some(entry) = self.files.get(rel) {
            return (Some(entry.kind), entry.code.as_str());
        }
        let mut probe = rel;
        loop {
            if let Some(entry) = self.dirs.get(probe) {
                let code = if probe == rel {
                    entry.code.as_str()
                } else {
                    ""
                };
                return (Some(entry.kind), code);
            }
            match probe.rfind('/') {
                Some(index) => probe = &probe[..index],
                None => break,
            }
        }
        if is_dir && self.dirty.contains(rel) {
            return (Some(StatusKind::Dirty), "");
        }
        (None, "")
    }

    pub fn counts(&self) -> StatusCounts {
        let mut counts = StatusCounts::default();
        for entry in self.files.values().chain(self.dirs.values()) {
            match entry.kind {
                StatusKind::Added => counts.added += 1,
                StatusKind::Modified => counts.modified += 1,
                StatusKind::Renamed => counts.renamed += 1,
                StatusKind::Unversioned => counts.unversioned += 1,
                StatusKind::Ignored => counts.ignored += 1,
                StatusKind::Conflict => counts.conflict += 1,
                StatusKind::Deleted => counts.deleted += 1,
                StatusKind::Dirty => {}
            }
        }
        counts
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    cwd: PathBuf,
    rel: String,
    absolute: PathBuf,
}

/// Makes a path absolute and resolves `.` and `..` without touching the
/// filesystem.
fn absolute_lexical(path: &str) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err("the path is empty".into());
    }
    let raw = Path::new(path);
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|e| format!("cannot read the current directory: {e}"))?
            .join(raw)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                out.push(component.as_os_str());
            }
        }
    }
    Ok(out)
}

/// Finds an existing directory to run git in and the path relative to it.
fn locate_target(path: &str) -> Result<Target, String> {
    let absolute = absolute_lexical(path)?;
    let is_dir = std::fs::metadata(&absolute)
        .map(|meta| meta.is_dir())
        .unwrap_or(false);
    let mut dir = if is_dir {
        absolute.clone()
    } else {
        absolute
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"))
    };
    let mut suffix: Vec<String> = Vec::new();
    if !is_dir {
        let name = absolute
            .file_name()
            .ok_or_else(|| format!("{} has no file name", absolute.display()))?
            .to_string_lossy()
            .into_owned();
        suffix.push(name);
    }
    loop {
        if dir.is_dir() {
            break;
        }
        let Some(name) = dir.file_name() else {
            return Err(format!(
                "{} has no existing parent directory",
                absolute.display()
            ));
        };
        suffix.push(name.to_string_lossy().into_owned());
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => {
                return Err(format!(
                    "{} has no existing parent directory",
                    absolute.display()
                ));
            }
        }
    }
    let rel = if suffix.is_empty() {
        ".".to_owned()
    } else {
        suffix.iter().rev().cloned().collect::<Vec<_>>().join("/")
    };
    Ok(Target {
        cwd: dir,
        rel,
        absolute,
    })
}

fn git_env() -> [(String, String); 3] {
    [
        ("GIT_OPTIONAL_LOCKS".to_owned(), "0".to_owned()),
        ("GIT_PAGER".to_owned(), "cat".to_owned()),
        ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
    ]
}

fn run_git_timeout(
    args: &[String],
    dir: &Path,
    timeout: Duration,
    cap: usize,
) -> Result<proc::CmdOutput, String> {
    let git = proc::resolve_bin("REX_ANIX_GIT", "git")?;
    proc::run(git.as_path(), args, Some(dir), &git_env(), timeout, cap)
}

fn run_git(args: &[String], dir: &Path, cap: usize) -> Result<proc::CmdOutput, String> {
    run_git_timeout(args, dir, GIT_TIMEOUT, cap)
}

fn run_git_probe(args: &[&str], dir: &Path, cap: usize) -> Option<String> {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let output = run_git_timeout(&owned, dir, PROBE_TIMEOUT, cap).ok()?;
    if output.timed_out || !output.ok || output.stdout_truncated {
        return None;
    }
    Some(output.stdout)
}

fn diff_args(base: Option<&str>, rel: &str) -> Result<Vec<String>, String> {
    let mut args = vec![
        "diff".to_owned(),
        "--no-color".to_owned(),
        "--no-ext-diff".to_owned(),
        "--no-textconv".to_owned(),
    ];
    if let Some(base) = base {
        let base = base.trim();
        if base.is_empty() || base.starts_with('-') {
            return Err(format!("invalid diff base {base:?}"));
        }
        args.push(base.to_owned());
    }
    args.push("--".to_owned());
    args.push(rel.to_owned());
    Ok(args)
}

fn cached_diff_args(rel: &str) -> Vec<String> {
    vec![
        "diff".to_owned(),
        "--no-color".to_owned(),
        "--no-ext-diff".to_owned(),
        "--no-textconv".to_owned(),
        "--cached".to_owned(),
        "--".to_owned(),
        rel.to_owned(),
    ]
}

fn has_head_commit(dir: &Path) -> bool {
    run_git_probe(&["rev-parse", "--verify", "-q", "HEAD^{commit}"], dir, 4096).is_some()
}

/// Resolves the diff arguments against the requested base. Without an
/// explicit base, compare the worktree (staged and unstaged changes) to HEAD;
/// an unborn repository falls back to the index against the empty tree.
fn resolve_diff_args(dir: &Path, base: Option<&str>, rel: &str) -> Result<Vec<String>, String> {
    match base {
        Some(base) => diff_args(Some(base), rel),
        None if has_head_commit(dir) => diff_args(Some("HEAD"), rel),
        None => Ok(cached_diff_args(rel)),
    }
}

fn has_hunks(text: &str) -> bool {
    text.lines().any(|line| line.starts_with("@@"))
}

fn is_untracked_file(target: &Target) -> bool {
    let listed_args = vec![
        "ls-files".to_owned(),
        "--others".to_owned(),
        "--exclude-standard".to_owned(),
        "--".to_owned(),
        target.rel.clone(),
    ];
    match run_git(&listed_args, &target.cwd, 64 * 1024) {
        Ok(listed) => {
            listed.ok && !listed.timed_out && !listed.stdout_truncated && !listed.stdout.is_empty()
        }
        Err(_) => false,
    }
}

/// Reads bounded UTF-8 text, returning `None` for binary data. Truncation is
/// reported instead of failing on an incomplete trailing UTF-8 sequence.
fn read_utf8_capped(path: &Path, cap: usize) -> Result<Option<(String, bool)>, String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take((cap as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let truncated = bytes.len() > cap;
    if truncated {
        bytes.truncate(cap);
    }
    if bytes.contains(&0) {
        return Ok(None);
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => Ok(Some((text.to_owned(), truncated))),
        Err(error) if truncated && error.error_len().is_none() => {
            let valid = &bytes[..error.valid_up_to()];
            let text = std::str::from_utf8(valid)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .to_owned();
            Ok(Some((text, true)))
        }
        Err(_) => Ok(None),
    }
}

fn new_file_patch(target: &Target, max: usize) -> Result<HandoffPatch, String> {
    if !target.absolute.is_file() || !is_untracked_file(target) {
        return Ok(HandoffPatch::NoDiff);
    }
    let Some((content, read_truncated)) = read_utf8_capped(&target.absolute, max)? else {
        return Ok(HandoffPatch::NoDiff);
    };
    if read_truncated {
        return Ok(HandoffPatch::TooLarge);
    }
    let (text, wrote_truncated) = new_file_diff(&target.rel, &content, max);
    if wrote_truncated {
        return Ok(HandoffPatch::TooLarge);
    }
    Ok(HandoffPatch::Patch(text))
}

fn binary_diff_text(name: &str) -> String {
    format!(
        "diff --git a/{name} b/{name}\nnew file mode 100644\nBinary files /dev/null and b/{name} differ\n"
    )
}

/// Hardened complete-hunk patch for the ttt diff handoff.
///
/// Runs `git diff --no-color --no-ext-diff [base] -- <path>` from an existing
/// directory near the file and returns `TooLarge` instead of a partial patch
/// when the output does not fit in `max` bytes. Without an explicit base this
/// compares against HEAD (or the index in an unborn repository), so staged
/// changes are included. Untracked UTF-8 text becomes a new-file diff.
pub fn handoff_patch(path: &str, base: Option<&str>, max: usize) -> Result<HandoffPatch, String> {
    let target = locate_target(path)?;
    let args = resolve_diff_args(&target.cwd, base, &target.rel)?;
    let output = run_git(&args, &target.cwd, max)?;
    if output.timed_out {
        return Err("git diff timed out".into());
    }
    if !output.ok {
        return Err(output.error_text("git diff"));
    }
    if output.stdout_truncated || output.stdout.len() > max {
        return Ok(HandoffPatch::TooLarge);
    }
    if !has_hunks(&output.stdout) {
        return new_file_patch(&target, max);
    }
    Ok(HandoffPatch::Patch(output.stdout))
}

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
    let mut in_hunk = false;
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
            stats.files += 1;
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if !in_hunk && (line.starts_with("+++ ") || line.starts_with("--- ")) {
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
    let marker = format!("\n{DIFF_TRUNCATED_MARKER}\n");
    if max <= marker.len() {
        return (marker.chars().take(max).collect(), true);
    }
    let mut cut = max - marker.len();
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + marker.len());
    out.push_str(&text[..cut]);
    out.push_str(&marker);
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

/// Runs a bounded, hardened git diff for `path` on the worker. Non-repositories
/// and untracked files become ordinary results or readable errors instead of
/// panics.
#[cfg(test)]
pub fn diff_for_path(path: &str, max: usize) -> Result<Value, String> {
    diff_for_path_with_base(path, None, max)
}

/// Like `diff_for_path`, but compares against an explicit branch base when
/// one is supplied. Without a base this compares against HEAD (or the index in
/// an unborn repository), so staged changes are visible.
pub fn diff_for_path_with_base(
    path: &str,
    base: Option<&str>,
    max: usize,
) -> Result<Value, String> {
    let target = locate_target(path)?;
    let args = resolve_diff_args(&target.cwd, base, &target.rel)?;
    let mut output = run_git(&args, &target.cwd, max)?;
    if output.timed_out {
        return Err("git diff timed out".into());
    }
    if !output.ok {
        let message = output.error_text("git diff");
        log::line(&message);
        return Err(message);
    }

    if output.stdout.trim().is_empty() {
        let file = &target.absolute;
        if is_untracked_file(&target) && file.is_file() {
            let name = Path::new(&target.rel)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| target.rel.clone());
            match read_utf8_capped(file, max)? {
                Some((content, read_truncated)) => {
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
                None => {
                    let text = binary_diff_text(&name);
                    let stats = parse_diff_stats(&text);
                    return Ok(json!({
                        "path": path,
                        "text": text,
                        "truncated": false,
                        "added": stats.added,
                        "removed": stats.removed,
                        "files": stats.files,
                        "untracked": true,
                        "binary": true,
                    }));
                }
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

/// Reads `git status --porcelain=v1 -z` entries as `(path, xy)`. The extra
/// field after a rename or copy (the source path) is skipped.
pub fn parse_status_z(output: &str) -> Vec<(String, String)> {
    let fields: Vec<&str> = output.split('\0').collect();
    let mut entries = Vec::new();
    let mut index = 0;
    while index < fields.len() {
        let entry = fields[index];
        index += 1;
        if entry.len() < 4 {
            continue;
        }
        let xy = &entry[..2];
        let path = &entry[3..];
        if xy.starts_with('R') || xy.starts_with('C') {
            index += 1;
        }
        entries.push((path.to_owned(), xy.to_owned()));
    }
    entries
}

/// Reads `git diff --name-status -z` output as `(path, xy)`.
pub fn parse_name_status_z(output: &str) -> Vec<(String, String)> {
    let fields: Vec<&str> = output.split('\0').collect();
    let mut entries = Vec::new();
    let mut index = 0;
    while index + 1 < fields.len() {
        let code = fields[index];
        index += 1;
        let Some(first) = code.chars().next() else {
            continue;
        };
        if first == 'R' || first == 'C' {
            index += 1; // skip the old path
            if index >= fields.len() {
                break;
            }
        }
        let path = fields[index];
        index += 1;
        if path.is_empty() {
            continue;
        }
        let xy = match first {
            'A' => "A ",
            'D' => "D ",
            'R' => "R ",
            'C' => "A ",
            _ => "M ",
        };
        entries.push((path.to_owned(), xy.to_owned()));
    }
    entries
}

pub fn classify_status(xy: &str) -> StatusKind {
    let mut chars = xy.chars();
    let x = chars.next().unwrap_or(' ');
    let y = chars.next().unwrap_or(' ');
    let code: String = [x, y].into_iter().collect();
    if code == "??" {
        return StatusKind::Unversioned;
    }
    if code == "!!" {
        return StatusKind::Ignored;
    }
    if matches!(
        code.as_str(),
        "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU"
    ) {
        return StatusKind::Conflict;
    }
    if x == 'A' || y == 'A' {
        return StatusKind::Added;
    }
    if x == 'D' || y == 'D' {
        return StatusKind::Deleted;
    }
    if x == 'R' || x == 'C' {
        return StatusKind::Renamed;
    }
    StatusKind::Modified
}

fn build_status_maps(
    entries: &[(String, String)],
    prefix: &str,
) -> (
    BTreeMap<String, StatusEntry>,
    BTreeMap<String, StatusEntry>,
    BTreeSet<String>,
) {
    let mut files = BTreeMap::new();
    let mut dirs = BTreeMap::new();
    for (raw_path, xy) in entries {
        let Some(rel) = raw_path.strip_prefix(prefix) else {
            continue;
        };
        if rel.is_empty() {
            continue;
        }
        let kind = classify_status(xy);
        let entry = StatusEntry {
            kind,
            code: xy.clone(),
        };
        if let Some(dir) = rel.strip_suffix('/') {
            if !dir.is_empty() {
                dirs.insert(dir.to_owned(), entry);
            }
        } else {
            files.insert(rel.to_owned(), entry);
        }
    }
    let mut dirty = BTreeSet::new();
    for (rel, entry) in files.iter().chain(dirs.iter()) {
        if entry.kind == StatusKind::Ignored {
            continue;
        }
        let parts: Vec<&str> = rel.split('/').collect();
        for end in 1..parts.len() {
            dirty.insert(parts[..end].join("/"));
        }
    }
    (files, dirs, dirty)
}

fn verify_commit(root: &Path, reference: &str) -> bool {
    if reference.is_empty() || reference.starts_with('-') {
        return false;
    }
    let spec = format!("{reference}^{{commit}}");
    run_git_probe(&["rev-parse", "--verify", "-q", &spec], root, 4096).is_some()
}

/// The branch to compare with in branch mode: `frex.base` when set, else the
/// remote's default branch, else main or master.
pub fn branch_base_ref(root: &str) -> Result<String, String> {
    let root = Path::new(root);
    if let Some(chosen) = run_git_probe(&["config", "--get", "frex.base"], root, 4096)
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
    {
        if verify_commit(root, &chosen) {
            return Ok(chosen);
        }
        return Err(format!("frex.base: no branch '{chosen}'"));
    }
    let head = run_git_probe(
        &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"],
        root,
        4096,
    )
    .map(|text| text.trim().to_owned())
    .unwrap_or_default();
    for reference in [
        head.as_str(),
        "origin/HEAD",
        "main",
        "master",
        "origin/main",
        "origin/master",
    ] {
        if !reference.is_empty() && verify_commit(root, reference) {
            return Ok(reference.to_owned());
        }
    }
    Err("no main or master branch; set one with git config frex.base".into())
}

fn merge_base_with(root: &Path, base: &str) -> Option<String> {
    let output = run_git_probe(&["merge-base", "HEAD", base], root, 4096)?;
    let value = output.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

fn branch_changes(root: &Path, base: &str) -> Result<(Vec<(String, String)>, String), String> {
    let merge_base =
        merge_base_with(root, base).ok_or_else(|| format!("no common history with {base}"))?;
    let args = [
        "diff",
        "--name-status",
        "-z",
        "-M",
        "--no-ext-diff",
        "--no-textconv",
        merge_base.as_str(),
        "--",
    ];
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let output = run_git(&owned, root, MAX_BRANCH_DIFF_BYTES)?;
    if output.timed_out {
        return Err(format!("diff against {base} timed out"));
    }
    if !output.ok {
        return Err(format!("can't diff against {base}"));
    }
    if output.stdout_truncated {
        return Err(format!("diff against {base} is too large"));
    }
    Ok((parse_name_status_z(&output.stdout), merge_base))
}

/// Loads repository status relative to `root`. A directory outside a
/// repository is a normal snapshot with `is_repo: false`.
pub fn load_status(root: &str, branch_mode: bool) -> Result<StatusReport, String> {
    let root_path = Path::new(root);
    if !root_path.is_dir() {
        return Err(format!("{} is not a directory", root_path.display()));
    }
    let status_args = [
        "status",
        "--porcelain=v1",
        "-z",
        "--ignored",
        "--untracked-files=normal",
    ];
    let owned: Vec<String> = status_args.iter().map(|arg| (*arg).to_owned()).collect();
    let output = run_git(&owned, root_path, MAX_STATUS_BYTES)?;
    if output.timed_out {
        return Err("git status timed out".into());
    }
    if !output.ok {
        let text = output.error_text("git status");
        if text.to_lowercase().contains("not a git repository") {
            return Ok(StatusReport::default());
        }
        let mut report = StatusReport::default();
        report.error = Some(text);
        return Ok(report);
    }
    if output.stdout_truncated {
        return Err(format!(
            "git status output is larger than {} bytes",
            MAX_STATUS_BYTES
        ));
    }
    let mut entries = parse_status_z(&output.stdout);
    let prefix = run_git_probe(&["rev-parse", "--show-prefix"], root_path, 4096)
        .map(|text| text.trim_end_matches(['\r', '\n']).to_owned())
        .unwrap_or_default();

    let branch = run_git_probe(&["branch", "--show-current"], root_path, 4096)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default();
    let branch = if branch.is_empty() {
        match run_git_probe(&["rev-parse", "--short", "HEAD"], root_path, 4096)
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
        {
            Some(sha) => format!("({sha})"),
            None => "(no commits)".to_owned(),
        }
    } else {
        branch
    };

    let mut base = None;
    let mut merge_base = None;
    let mut base_error = None;
    let conflicts = ["DD", "AU", "UD", "UA", "DU", "AA", "UU"];
    if branch_mode {
        match branch_base_ref(root) {
            Ok(chosen) => match branch_changes(root_path, &chosen) {
                Ok((changed, mb)) => {
                    let mut merged: BTreeMap<String, String> = changed.into_iter().collect();
                    for (path, xy) in &entries {
                        if xy == "??" || xy == "!!" || conflicts.contains(&xy.as_str()) {
                            merged.insert(path.clone(), xy.clone());
                        }
                    }
                    entries = merged.into_iter().collect();
                    base = Some(chosen);
                    merge_base = Some(mb);
                }
                Err(error) => base_error = Some(error),
            },
            Err(error) => base_error = Some(error),
        }
    }

    let (files, dirs, dirty) = build_status_maps(&entries, &prefix);
    Ok(StatusReport {
        is_repo: true,
        branch: Some(branch),
        base,
        merge_base,
        base_error,
        files,
        dirs,
        dirty,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn temp_repo(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "rex-anix-git-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test"]);
        git(&dir, &["config", "commit.gpgsign", "false"]);
        dir
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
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
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn commit_all(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
    }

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
    fn counts_hunk_content_lines_that_start_with_dashes_or_pluses() {
        let diff = "\
diff --git a/q.sql b/q.sql
index 111..222 100644
--- a/q.sql
+++ b/q.sql
@@ -1,2 +1,2 @@
--- old comment
+++ new comment
";
        assert_eq!(
            parse_diff_stats(diff),
            DiffStats {
                files: 1,
                added: 1,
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

    #[test]
    fn parses_status_entries_and_skips_rename_sources() {
        let raw = " M mod.txt\0R  new.txt\0old.txt\0?? newdir/\0!! ignored/\0";
        let entries = parse_status_z(raw);
        assert_eq!(
            entries,
            vec![
                ("mod.txt".to_owned(), " M".to_owned()),
                ("new.txt".to_owned(), "R ".to_owned()),
                ("newdir/".to_owned(), "??".to_owned()),
                ("ignored/".to_owned(), "!!".to_owned()),
            ]
        );
        let (files, dirs, dirty) = build_status_maps(&entries, "");
        assert_eq!(files["mod.txt"].kind, StatusKind::Modified);
        assert_eq!(files["new.txt"].kind, StatusKind::Renamed);
        assert_eq!(dirs["newdir"].kind, StatusKind::Unversioned);
        assert_eq!(dirs["ignored"].kind, StatusKind::Ignored);
        assert!(dirty.is_empty());
    }

    #[test]
    fn classifies_status_codes_and_resolves_dirty_directories() {
        assert_eq!(classify_status("??"), StatusKind::Unversioned);
        assert_eq!(classify_status("!!"), StatusKind::Ignored);
        assert_eq!(classify_status("UU"), StatusKind::Conflict);
        assert_eq!(classify_status("AA"), StatusKind::Conflict);
        assert_eq!(classify_status("A "), StatusKind::Added);
        assert_eq!(classify_status(" D"), StatusKind::Deleted);
        assert_eq!(classify_status("R "), StatusKind::Renamed);
        assert_eq!(classify_status(" M"), StatusKind::Modified);

        let entries = vec![
            ("src/deep/a.rs".to_owned(), " M".to_owned()),
            ("untracked/file.txt".to_owned(), "??".to_owned()),
        ];
        let (files, _dirs, _dirty) = build_status_maps(&entries, "src/");
        assert_eq!(files.len(), 1);
        assert_eq!(files["deep/a.rs"].kind, StatusKind::Modified);
        assert_eq!(files.get("src/deep/a.rs"), None);
        let (files, dirs, dirty) = build_status_maps(&entries, "");
        assert_eq!(files["src/deep/a.rs"].kind, StatusKind::Modified);
        assert!(dirty.contains("src"));
        assert!(dirty.contains("src/deep"));
        assert!(dirty.contains("untracked"));
        let report = StatusReport {
            is_repo: true,
            files,
            dirs,
            dirty,
            ..StatusReport::default()
        };
        assert_eq!(report.lookup("src", true), (Some(StatusKind::Dirty), ""));
        assert_eq!(
            report.lookup("src/deep", true),
            (Some(StatusKind::Dirty), "")
        );
        assert_eq!(
            report.lookup("src/deep/a.rs", false),
            (Some(StatusKind::Modified), " M")
        );
        assert_eq!(report.lookup("missing", true), (None, ""));
        let counts = report.counts();
        assert_eq!(counts.modified, 1);
        assert_eq!(counts.unversioned, 1);
    }

    #[test]
    fn parses_name_status_renames_and_copies() {
        let raw =
            "A\0added.txt\0R100\0old.txt\0new.txt\0D\0gone.txt\0C90\0a.txt\0b.txt\0M\0mod.txt\0";
        let entries = parse_name_status_z(raw);
        assert_eq!(
            entries,
            vec![
                ("added.txt".to_owned(), "A ".to_owned()),
                ("new.txt".to_owned(), "R ".to_owned()),
                ("gone.txt".to_owned(), "D ".to_owned()),
                ("b.txt".to_owned(), "A ".to_owned()),
                ("mod.txt".to_owned(), "M ".to_owned()),
            ]
        );
    }

    #[test]
    fn loads_status_for_tracked_untracked_ignored_and_prefix() {
        let dir = temp_repo("status");
        fs::write(dir.join(".gitignore"), "*.log\n").unwrap();
        fs::write(dir.join("mod.txt"), "one\n").unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "fn a() {}\n").unwrap();
        commit_all(&dir, "init");
        fs::write(dir.join("mod.txt"), "two\n").unwrap();
        fs::write(dir.join("new.txt"), "new\n").unwrap();
        fs::write(dir.join("ignored.log"), "ignored\n").unwrap();
        fs::create_dir_all(dir.join("plain")).unwrap();
        fs::write(dir.join("plain/a.txt"), "plain\n").unwrap();

        let report = load_status(dir.to_str().unwrap(), false).unwrap();
        assert!(report.is_repo);
        assert_eq!(report.branch.as_deref(), Some("main"));
        assert_eq!(report.files["mod.txt"].kind, StatusKind::Modified);
        assert_eq!(report.files["mod.txt"].code, " M");
        assert_eq!(report.files["new.txt"].kind, StatusKind::Unversioned);
        assert_eq!(report.files["ignored.log"].kind, StatusKind::Ignored);
        assert!(report.base.is_none());
        assert!(report.base_error.is_none());

        let sub = load_status(dir.join("src").to_str().unwrap(), false).unwrap();
        assert!(sub.is_repo);
        assert_eq!(sub.branch.as_deref(), Some("main"));
        assert!(sub.files.is_empty());

        let not_repo = temp_repo("status-empty");
        fs::remove_dir_all(not_repo.join(".git")).unwrap();
        let plain = load_status(not_repo.to_str().unwrap(), false).unwrap();
        assert!(!plain.is_repo);
        assert!(plain.files.is_empty());
        fs::remove_dir_all(not_repo).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn branch_mode_uses_base_ref_and_merge_base_changes() {
        let dir = temp_repo("branch");
        fs::write(dir.join("base.txt"), "one\n").unwrap();
        commit_all(&dir, "base");
        git(&dir, &["checkout", "-q", "-b", "feature"]);
        fs::write(dir.join("base.txt"), "one\ntwo\n").unwrap();
        fs::write(dir.join("added.txt"), "added\n").unwrap();
        commit_all(&dir, "feature work");
        // A commit on main after the branch point must not appear as a reverse
        // change when comparing with the merge base.
        git(&dir, &["checkout", "-q", "main"]);
        fs::write(dir.join("main-only.txt"), "main\n").unwrap();
        commit_all(&dir, "main work");
        git(&dir, &["checkout", "-q", "feature"]);
        fs::write(dir.join("untracked.txt"), "untracked\n").unwrap();

        let report = load_status(dir.to_str().unwrap(), true).unwrap();
        assert_eq!(report.base.as_deref(), Some("main"));
        assert!(report.merge_base.is_some());
        assert!(report.files.contains_key("base.txt"));
        assert!(report.files.contains_key("added.txt"));
        assert!(!report.files.contains_key("main-only.txt"));
        assert_eq!(report.files["untracked.txt"].kind, StatusKind::Unversioned);
        assert!(report.base_error.is_none());

        let head = load_status(dir.to_str().unwrap(), false).unwrap();
        assert!(!head.files.contains_key("base.txt"));
        assert!(head.base.is_none());

        // No main/master: branch mode reports a base error and keeps plain
        // status entries.
        git(&dir, &["branch", "-m", "main", "trunk"]);
        git(&dir, &["branch", "-m", "feature", "topic"]);
        let no_base = load_status(dir.to_str().unwrap(), true).unwrap();
        assert!(no_base.base.is_none());
        assert!(no_base.base_error.is_some());
        assert!(no_base.files.contains_key("untracked.txt"));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn branch_base_ref_falls_back_to_origin_head_and_frex_base() {
        let dir = temp_repo("base-ref");
        fs::write(dir.join("a.txt"), "a\n").unwrap();
        commit_all(&dir, "init");
        git(&dir, &["branch", "-m", "main", "work"]);
        assert!(branch_base_ref(dir.to_str().unwrap()).is_err());

        git(&dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(
            &dir,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        assert_eq!(
            branch_base_ref(dir.to_str().unwrap()).unwrap(),
            "origin/main"
        );

        git(&dir, &["config", "frex.base", "work"]);
        assert_eq!(branch_base_ref(dir.to_str().unwrap()).unwrap(), "work");
        git(&dir, &["config", "frex.base", "missing"]);
        let error = branch_base_ref(dir.to_str().unwrap()).unwrap_err();
        assert!(error.contains("frex.base: no branch 'missing'"), "{error}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_patch_handles_modified_untracked_metadata_binary_and_large() {
        let dir = temp_repo("patch");
        fs::write(dir.join("mod.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(dir.join("mode.sh"), "echo hi\n").unwrap();
        fs::write(dir.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        commit_all(&dir, "init");
        fs::write(dir.join("mod.txt"), "one\nchanged\nthree\n").unwrap();
        fs::write(dir.join("untracked.txt"), "new\n").unwrap();
        fs::write(dir.join("bin.dat"), [0u8, 1, 9, 3]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("mode.sh");
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).unwrap();
        }

        let mod_path = dir.join("mod.txt");
        let patch = handoff_patch(mod_path.to_str().unwrap(), None, 4096).unwrap();
        let HandoffPatch::Patch(text) = patch else {
            panic!("expected a patch, got {patch:?}");
        };
        assert!(text.contains("@@ "));
        assert!(text.contains("-two\n+changed\n"));
        let untracked =
            handoff_patch(dir.join("untracked.txt").to_str().unwrap(), None, 4096).unwrap();
        let HandoffPatch::Patch(text) = untracked else {
            panic!("expected an untracked new-file patch, got {untracked:?}");
        };
        assert!(text.contains("new file mode 100644"));
        assert!(text.contains("@@ -0,0 +1,1 @@"));
        assert!(text.contains("+new\n"));
        assert_eq!(
            handoff_patch(dir.join("bin.dat").to_str().unwrap(), None, 4096).unwrap(),
            HandoffPatch::NoDiff
        );
        assert_eq!(
            handoff_patch(dir.join("mode.sh").to_str().unwrap(), None, 4096).unwrap(),
            HandoffPatch::NoDiff
        );
        assert_eq!(
            handoff_patch(mod_path.to_str().unwrap(), None, 32).unwrap(),
            HandoffPatch::TooLarge
        );

        // A clean tracked file has no patch.
        git(&dir, &["checkout", "--", "mod.txt", "bin.dat", "mode.sh"]);
        assert_eq!(
            handoff_patch(mod_path.to_str().unwrap(), None, 4096).unwrap(),
            HandoffPatch::NoDiff
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_patch_compares_against_a_base_and_ignores_external_diff() {
        let dir = temp_repo("base");
        fs::write(dir.join("f.txt"), "one\n").unwrap();
        commit_all(&dir, "base");
        git(&dir, &["checkout", "-q", "-b", "feature"]);
        fs::write(dir.join("f.txt"), "two\n").unwrap();
        commit_all(&dir, "feature");
        // Configure an external diff that would write a marker and print junk.
        let marker = dir.join("external-ran");
        let script = dir.join("ext-diff.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho ran > '{}'\necho EXTERNAL\n",
                marker.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&script, perms).unwrap();
        }
        git(&dir, &["config", "diff.external", script.to_str().unwrap()]);

        let path = dir.join("f.txt");
        let with_base = handoff_patch(path.to_str().unwrap(), Some("main"), 4096).unwrap();
        let HandoffPatch::Patch(text) = with_base else {
            panic!("expected a patch, got {with_base:?}");
        };
        assert!(text.contains("-one\n+two\n"));
        assert!(!text.contains("EXTERNAL"));
        assert!(!marker.exists(), "external diff must not run");

        // Without a base the committed change is clean, but modifying the
        // worktree produces a patch that still ignores the external diff.
        assert_eq!(
            handoff_patch(path.to_str().unwrap(), None, 4096).unwrap(),
            HandoffPatch::NoDiff
        );
        fs::write(&path, "three\n").unwrap();
        let plain = handoff_patch(path.to_str().unwrap(), None, 4096).unwrap();
        assert!(matches!(plain, HandoffPatch::Patch(text) if text.contains("-two\n+three\n")));
        assert!(!marker.exists(), "external diff must not run");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ignored_files_are_not_treated_as_untracked() {
        let dir = temp_repo("ignored");
        fs::write(dir.join(".gitignore"), "*.log\n*.bin\n").unwrap();
        commit_all(&dir, "init");
        let ignored_text = dir.join("secret.log");
        let ignored_bin = dir.join("secret.bin");
        let untracked = dir.join("real.txt");
        fs::write(&ignored_text, "secret\n").unwrap();
        fs::write(&ignored_bin, [0u8, 1, 2, 3]).unwrap();
        fs::write(&untracked, "real\n").unwrap();

        assert_eq!(
            handoff_patch(ignored_text.to_str().unwrap(), None, 4096).unwrap(),
            HandoffPatch::NoDiff
        );
        assert_eq!(
            handoff_patch(ignored_bin.to_str().unwrap(), None, 4096).unwrap(),
            HandoffPatch::NoDiff
        );
        let diff = diff_for_path_with_base(ignored_text.to_str().unwrap(), None, 4096).unwrap();
        assert_eq!(diff["untracked"], false);
        assert_eq!(diff["text"], "");
        assert_eq!(diff["files"], 0);
        let diff = diff_for_path_with_base(ignored_bin.to_str().unwrap(), None, 4096).unwrap();
        assert_eq!(diff["untracked"], false);
        assert_eq!(diff["text"], "");
        assert_eq!(diff["files"], 0);

        let patch = handoff_patch(untracked.to_str().unwrap(), None, 4096).unwrap();
        assert!(matches!(patch, HandoffPatch::Patch(text) if text.contains("+real\n")));
        let diff = diff_for_path_with_base(untracked.to_str().unwrap(), None, 4096).unwrap();
        assert_eq!(diff["untracked"], true);
        assert!(diff["text"].as_str().unwrap().contains("+real\n"));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn diff_for_path_handles_untracked_and_tracked_files() {
        let dir = temp_repo("diff");
        fs::write(dir.join("tracked.txt"), "one\n").unwrap();
        commit_all(&dir, "init");
        fs::write(dir.join("tracked.txt"), "two\n").unwrap();
        fs::write(dir.join("untracked.txt"), "new\n").unwrap();

        let tracked = diff_for_path(dir.join("tracked.txt").to_str().unwrap(), 4096).unwrap();
        assert_eq!(tracked["untracked"], false);
        assert!(tracked["text"].as_str().unwrap().contains("-one\n+two\n"));
        assert_eq!(tracked["added"], 1);
        assert_eq!(tracked["removed"], 1);

        let untracked = diff_for_path(dir.join("untracked.txt").to_str().unwrap(), 4096).unwrap();
        assert_eq!(untracked["untracked"], true);
        assert!(untracked["text"].as_str().unwrap().contains("+new\n"));

        // A subdirectory path is handled relative to the repository.
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/a.txt"), "v1\n").unwrap();
        commit_all(&dir, "sub");
        fs::write(dir.join("sub/a.txt"), "v2\n").unwrap();
        let subbed = diff_for_path(dir.join("sub/a.txt").to_str().unwrap(), 4096).unwrap();
        assert!(subbed["text"].as_str().unwrap().contains("-v1\n+v2\n"));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_diff_base_includes_staged_changes_and_unborn_repos() {
        let dir = temp_repo("staged");
        fs::write(dir.join("mod.txt"), "old\n").unwrap();
        fs::write(dir.join("partial.txt"), "one\ntwo\nthree\n").unwrap();
        commit_all(&dir, "base");

        // Staged modify: index differs from HEAD while the worktree matches it.
        let mod_path = dir.join("mod.txt");
        fs::write(&mod_path, "staged\n").unwrap();
        git(&dir, &["add", "mod.txt"]);
        let patch = handoff_patch(mod_path.to_str().unwrap(), None, 4096).unwrap();
        let HandoffPatch::Patch(text) = patch else {
            panic!("expected staged patch, got {patch:?}");
        };
        assert!(text.contains("-old\n+staged\n"), "{text}");
        let diff = diff_for_path(mod_path.to_str().unwrap(), 4096).unwrap();
        assert_eq!(diff["untracked"], false);
        assert!(diff["text"].as_str().unwrap().contains("-old\n+staged\n"));

        // Staged new file.
        let new_path = dir.join("new.txt");
        fs::write(&new_path, "fresh\n").unwrap();
        git(&dir, &["add", "new.txt"]);
        let patch = handoff_patch(new_path.to_str().unwrap(), None, 4096).unwrap();
        let HandoffPatch::Patch(text) = patch else {
            panic!("expected staged new-file patch, got {patch:?}");
        };
        assert!(text.contains("new file mode 100644"), "{text}");
        assert!(text.contains("+fresh\n"), "{text}");
        let diff = diff_for_path(new_path.to_str().unwrap(), 4096).unwrap();
        assert!(diff["text"].as_str().unwrap().contains("+fresh\n"));

        // Partially staged file: both the staged and unstaged changes appear.
        let partial_path = dir.join("partial.txt");
        fs::write(&partial_path, "one\nstaged\nthree\n").unwrap();
        git(&dir, &["add", "partial.txt"]);
        fs::write(&partial_path, "one\nstaged\nunstaged\n").unwrap();
        let patch = handoff_patch(partial_path.to_str().unwrap(), None, 4096).unwrap();
        let HandoffPatch::Patch(text) = patch else {
            panic!("expected partial patch, got {patch:?}");
        };
        assert!(text.contains("-two\n"), "{text}");
        assert!(text.contains("-three\n"), "{text}");
        assert!(text.contains("+staged\n"), "{text}");
        assert!(text.contains("+unstaged\n"), "{text}");
        let diff = diff_for_path(partial_path.to_str().unwrap(), 4096).unwrap();
        let text = diff["text"].as_str().unwrap();
        assert!(text.contains("-two\n"), "{text}");
        assert!(text.contains("-three\n"), "{text}");
        assert!(text.contains("+staged\n"), "{text}");
        assert!(text.contains("+unstaged\n"), "{text}");

        // Unstaged changes and untracked text keep working.
        fs::write(&mod_path, "unstaged\n").unwrap();
        let patch = handoff_patch(mod_path.to_str().unwrap(), None, 4096).unwrap();
        assert!(matches!(patch, HandoffPatch::Patch(text) if text.contains("-old\n+unstaged\n")));
        let untracked_path = dir.join("untracked.txt");
        fs::write(&untracked_path, "untracked\n").unwrap();
        let patch = handoff_patch(untracked_path.to_str().unwrap(), None, 4096).unwrap();
        assert!(matches!(patch, HandoffPatch::Patch(text) if text.contains("+untracked\n")));
        let diff = diff_for_path(untracked_path.to_str().unwrap(), 4096).unwrap();
        assert_eq!(diff["untracked"], true);
        assert!(diff["text"].as_str().unwrap().contains("+untracked\n"));

        // Unborn repository: staged new files compare against the empty tree.
        let empty = temp_repo("unborn");
        let first_path = empty.join("first.txt");
        fs::write(&first_path, "hello\n").unwrap();
        git(&empty, &["add", "first.txt"]);
        let patch = handoff_patch(first_path.to_str().unwrap(), None, 4096).unwrap();
        let HandoffPatch::Patch(text) = patch else {
            panic!("expected unborn staged patch, got {patch:?}");
        };
        assert!(text.contains("new file mode 100644"), "{text}");
        assert!(text.contains("@@ -0,0 +1"), "{text}");
        assert!(text.contains("+hello\n"), "{text}");
        let diff = diff_for_path(first_path.to_str().unwrap(), 4096).unwrap();
        assert!(diff["text"].as_str().unwrap().contains("+hello\n"));

        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(empty).unwrap();
    }

    #[test]
    fn diff_for_path_with_base_shows_branch_commits_and_deletions() {
        let dir = temp_repo("with-base");
        fs::write(dir.join("f.txt"), "one\n").unwrap();
        fs::write(dir.join("gone.txt"), "bye\n").unwrap();
        commit_all(&dir, "base");
        git(&dir, &["checkout", "-q", "-b", "feature"]);
        fs::write(dir.join("f.txt"), "two\n").unwrap();
        fs::remove_file(dir.join("gone.txt")).unwrap();
        commit_all(&dir, "feature");

        let f = dir.join("f.txt");
        let gone = dir.join("gone.txt");
        let default_f = diff_for_path(f.to_str().unwrap(), 4096).unwrap();
        assert!(default_f["text"].as_str().unwrap().trim().is_empty());
        let default_gone = diff_for_path(gone.to_str().unwrap(), 4096).unwrap();
        assert!(default_gone["text"].as_str().unwrap().trim().is_empty());

        let with_f = diff_for_path_with_base(f.to_str().unwrap(), Some("main"), 4096).unwrap();
        assert!(with_f["text"].as_str().unwrap().contains("-one\n+two\n"));
        let with_gone =
            diff_for_path_with_base(gone.to_str().unwrap(), Some("main"), 4096).unwrap();
        let text = with_gone["text"].as_str().unwrap();
        assert!(text.contains("deleted file mode"), "{text}");
        assert!(text.contains("-bye\n"), "{text}");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn untracked_binary_and_mode_only_diffs_are_clear_without_hunks() {
        let dir = temp_repo("no-hunks");
        let clean = dir.join("clean.txt");
        let bin = dir.join("bin.dat");
        let mode = dir.join("mode.sh");
        fs::write(&clean, "same\n").unwrap();
        fs::write(&bin, [0u8, 1, 2, 3]).unwrap();
        fs::write(&mode, "echo hi\n").unwrap();
        commit_all(&dir, "base");
        fs::write(&bin, [0u8, 1, 9, 3]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&mode).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&mode, perms).unwrap();
        }
        let untracked = dir.join("untracked.txt");
        let untracked_bin = dir.join("untracked.bin");
        fs::write(&untracked, "hello\n").unwrap();
        fs::write(&untracked_bin, [0u8, 0, 1, 2]).unwrap();

        // Untracked text has a synthesized complete new-file patch.
        let patch = handoff_patch(untracked.to_str().unwrap(), None, 4096).unwrap();
        let HandoffPatch::Patch(text) = patch else {
            panic!("expected untracked text patch, got {patch:?}");
        };
        assert!(text.contains("new file mode 100644"));
        assert!(text.contains("@@ -0,0 +1,1 @@"));
        assert!(text.contains("+hello\n"));
        let diff = diff_for_path(untracked.to_str().unwrap(), 4096).unwrap();
        assert_eq!(diff["untracked"], true);
        assert!(diff["text"].as_str().unwrap().contains("+hello\n"));

        // Untracked binary has no hunks and a clear binary message.
        assert_eq!(
            handoff_patch(untracked_bin.to_str().unwrap(), None, 4096).unwrap(),
            HandoffPatch::NoDiff
        );
        let diff = diff_for_path(untracked_bin.to_str().unwrap(), 4096).unwrap();
        assert_eq!(diff["untracked"], true);
        assert_eq!(diff["binary"], true);
        assert!(
            diff["text"]
                .as_str()
                .unwrap()
                .contains("Binary files /dev/null and b/untracked.bin differ")
        );

        // Tracked binary modification has no hunks but a clear binary message.
        assert_eq!(
            handoff_patch(bin.to_str().unwrap(), None, 4096).unwrap(),
            HandoffPatch::NoDiff
        );
        let diff = diff_for_path(bin.to_str().unwrap(), 4096).unwrap();
        assert_eq!(diff["untracked"], false);
        assert!(diff["text"].as_str().unwrap().contains("Binary files"));
        assert_eq!(diff["files"], 1);

        // Mode-only change has no hunks but reports the mode lines.
        #[cfg(unix)]
        {
            assert_eq!(
                handoff_patch(mode.to_str().unwrap(), None, 4096).unwrap(),
                HandoffPatch::NoDiff
            );
            let diff = diff_for_path(mode.to_str().unwrap(), 4096).unwrap();
            let text = diff["text"].as_str().unwrap();
            assert!(text.contains("old mode"), "{text}");
            assert!(text.contains("new mode"), "{text}");
        }

        // A clean tracked file has no diff and is not mistaken for untracked.
        assert_eq!(
            handoff_patch(clean.to_str().unwrap(), None, 4096).unwrap(),
            HandoffPatch::NoDiff
        );
        let diff = diff_for_path(clean.to_str().unwrap(), 4096).unwrap();
        assert_eq!(diff["untracked"], false);
        assert_eq!(diff["text"], "");
        assert_eq!(diff["files"], 0);

        fs::remove_dir_all(dir).unwrap();
    }
}
