use std::path::Path;

use anyhow::{bail, Result};

use crate::proc::{self, Mode};

pub fn is_checkout(root: &Path) -> bool {
    root.join(".git").exists() && root.join("flake.nix").is_file()
}

/// True when the worktree has tracked changes. Untracked files are ignored: a
/// stale `install.status` in the checkout must not block a fast-forward.
pub fn dirty(root: &Path) -> bool {
    proc::run(
        "git",
        &[
            "-C",
            &root.display().to_string(),
            "status",
            "--porcelain",
            "--untracked-files=no",
        ],
        Mode::Capture,
    )
    .map(|output| output.success() && !output.stdout.trim().is_empty())
    .unwrap_or(false)
}

/// Fast-forward only. Returns false when the pull was skipped or failed.
pub fn pull_ff(root: &Path) -> Result<bool> {
    let output = proc::run(
        "git",
        &["-C", &root.display().to_string(), "pull", "--ff-only"],
        Mode::Capture,
    )?;
    Ok(output.success())
}

/// Fetch `git_ref` from origin and detach the checkout at it. The caller keeps
/// the current tree when either step fails, so the error carries git's output
/// instead of stopping the install.
pub fn switch_ref(root: &Path, git_ref: &str) -> Result<()> {
    let dir = root.display().to_string();
    let checkout = |git_ref: &str| {
        proc::run(
            "git",
            &["-C", &dir, "checkout", "--detach", git_ref],
            Mode::Capture,
        )
    };
    // A branch, tag, or commit already in the clone needs no fetch. A fresh
    // clone of main may not hold a pull-request merge commit, so fetch and
    // retry once when the checkout cannot resolve it.
    let first = checkout(git_ref)?;
    if first.success() {
        return Ok(());
    }
    let fetch = proc::run(
        "git",
        &["-C", &dir, "fetch", "origin", git_ref],
        Mode::Capture,
    )?;
    if !fetch.success() {
        bail!(
            "git fetch failed: {} (checkout: {})",
            message(&fetch),
            message(&first)
        );
    }
    let retry = checkout(git_ref)?;
    if !retry.success() {
        bail!("git checkout failed: {}", message(&retry));
    }
    Ok(())
}

/// What git said, so an error does not hide it.
fn message(output: &proc::Output) -> String {
    let stderr = output.stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_string();
    }
    match output.status.code() {
        Some(code) => format!("git exited with status {code}"),
        None => "git was killed by a signal".to_string(),
    }
}
