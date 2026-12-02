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

/// Fast-forward only. Returns false when the pull was skipped or failed. The
/// mac switch asks before pulling, and a detached checkout is not expected
/// there; `update` is the install path that re-attaches.
pub fn pull_ff(root: &Path) -> Result<bool> {
    let output = proc::run(
        "git",
        &["-C", &root.display().to_string(), "pull", "--ff-only"],
        Mode::Capture,
    )?;
    Ok(output.success())
}

/// Attach a detached checkout to the default branch and fast-forward it.
///
/// A pinned run leaves a detached HEAD, where `git pull` has no upstream and
/// fails, so the checkout would stay on the pinned commit forever. A detached
/// tree is fetched and re-attached to `origin`'s default branch first, which
/// also fast-forwards it. Returns false when the update was skipped or failed;
/// the caller keeps the current tree.
pub fn update(root: &Path) -> Result<bool> {
    let dir = root.display().to_string();
    let attached = proc::run(
        "git",
        &["-C", &dir, "symbolic-ref", "-q", "HEAD"],
        Mode::Capture,
    )?;
    if attached.success() {
        let pull = proc::run(
            "git",
            &["-C", &dir, "pull", "--ff-only"],
            Mode::Capture,
        )?;
        return Ok(pull.success());
    }
    let fetch = proc::run("git", &["-C", &dir, "fetch", "origin"], Mode::Capture)?;
    if !fetch.success() {
        return Ok(false);
    }
    let branch = default_branch(&dir);
    let remote = format!("origin/{branch}");
    let checkout = proc::run(
        "git",
        &["-C", &dir, "checkout", "-B", &branch, &remote],
        Mode::Capture,
    )?;
    Ok(checkout.success())
}

/// The branch `refs/remotes/origin/HEAD` points at (`main` from `origin/main`).
/// A clone without a remote HEAD falls back to `main`.
fn default_branch(dir: &str) -> String {
    let output = proc::run(
        "git",
        &[
            "-C",
            dir,
            "symbolic-ref",
            "-q",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
        Mode::Capture,
    );
    let Ok(output) = output else {
        return "main".to_string();
    };
    if !output.success() {
        return "main".to_string();
    }
    let name = output.stdout.trim();
    if name.is_empty() {
        return "main".to_string();
    }
    name.strip_prefix("origin/").unwrap_or(name).to_string()
}

/// Fetch `git_ref` from origin and detach the checkout at it.
///
/// The fetch comes first: a branch ref (`main`, `feature/x`) would otherwise
/// resolve from the clone-time local branch and never move, and a pull request
/// ref (`pull/12/head`) is not in the clone at all. The caller keeps the
/// current tree when both steps fail, so the error carries git's output instead
/// of stopping the install.
pub fn switch_ref(root: &Path, git_ref: &str) -> Result<()> {
    let dir = root.display().to_string();
    let fetch = proc::run(
        "git",
        &["-C", &dir, "fetch", "origin", git_ref],
        Mode::Capture,
    );
    if let Ok(fetch) = &fetch {
        if fetch.success() {
            let checkout = proc::run(
                "git",
                &["-C", &dir, "checkout", "--detach", "FETCH_HEAD"],
                Mode::Capture,
            )?;
            if checkout.success() {
                return Ok(());
            }
            bail!("git checkout FETCH_HEAD failed: {}", message(&checkout));
        }
    }
    // No fetch (an offline rerun, or a ref that only exists locally): use the
    // ref as it stands in the clone before giving up.
    let checkout = proc::run(
        "git",
        &["-C", &dir, "checkout", "--detach", git_ref],
        Mode::Capture,
    )?;
    if checkout.success() {
        return Ok(());
    }
    let fetch_message = match &fetch {
        Ok(output) => message(output),
        Err(error) => format!("{error:#}"),
    };
    bail!(
        "git fetch origin {git_ref} failed: {fetch_message} (checkout: {})",
        message(&checkout)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    fn commit(dir: &Path, message: &str) -> bool {
        git(
            dir,
            &[
                "-c",
                "user.name=anix test",
                "-c",
                "user.email=anix@example.invalid",
                "commit",
                "-m",
                message,
            ],
        )
    }

    fn head(dir: &Path) -> String {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .unwrap_or_default()
    }

    /// A bare `origin` whose HEAD is `main`, a `seed` clone to push from, and a
    /// `clone` checkout to test against. None when git is not installed.
    fn fixture(name: &str) -> Option<(PathBuf, PathBuf, PathBuf)> {
        let available = Command::new("git")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        if !available {
            return None;
        }
        let base = std::env::temp_dir().join(format!("anix-gitops-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let origin = base.join("origin");
        let seed = base.join("seed");
        let clone = base.join("clone");
        fs::create_dir_all(&seed).unwrap();
        assert!(git(
            &base,
            &["init", "--bare", "-b", "main", origin.to_str().unwrap()]
        ));
        assert!(git(&seed, &["init", "-b", "main"]));
        fs::write(seed.join("flake.nix"), "").unwrap();
        assert!(git(&seed, &["add", "flake.nix"]));
        assert!(commit(&seed, "seed"));
        assert!(git(
            &seed,
            &["remote", "add", "origin", origin.to_str().unwrap()]
        ));
        assert!(git(&seed, &["push", "origin", "main"]));
        assert!(git(
            &base,
            &["clone", origin.to_str().unwrap(), clone.to_str().unwrap()]
        ));
        Some((seed, clone, base))
    }

    #[test]
    fn a_detached_checkout_reattaches_to_the_default_branch() {
        let Some((seed, clone, base)) = fixture("reattach") else {
            return;
        };
        // Advance origin/main after the clone: re-attaching must land on the
        // new commit, not the one the clone was taken at.
        fs::write(seed.join("flake.nix"), "advanced\n").unwrap();
        assert!(git(&seed, &["add", "flake.nix"]));
        assert!(commit(&seed, "advance"));
        assert!(git(&seed, &["push", "origin", "main"]));
        let advanced = head(&seed);

        assert!(git(&clone, &["checkout", "--detach", "HEAD"]));
        assert!(update(&clone).unwrap());
        // -B main reset the local branch to origin/main, so HEAD moved too.
        assert_eq!(head(&clone), advanced);
        let branch = Command::new("git")
            .arg("-C")
            .arg(&clone)
            .args(["symbolic-ref", "--short", "-q", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&branch.stdout).trim(), "main");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_branch_ref_is_fetched_before_detaching() {
        let Some((seed, clone, base)) = fixture("switch") else {
            return;
        };
        fs::write(seed.join("flake.nix"), "advanced\n").unwrap();
        assert!(git(&seed, &["add", "flake.nix"]));
        assert!(commit(&seed, "advance"));
        assert!(git(&seed, &["push", "origin", "main"]));
        let advanced = head(&seed);

        // A detached checkout is the pinned state a later pin switches from.
        assert!(git(&clone, &["checkout", "--detach", "HEAD"]));
        switch_ref(&clone, "main").unwrap();
        assert_eq!(head(&clone), advanced);
        let _ = fs::remove_dir_all(&base);
    }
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
