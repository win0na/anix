use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use crate::gitops;
use crate::nix;
use crate::proc::{self, Mode};
use crate::ui::Ui;

/// Where `anix install` clones when there is no local checkout.
const DEFAULT_URL: &str = "https://github.com/win0na/anix.git";

/// Relative to `$HOME`; the same path `scripts/install` uses.
const MANAGED_RELATIVE: &str = ".config/anix";

/// What `ensure` should do with the managed checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// No checkout: clone it.
    Clone,
    /// An interrupted clone (only `.git`): remove it and clone again.
    Reclone,
    /// A git checkout: fast-forward it.
    Pull,
    /// A git checkout with local changes: leave it alone.
    SkipDirty,
    /// A checkout without `.git`, or a host without git: leave it alone.
    SkipNoGit,
    /// A dry run that would clone.
    WouldClone,
    /// A dry run that would remove a partial clone and clone again.
    WouldReclone,
    /// A dry run that would pull.
    WouldPull,
}

/// The managed-path decision, kept pure so the table is testable. `broken`
/// means an interrupted clone whose `.git` has no usable HEAD.
fn plan(
    exists: bool,
    is_checkout: bool,
    is_git: bool,
    broken: bool,
    dirty: bool,
    git_available: bool,
    dry_run: bool,
) -> Plan {
    if exists && !is_checkout && broken {
        return if dry_run {
            Plan::WouldReclone
        } else {
            Plan::Reclone
        };
    }
    if !exists || !is_checkout {
        // An existing empty directory is a valid clone target; a non-empty,
        // non-checkout directory bails before it reaches this table.
        return if dry_run { Plan::WouldClone } else { Plan::Clone };
    }
    if !is_git || !git_available {
        return Plan::SkipNoGit;
    }
    if dirty {
        return Plan::SkipDirty;
    }
    if dry_run {
        Plan::WouldPull
    } else {
        Plan::Pull
    }
}

/// Resolve a checkout for `anix install`, cloning or updating the managed one.
///
/// Returns `None` only when a dry run would clone: there is no checkout to
/// describe. `ANIX_ROOT` must name an anix checkout; a foreign flake above the
/// cwd is ignored. The managed checkout is `$HOME/.config/anix`.
pub fn ensure(ui: &Ui) -> Result<Option<PathBuf>> {
    let cwd = env::current_dir()?;

    if let Some(root) = env::var_os("ANIX_ROOT") {
        let path = PathBuf::from(root);
        if !looks_like_checkout(&path) {
            bail!(
                "ANIX_ROOT={} not anix checkout (needs flake.nix and pkgs/anix-cli)",
                path.display()
            );
        }
        if windows_mount(crate::probe::is_wsl(), &path) {
            ui.warn("ANIX_ROOT is on a Windows mount; Nix builds may fail");
        }
        return Ok(Some(path));
    }

    // A checkout on a Windows mount (a `wsl.exe` run starts in the translated
    // Windows workspace) is never adopted: Nix cannot build from 9p safely.
    let mut ignored: Option<PathBuf> = None;
    if let Some(root) = crate::config::find_root_above(&cwd) {
        if looks_like_checkout(&root) {
            if windows_mount(crate::probe::is_wsl(), &root) {
                ignored = Some(root);
            } else {
                return Ok(Some(root));
            }
        }
        // A foreign flake above the cwd is not this project, so it is not a
        // place to write `local/anix.toml` or git hooks.
    }

    let Some(home) = env::var_os("HOME") else {
        bail!("HOME is not set; cannot find or clone the anix checkout");
    };
    let target = PathBuf::from(home).join(MANAGED_RELATIVE);
    if let Some(root) = ignored {
        ui.note(&format!(
            "ignoring the checkout at {} (Windows mount); using {}",
            root.display(),
            target.display()
        ));
    }
    let exists = target.exists();
    let is_checkout = looks_like_checkout(&target);
    let is_git = target.join(".git").exists();
    let partial = exists && !is_checkout && only_git(&target);
    let git_available = nix::on_path("git");
    // Only an interrupted clone with an unusable HEAD may be deleted. A valid
    // repo whose worktree was cleaned still holds commits, branches, stashes.
    let broken = partial && git_available && !clone_has_head(&target);

    if (exists && !is_checkout && nonempty(&target) && !partial) || (partial && !broken) {
        bail!(
            "{} exists but not anix checkout; move it aside, then rerun",
            target.display()
        );
    }

    let dirty = is_checkout && is_git && git_available && gitops::dirty(&target);
    match plan(
        exists,
        is_checkout,
        is_git,
        broken,
        dirty,
        git_available,
        ui.dry_run,
    ) {
        Plan::WouldReclone => {
            ui.note("would remove partial clone and re-clone");
            Ok(None)
        }
        Plan::Reclone => {
            ui.warn("partial clone found; removing and re-cloning");
            fs::remove_dir_all(&target)?;
            clone(ui, &repo_url(), &target)?;
            Ok(Some(target))
        }
        Plan::WouldClone => {
            ui.note(&format!(
                "would clone {} to {}",
                repo_url(),
                target.display()
            ));
            Ok(None)
        }
        Plan::Clone => {
            clone(ui, &repo_url(), &target)?;
            Ok(Some(target))
        }
        Plan::WouldPull => {
            ui.info(&format!("would update {}", target.display()));
            Ok(Some(target))
        }
        Plan::Pull => {
            match gitops::pull_ff(&target) {
                Ok(true) => ui.info(&format!("updated {}", target.display())),
                Ok(false) => ui.warn("could not fast-forward the checkout; using the current copy"),
                Err(error) => {
                    ui.warn(&format!("could not update the checkout: {error:#}"));
                }
            }
            Ok(Some(target))
        }
        Plan::SkipDirty => {
            ui.warn("checkout has local changes; not pulling");
            Ok(Some(target))
        }
        Plan::SkipNoGit => {
            if is_git && !git_available {
                ui.note("git not on PATH; not updating");
            } else {
                ui.note(&format!(
                    "{} is not a git checkout; not updating",
                    target.display()
                ));
            }
            Ok(Some(target))
        }
    }
}

