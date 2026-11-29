use std::path::Path;

use anyhow::Result;

use crate::proc::{self, Mode};

pub fn is_checkout(root: &Path) -> bool {
    root.join(".git").exists() && root.join("flake.nix").is_file()
}

/// True when the worktree has tracked changes or untracked files.
pub fn dirty(root: &Path) -> bool {
    proc::run(
        "git",
        &["-C", &root.display().to_string(), "status", "--porcelain"],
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
