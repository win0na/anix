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
    /// A git checkout: move it to the pinned ref.
    Checkout,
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
    /// A dry run that would check out the pinned ref.
    WouldCheckout,
}

/// The managed-path decision, kept pure so the table is testable. `broken`
/// means an interrupted clone whose `.git` has no usable HEAD. A pinned `ref`
/// replaces the fast-forward: the checkout is detached at it instead.
fn plan(
    exists: bool,
    is_checkout: bool,
    is_git: bool,
    broken: bool,
    dirty: bool,
    git_available: bool,
    git_ref: Option<&str>,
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
    if git_ref.is_some() {
        return if dry_run {
            Plan::WouldCheckout
        } else {
            Plan::Checkout
        };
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
///
/// A pinned `ANIX_FLAKE` (`github:owner/repo/ref#anix`) or `ANIX_REPO_REF`
/// decides what is cloned and checked out, so a test run installs the revision
/// it tested rather than whatever `main` holds.
pub fn ensure(ui: &Ui) -> Result<Option<PathBuf>> {
    let cwd = env::current_dir()?;
    let (url, git_ref) = repo_target();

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
        git_ref.as_deref(),
        ui.dry_run,
    ) {
        Plan::WouldReclone => {
            ui.note("would remove partial clone and re-clone");
            Ok(None)
        }
        Plan::Reclone => {
            ui.warn("partial clone found; removing and re-cloning");
            fs::remove_dir_all(&target)?;
            clone(ui, &url, git_ref.as_deref(), &target)?;
            Ok(Some(target))
        }
        Plan::WouldClone => {
            ui.note(&clone_note(&url, &target, git_ref.as_deref()));
            Ok(None)
        }
        Plan::Clone => {
            clone(ui, &url, git_ref.as_deref(), &target)?;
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
        Plan::WouldCheckout => {
            if let Some(git_ref) = git_ref.as_deref() {
                ui.info(&format!("would check out {git_ref}"));
            }
            Ok(Some(target))
        }
        Plan::Checkout => {
            if let Some(git_ref) = git_ref.as_deref() {
                match gitops::switch_ref(&target, git_ref) {
                    Ok(()) => ui.info(&format!("checked out {git_ref}")),
                    Err(error) => ui.warn(&format!(
                        "could not switch to {git_ref}; using the current copy: {error:#}"
                    )),
                }
            }
            Ok(Some(target))
        }
        Plan::SkipDirty => {
            match git_ref.as_deref() {
                Some(git_ref) => {
                    ui.warn(&format!("checkout has local changes; not switching to {git_ref}"))
                }
                None => ui.warn("checkout has local changes; not pulling"),
            }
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

/// A checkout has a flake and the CLI crate. A copied tree has no `.git`, so
/// `.git` is not the test; the one definition lives in `config`.
fn looks_like_checkout(path: &Path) -> bool {
    crate::config::is_checkout(path)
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

/// Parse a `github:owner/repo[/ref][#fragment]` flake ref into the clone URL
/// and, when it names one, the revision to check out. The fragment selects the
/// flake output (`#anix`), not a revision. Pure, for tests.
pub fn flake_source(flake: &str) -> Option<(String, Option<String>)> {
    let source = flake.strip_prefix("github:")?;
    let source = source.split('#').next()?;
    // A query pins by another route (`?rev=`); it is not a path segment and
    // would otherwise end up inside the repository name.
    if source.contains('?') {
        return None;
    }
    let mut segments = source.split('/').filter(|segment| !segment.is_empty());
    let owner = segments.next()?;
    let repo = segments.next()?;
    let git_ref = segments.next().map(str::to_string);
    Some((format!("https://github.com/{owner}/{repo}.git"), git_ref))
}

/// The URL to clone and the ref to check out: `ANIX_REPO_URL` wins, then the
/// github URL in `ANIX_FLAKE`, then the default. `ANIX_REPO_REF` wins over the
/// flake's own ref.
fn repo_target() -> (String, Option<String>) {
    let flake = env::var("ANIX_FLAKE")
        .ok()
        .filter(|flake| !flake.trim().is_empty())
        .and_then(|flake| flake_source(&flake));
    let url = env::var("ANIX_REPO_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .or_else(|| flake.as_ref().map(|(url, _)| url.clone()))
        .unwrap_or_else(|| DEFAULT_URL.to_string());
    let git_ref = env::var("ANIX_REPO_REF")
        .ok()
        .filter(|git_ref| !git_ref.trim().is_empty())
        .or_else(|| flake.and_then(|(_, git_ref)| git_ref));
    (url, git_ref)
}

/// The dry-run line for a clone, naming the revision it would detach at.
fn clone_note(url: &str, target: &Path, git_ref: Option<&str>) -> String {
    match git_ref {
        Some(git_ref) => format!(
            "would clone {url} to {} and check out {git_ref}",
            target.display()
        ),
        None => format!("would clone {url} to {}", target.display()),
    }
}

/// Clone into `target`, borrowing git from nixpkgs when it is not on PATH, and
/// detach at `git_ref` when one is pinned.
fn clone(ui: &Ui, url: &str, git_ref: Option<&str>, target: &Path) -> Result<()> {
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
    if let Some(git_ref) = git_ref {
        checkout_at(ui, target, git_ref)?;
    }
    Ok(())
}

/// Run git, borrowing it from nixpkgs when it is not on PATH.
fn git(ui: &Ui, args: &[&str]) -> Result<proc::Output> {
    if nix::on_path("git") {
        return ui.capture("git", args);
    }
    let mut all = vec![
        "--extra-experimental-features",
        "nix-command flakes",
        "shell",
        "nixpkgs#git",
        "-c",
        "git",
    ];
    all.extend_from_slice(args);
    ui.capture("nix", &all)
}

/// Detach a fresh clone at `git_ref`. The clone usually holds every branch, so
/// a commit on one resolves without a fetch; a pull-request merge commit may
/// not, so fetch it and retry once. A failure stops the install: an empty clone
/// is not a usable checkout.
fn checkout_at(ui: &Ui, target: &Path, git_ref: &str) -> Result<()> {
    let dest = target.display().to_string();
    let first = git(ui, &["-C", dest.as_str(), "checkout", "--detach", git_ref])?;
    if !first.success() {
        let fetch = git(ui, &["-C", dest.as_str(), "fetch", "origin", git_ref])?;
        if !fetch.success() {
            bail!(
                "could not check out {git_ref}: {}; git fetch failed: {}",
                git_message(&first),
                git_message(&fetch)
            );
        }
        let retry = git(ui, &["-C", dest.as_str(), "checkout", "--detach", git_ref])?;
        if !retry.success() {
            bail!("could not check out {git_ref}: {}", git_message(&retry));
        }
    }
    ui.info(&format!("checked out {git_ref}"));
    Ok(())
}

/// What git said, so the error does not hide it.
fn git_message(output: &proc::Output) -> String {
    let stderr = output.stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_string();
    }
    match output.status.code() {
        Some(code) => format!("git exited with status {code}"),
        None => "git was killed by a signal".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_managed_plan_covers_every_state() {
        // No pinned ref: the release behavior.
        let managed = |exists, is_checkout, is_git, broken, dirty, git_available, dry_run| {
            plan(exists, is_checkout, is_git, broken, dirty, git_available, None, dry_run)
        };
        // Nothing there (or an empty existing directory): clone.
        assert_eq!(
            managed(false, false, false, false, false, true, false),
            Plan::Clone
        );
        assert_eq!(
            managed(false, false, false, false, false, true, true),
            Plan::WouldClone
        );
        assert_eq!(
            managed(true, false, false, false, false, true, false),
            Plan::Clone
        );
        assert_eq!(
            managed(true, false, false, false, false, true, true),
            Plan::WouldClone
        );

        // A broken interrupted clone (only `.git`, no HEAD) is removed and
        // cloned again. A valid repo whose worktree was cleaned still has a
        // HEAD, so `ensure` bails instead; it is never passed as `broken`.
        assert_eq!(
            managed(true, false, true, true, false, true, false),
            Plan::Reclone
        );
        assert_eq!(
            managed(true, false, true, true, false, true, true),
            Plan::WouldReclone
        );

        // A checkout without `.git` is used without updating.
        assert_eq!(
            managed(true, true, false, false, false, true, false),
            Plan::SkipNoGit
        );

        // A git checkout on a host without git is not inspected or updated.
        assert_eq!(
            managed(true, true, true, false, false, false, false),
            Plan::SkipNoGit
        );

        // A dirty checkout is never pulled.
        assert_eq!(
            managed(true, true, true, false, true, true, false),
            Plan::SkipDirty
        );
        assert_eq!(
            managed(true, true, true, false, true, true, true),
            Plan::SkipDirty
        );

        // A clean git checkout pulls, or says it would in a dry run.
        assert_eq!(
            managed(true, true, true, false, false, true, false),
            Plan::Pull
        );
        assert_eq!(
            managed(true, true, true, false, false, true, true),
            Plan::WouldPull
        );
    }

    #[test]
    fn a_pinned_ref_is_checked_out_instead_of_pulled() {
        // A clean checkout detaches at the ref, or says it would.
        assert_eq!(
            plan(true, true, true, false, false, true, Some("3d1e749"), false),
            Plan::Checkout
        );
        assert_eq!(
            plan(true, true, true, false, false, true, Some("3d1e749"), true),
            Plan::WouldCheckout
        );
        // Local changes still win: the tree is never switched from under them.
        assert_eq!(
            plan(true, true, true, false, true, true, Some("3d1e749"), false),
            Plan::SkipDirty
        );
        // A missing checkout still clones; the ref applies after the clone.
        assert_eq!(
            plan(false, false, false, false, false, true, Some("3d1e749"), true),
            Plan::WouldClone
        );
    }

    #[test]
    fn the_github_flake_names_the_clone_and_the_ref() {
        assert_eq!(
            flake_source("github:win0na/anix"),
            Some(("https://github.com/win0na/anix.git".to_string(), None))
        );
        // The fragment names the flake output, not the revision.
        assert_eq!(
            flake_source("github:win0na/anix/832d3ef#anix"),
            Some((
                "https://github.com/win0na/anix.git".to_string(),
                Some("832d3ef".to_string())
            ))
        );
        assert_eq!(
            flake_source("github:win0na/anix/main"),
            Some((
                "https://github.com/win0na/anix.git".to_string(),
                Some("main".to_string())
            ))
        );
        // A path flake is not a git source, and a lone owner names no repo.
        assert_eq!(flake_source("path:/x#anix"), None);
        assert_eq!(flake_source("github:owner"), None);
        assert_eq!(flake_source("github:owner/repo?rev=abc#anix"), None);
    }

    #[test]
    fn a_clone_note_names_the_revision_to_check_out() {
        let target = Path::new("/home/x/.config/anix");
        assert_eq!(
            clone_note("https://github.com/win0na/anix.git", target, Some("3d1e749")),
            "would clone https://github.com/win0na/anix.git to /home/x/.config/anix and check out 3d1e749"
        );
        assert_eq!(
            clone_note("https://github.com/win0na/anix.git", target, None),
            "would clone https://github.com/win0na/anix.git to /home/x/.config/anix"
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