/// A checkout has a flake and the CLI crate, matching `scripts/install`. A
/// copied tree has no `.git`, so `.git` is not the test.
fn looks_like_checkout(path: &Path) -> bool {
    path.join("flake.nix").is_file() && path.join("pkgs/anix-cli").is_dir()
}

/// WSL mounts Windows drives below `/mnt`; a Nix build there goes over 9p and
/// is not safe.
fn windows_mount(wsl: bool, path: &Path) -> bool {
    wsl && path.starts_with("/mnt")
}

/// A clone interrupted before checkout leaves only `.git` in the directory.
fn only_git(path: &Path) -> bool {
    let Ok(entries) = fs::read_dir(path) else {
        return false;
    };
    let names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.len() == 1 && names[0] == ".git"
}

/// A usable repo has a HEAD commit; an interrupted clone (only an empty
/// `.git`) does not, so removing it loses nothing.
fn clone_has_head(path: &Path) -> bool {
    proc::run(
        "git",
        &[
            "-C",
            &path.display().to_string(),
            "rev-parse",
            "--verify",
            "HEAD",
        ],
        Mode::Capture,
    )
    .map(|output| output.success())
    .unwrap_or(false)
}

fn nonempty(path: &Path) -> bool {
    fs::read_dir(path)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
}

fn repo_url() -> String {
    env::var("ANIX_REPO_URL").unwrap_or_else(|_| DEFAULT_URL.to_string())
}

/// Clone into `target`, borrowing git from nixpkgs when it is not on PATH.
fn clone(ui: &Ui, url: &str, target: &Path) -> Result<()> {
    ui.step("cloning the repository");
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let dest = target.display().to_string();
    let ran = if nix::on_path("git") {
        ui.run("git", &["clone", url, dest.as_str()])?
    } else {
        ui.run(
            "nix",
            &[
                "--extra-experimental-features",
                "nix-command flakes",
                "shell",
                "nixpkgs#git",
                "-c",
                "git",
                "clone",
                url,
                dest.as_str(),
            ],
        )?
    };
    if !ran.ok() {
        bail!("git clone failed; check your network, then rerun");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_managed_plan_covers_every_state() {
        // Nothing there (or an empty existing directory): clone.
        assert_eq!(
            plan(false, false, false, false, false, true, false),
            Plan::Clone
        );
        assert_eq!(
            plan(false, false, false, false, false, true, true),
            Plan::WouldClone
        );
        assert_eq!(
            plan(true, false, false, false, false, true, false),
            Plan::Clone
        );
        assert_eq!(
            plan(true, false, false, false, false, true, true),
            Plan::WouldClone
        );

        // A broken interrupted clone (only `.git`, no HEAD) is removed and
        // cloned again. A valid repo whose worktree was cleaned still has a
        // HEAD, so `ensure` bails instead; it is never passed as `broken`.
        assert_eq!(
            plan(true, false, true, true, false, true, false),
            Plan::Reclone
        );
        assert_eq!(
            plan(true, false, true, true, false, true, true),
            Plan::WouldReclone
        );

        // A checkout without `.git` is used without updating.
        assert_eq!(
            plan(true, true, false, false, false, true, false),
            Plan::SkipNoGit
        );

        // A git checkout on a host without git is not inspected or updated.
        assert_eq!(
            plan(true, true, true, false, false, false, false),
            Plan::SkipNoGit
        );

        // A dirty checkout is never pulled.
        assert_eq!(
            plan(true, true, true, false, true, true, false),
            Plan::SkipDirty
        );
        assert_eq!(
            plan(true, true, true, false, true, true, true),
            Plan::SkipDirty
        );

        // A clean git checkout pulls, or says it would in a dry run.
        assert_eq!(
            plan(true, true, true, false, false, true, false),
            Plan::Pull
        );
        assert_eq!(
            plan(true, true, true, false, false, true, true),
            Plan::WouldPull
        );
    }

    #[test]
    fn a_windows_mount_is_only_on_wsl() {
        for (wsl, path, expected) in [
            (true, "/mnt/c/x", true),
            (true, "/mnt", true),
            (true, "/mnt/wsl/x", true),
            (false, "/mnt/c/x", false),
            (false, "/mnt", false),
            (true, "/home/x", false),
            (true, "/mntx", false),
            (false, "/home/x", false),
        ] {
            assert_eq!(
                windows_mount(wsl, Path::new(path)),
                expected,
                "windows_mount({wsl}, {path:?})"
            );
        }
    }

    #[test]
    fn a_checkout_needs_the_flake_and_the_cli() {
        let dir = std::env::temp_dir().join(format!("anix-checkout-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("pkgs/anix-cli")).unwrap();
        assert!(!looks_like_checkout(&dir));
        fs::write(dir.join("flake.nix"), "").unwrap();
        assert!(looks_like_checkout(&dir));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_partial_clone_is_only_a_git_directory() {
        let dir = std::env::temp_dir().join(format!("anix-partial-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".git")).unwrap();
        assert!(only_git(&dir));
        fs::write(dir.join("flake.nix"), "").unwrap();
        assert!(!only_git(&dir));
        fs::remove_dir_all(&dir).unwrap();
    }
}
