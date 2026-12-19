use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use crate::gitops;
use crate::nix;
use crate::proc;
use crate::ui::Ui;

/// Relative to `$HOME`: the managed config checkout, overridden by
/// ANIX_CONFIG_DIR (or the global `--config-dir`).
const MANAGED_RELATIVE: &str = ".config/anix-config";

/// What a checkout must contain beyond `flake.nix`: the monorepo's CLI crate
/// or a config repository's host inventory.
const CHECKOUT_MARKERS: &str = "needs flake.nix and crates/anix or hosts/inventory.toml";

/// No config repository is configured, and a checkout has to be cloned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingConfigRepo;

impl std::fmt::Display for MissingConfigRepo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "no config repository is configured; pass --config-repo to the installer or set ANIX_CONFIG_REPO (or use ANIX_ROOT/--config-dir for a local checkout)"
        )
    }
}

impl std::error::Error for MissingConfigRepo {}

/// What `ensure` should do with the managed checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// No checkout: clone it.
    Clone,
    /// An interrupted clone (only `.git`): remove it and clone again.
    Reclone,
    /// A git checkout: fast-forward it, re-attaching a detached HEAD first.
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

/// What a repo setting names for this install: a repository to clone, or a
/// checkout already on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A git URL or `github:owner/repo[/ref]`: clone `url`, then detach at
    /// `git_ref`.
    Git {
        url: String,
        git_ref: Option<String>,
    },
    /// `path:<dir>`, `.`, `./…` or an absolute path: use that checkout as it is.
    Path(PathBuf),
}

/// Resolve a checkout for `anix install`, cloning or updating the managed one.
///
/// Returns `None` only when a dry run would clone: there is no checkout to
/// describe. `ANIX_ROOT` must name a config checkout; a foreign flake above
/// the cwd is ignored. The managed checkout is `$HOME/.config/anix-config`,
/// or ANIX_CONFIG_DIR when that is set.
///
/// ANIX_CONFIG_REPO and ANIX_CONFIG_REF name the repository to clone.
/// ANIX_FLAKE, ANIX_REPO_URL, and ANIX_REPO_REF remain deprecated overrides.
/// A requested ref decides what is installed, so a test run installs the
/// revision it tested rather than whatever a branch holds.
pub fn ensure(ui: &Ui) -> Result<Option<PathBuf>> {
    let cwd = env::current_dir()?;
    // A checkout already on disk needs no clone source. Resolve the
    // repository lazily so a missing one is only fatal where a clone happens.
    let target = match repo_target() {
        Ok(target) => Some(target),
        Err(error) if error.is::<MissingConfigRepo>() => None,
        Err(error) => return Err(error),
    };

    // An explicit `ANIX_ROOT` wins over a `path:` source. The pin from a
    // repository source still applies; a path names a checkout the same way,
    // and following it instead would silently ignore the variable.
    if let Some(root) = env::var_os("ANIX_ROOT") {
        let path = PathBuf::from(root);
        if !looks_like_checkout(&path) {
            bail!(
                "ANIX_ROOT={} is not a config checkout ({CHECKOUT_MARKERS})",
                path.display()
            );
        }
        if windows_mount(crate::probe::is_wsl(), &path) {
            ui.warn("ANIX_ROOT is on a Windows mount; Nix builds may fail");
        }
        let git_ref = match target.as_ref() {
            Some(Source::Git { git_ref, .. }) => git_ref.clone(),
            Some(Source::Path(_)) => {
                ui.detail("ANIX_ROOT takes precedence over the path in ANIX_FLAKE");
                None
            }
            None => None,
        };
        // The user pointed at this checkout: apply the pin, but do not follow
        // the branch there.
        adopt(ui, &path, git_ref.as_deref(), false)?;
        return Ok(Some(path));
    }

    // A local path source names the checkout itself.
    if let Some(Source::Path(dir)) = &target {
        // A relative flake ref is relative to where the user ran the command;
        // resolve it once so later steps do not depend on the cwd.
        let dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if !looks_like_checkout(&dir) {
            bail!(
                "the configured checkout {} is not a config checkout ({CHECKOUT_MARKERS})",
                dir.display()
            );
        }
        if windows_mount(crate::probe::is_wsl(), &dir) {
            ui.warn("the configured checkout is on a Windows mount; Nix builds may fail");
        }
        // The path is the result of a real run; on a dry run it is part of the
        // plan, so it goes to stderr with the rest of the narration.
        let message = format!("using the checkout at {}", dir.display());
        if ui.dry_run {
            ui.detail(&message);
        } else {
            ui.info(&message);
        }
        return Ok(Some(dir));
    }
    let git_ref = match &target {
        Some(Source::Git { git_ref, .. }) => git_ref.clone(),
        _ => None,
    };

    let managed = managed_target();
    // A checkout on a Windows mount (a `wsl.exe` run starts in the translated
    // Windows workspace) is never adopted: Nix cannot build from 9p safely.
    let mut ignored: Option<PathBuf> = None;
    if let Some(root) = crate::config::find_root_above(&cwd) {
        if looks_like_checkout(&root) {
            if windows_mount(crate::probe::is_wsl(), &root) {
                ignored = Some(root);
            } else {
                // Running from inside the managed checkout must still update it,
                // so a checkout found via the cwd follows `main` when it is the
                // managed one. Any other checkout is used as it stands.
                let is_managed = managed
                    .as_ref()
                    .is_some_and(|target| same_path(&root, target));
                adopt(ui, &root, git_ref.as_deref(), is_managed)?;
                return Ok(Some(root));
            }
        }
        // A foreign flake above the cwd is not this project, so it is not a
        // place to write `local/anix.toml` or git hooks.
    }

    let clone_url = match &target {
        Some(Source::Git { url, .. }) => Some(url.clone()),
        _ => None,
    };
    let Some(target) = managed else {
        bail!("HOME is not set and --config-dir is not given; cannot find or clone the config checkout");
    };
    if let Some(root) = ignored {
        ui.detail(&format!(
            "ignoring the checkout at {} (Windows mount); using {}",
            root.display(),
            target.display()
        ));
    }
    let exists = target.exists();
    let is_checkout = looks_like_checkout(&target);
    let is_git = target.join(".git").exists();
    let partial = exists && !is_checkout && only_git(&target);
    // A Mac install copies `local/` from anix before the first clone. That
    // directory is not a foreign checkout, so clone into it and keep the copy.
    let local_only = exists && !is_checkout && only_local(&target);
    let git_available = nix::on_path("git");
    // Only an interrupted clone with no usable HEAD may be deleted. A valid
    // repo whose worktree was cleaned still holds commits, branches and
    // stashes, so an unreadable history is an error rather than a reason to
    // remove it. A dry run with no git at all only prints `WouldReclone`, so
    // it may plan the removal it would perform.
    let broken = if !partial {
        false
    } else if ui.dry_run && !git_available {
        true
    } else {
        match head_state(ui, &target) {
            Some(has_head) => partial_is_broken(partial, has_head),
            None => bail!(
                "{} has a .git but its history cannot be read; move it aside, then rerun",
                target.display()
            ),
        }
    };

    if (exists && !is_checkout && nonempty(&target) && !partial && !local_only)
        || (partial && !broken)
    {
        bail!(
            "{} exists but is not a config checkout; move it aside, then rerun",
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
            clone_url.as_deref().ok_or(MissingConfigRepo)?;
            ui.would("remove partial clone and re-clone");
            Ok(None)
        }
        Plan::Reclone => {
            let url = clone_url.as_deref().ok_or(MissingConfigRepo)?;
            ui.warn("partial clone found; removing and re-cloning");
            fs::remove_dir_all(&target)?;
            clone(ui, url, git_ref.as_deref(), &target)?;
            Ok(Some(target))
        }
        Plan::WouldClone => {
            let url = clone_url.as_deref().ok_or(MissingConfigRepo)?;
            let note = clone_note(url, &target, git_ref.as_deref());
            if local_only {
                ui.would(&format!("{note}, keeping local/"));
            } else {
                ui.would(&note);
            }
            Ok(None)
        }
        Plan::Clone => {
            let url = clone_url.as_deref().ok_or(MissingConfigRepo)?;
            if local_only {
                clone_keeping_local(ui, url, git_ref.as_deref(), &target)?;
            } else {
                clone(ui, url, git_ref.as_deref(), &target)?;
            }
            Ok(Some(target))
        }
        Plan::WouldPull => {
            ui.would(&format!("update {}", target.display()));
            Ok(Some(target))
        }
        Plan::Pull => {
            update_checkout(ui, &target);
            Ok(Some(target))
        }
        Plan::WouldCheckout => {
            if let Some(git_ref) = git_ref.as_deref() {
                ui.would(&format!("check out {git_ref}"));
            }
            Ok(Some(target))
        }
        Plan::Checkout => {
            if let Some(git_ref) = git_ref.as_deref() {
                switch_to(ui, &target, git_ref)?;
            }
            Ok(Some(target))
        }
        Plan::SkipDirty => {
            match git_ref.as_deref() {
                // A requested pin is never silently skipped: installing the
                // current tree while claiming the pin would run untested code.
                Some(git_ref) => return Err(pin_error(true, git_available, true, git_ref)),
                None => ui.warn("checkout has local changes; not pulling"),
            }
            Ok(Some(target))
        }
        Plan::SkipNoGit => {
            if let Some(git_ref) = git_ref.as_deref() {
                return Err(pin_error(is_git, git_available, false, git_ref));
            }
            skip_no_git(ui, &target, is_git, git_available);
            Ok(Some(target))
        }
    }
}

/// Apply the pin to a checkout that already exists. A pinned ref detaches it at
/// that ref when the tree is clean, and warns instead when it is not. Without a
/// pin the checkout is updated only when `update_when_unpinned` says so: the
/// managed checkout follows `main`, a checkout the user pointed at
/// is left alone.
fn adopt(ui: &Ui, root: &Path, git_ref: Option<&str>, update_when_unpinned: bool) -> Result<()> {
    let is_git = root.join(".git").exists();
    let git_available = nix::on_path("git");
    if git_ref.is_none() && !update_when_unpinned {
        if is_git && !git_available {
            ui.detail("git not on PATH; not updating");
        }
        return Ok(());
    }
    let dirty = is_git && git_available && gitops::dirty(root);
    match plan(
        true,
        true,
        is_git,
        false,
        dirty,
        git_available,
        git_ref,
        ui.dry_run,
    ) {
        Plan::Checkout => {
            if let Some(git_ref) = git_ref {
                switch_to(ui, root, git_ref)?;
            }
        }
        Plan::WouldCheckout => {
            if let Some(git_ref) = git_ref {
                ui.would(&format!("check out {git_ref}"));
            }
        }
        Plan::Pull => update_checkout(ui, root),
        Plan::WouldPull => ui.would(&format!("update {}", root.display())),
        Plan::SkipDirty => match git_ref {
            Some(git_ref) => return Err(pin_error(true, git_available, true, git_ref)),
            None => ui.warn("checkout has local changes; not pulling"),
        },
        Plan::SkipNoGit => match git_ref {
            Some(git_ref) => return Err(pin_error(is_git, git_available, false, git_ref)),
            None => skip_no_git(ui, root, is_git, git_available),
        },
        // Cloning is the managed path's business; an adopted checkout exists.
        _ => {}
    }
    Ok(())
}

/// Detach the checkout at `git_ref`, or say it would. A failure is fatal: the
/// install must not proceed on the old tree while claiming the pin.
fn switch_to(ui: &Ui, root: &Path, git_ref: &str) -> Result<()> {
    if ui.dry_run {
        ui.would(&format!("check out {git_ref}"));
        return Ok(());
    }
    match gitops::switch_ref(root, git_ref) {
        Ok(()) => {
            ui.info(&format!("checked out {git_ref}"));
            Ok(())
        }
        Err(error) => bail!("could not switch to {git_ref}: {error:#}"),
    }
}

/// Fast-forward the checkout, re-attaching a detached HEAD first, or say it
/// would.
fn update_checkout(ui: &Ui, root: &Path) {
    if ui.dry_run {
        ui.would(&format!("update {}", root.display()));
        return;
    }
    match gitops::update(root) {
        Ok(true) => ui.info(&format!("updated {}", root.display())),
        Ok(false) => ui.warn("could not update the checkout; using the current copy"),
        Err(error) => {
            ui.warn(&format!("could not update the checkout: {error:#}"));
        }
    }
}

/// Why a requested pin cannot be applied. Skipping it would install whatever
/// tree happens to be there while the caller believes the pin was honored, so
/// every one of these is fatal. `dirty` wins: a switch would overwrite the
/// user's work.
fn pin_error(is_git: bool, git_available: bool, dirty: bool, git_ref: &str) -> anyhow::Error {
    if dirty {
        return anyhow::anyhow!(
            "checkout has local changes; commit or stash before switching to {git_ref}"
        );
    }
    if is_git && !git_available {
        return anyhow::anyhow!(
            "a pinned checkout ref needs git on PATH; run nix shell nixpkgs#git -c anix install (cannot switch to {git_ref})"
        );
    }
    anyhow::anyhow!("checkout is not a git checkout; cannot switch to {git_ref}")
}

/// Why a checkout was not updated: no git on the host, or no repository.
fn skip_no_git(ui: &Ui, root: &Path, is_git: bool, git_available: bool) {
    if is_git && !git_available {
        ui.detail("git not on PATH; not updating");
    } else {
        ui.detail(&format!(
            "{} is not a git checkout; not updating",
            root.display()
        ));
    }
}

/// The config checkout this tool clones and follows: `$HOME/.config/anix-config`,
/// or ANIX_CONFIG_DIR when it is set (the global `--config-dir` sets it).
pub(crate) fn managed_target() -> Option<PathBuf> {
    let home = env::var_os("HOME").map(PathBuf::from);
    let explicit = env::var_os("ANIX_CONFIG_DIR").map(PathBuf::from);
    managed_path(home.as_deref(), explicit.as_deref())
}

/// The managed path decision. An explicit directory wins over the home
/// default, and an empty value is unset. Pure, for tests.
fn managed_path(home: Option<&Path>, explicit: Option<&Path>) -> Option<PathBuf> {
    let explicit = explicit.filter(|dir| !dir.as_os_str().is_empty());
    match explicit {
        Some(dir) => Some(dir.to_path_buf()),
        None => home.map(|home| home.join(MANAGED_RELATIVE)),
    }
}

/// The config checkout as a remote shell sees it. `$HOME` is left for the
/// remote host to expand, so this is a literal, not the local managed path.
/// Every staging and backup path beside it derives from this base.
pub(crate) fn remote_config_dir() -> &'static str {
    "$HOME/.config/anix-config"
}

/// A path beside the remote config checkout: `.new` for the staged copy,
/// `.stage.$$` for a transfer, `.bak.<timestamp>.<pid>` for the swap backup.
pub(crate) fn remote_config_beside(suffix: &str) -> String {
    format!("{}{suffix}", remote_config_dir())
}

/// The flake ref for a config checkout on a remote host.
pub(crate) fn remote_config_flake(attr: &str) -> String {
    format!("path:{}#{attr}", remote_config_dir())
}

/// Two paths name the same directory when their canonical forms match. A
/// canonicalization failure falls back to the literal paths.
fn same_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// A checkout has a flake and the CLI crate. A copied tree has no `.git`, so
/// `.git` is not the test; the one definition lives in `config`.
fn looks_like_checkout(path: &Path) -> bool {
    crate::config::is_checkout(path)
}

/// WSL mounts Windows drives below `/mnt`; a Nix build there goes over 9p and
/// is not safe. `/mnt/wsl` and `/mnt/wslg` are WSL's own tmpfs mounts, not
/// Windows drives, so they follow the flake's `wsl|wslg` rule and are not
/// classified as a Windows mount.
fn windows_mount(wsl: bool, path: &Path) -> bool {
    if !wsl {
        return false;
    }
    let text = path.to_string_lossy();
    if text != "/mnt" && !text.starts_with("/mnt/") {
        return false;
    }
    let name = text
        .trim_start_matches("/mnt")
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default();
    !matches!(name, "wsl" | "wslg")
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

/// A Mac install copies `local/` before the first command, so the directory is
/// non-empty but still a valid clone target. Finder's `.DS_Store` may join it.
fn only_local(path: &Path) -> bool {
    let Ok(entries) = fs::read_dir(path) else {
        return false;
    };
    let names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    !names.is_empty()
        && names
            .iter()
            .all(|name| name == "local" || name == ".DS_Store" || name == "sops-bootstrap.json")
}

/// Whether a partial clone (only `.git`) may be removed and cloned again. A
/// partial tree with a HEAD is a valid repo whose worktree was cleaned, so it
/// is never removed; one with no HEAD is an interrupted clone.
fn partial_is_broken(partial: bool, has_head: bool) -> bool {
    partial && !has_head
}

/// Whether a partial tree has a usable HEAD. `None` means the history could
/// not be read at all, which is never a reason to delete it. `git` borrows
/// `nixpkgs#git` when git is not on PATH, matching the repair it guards.
fn head_state(ui: &Ui, path: &Path) -> Option<bool> {
    let dir = path.display().to_string();
    let probe = git(ui, &["-C", dir.as_str(), "rev-parse", "--git-dir"]).ok()?;
    if !probe.success() {
        return None;
    }
    let head = git(ui, &["-C", dir.as_str(), "rev-parse", "--verify", "HEAD"]).ok()?;
    Some(head.success())
}

fn nonempty(path: &Path) -> bool {
    fs::read_dir(path)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
}

/// Parse a flake ref into what this install needs.
///
/// `github:owner/repo[/ref][?rev=<sha>|?ref=<name>][#fragment]` names the clone
/// URL and the revision to check out; the fragment selects the flake output
/// (`#anix`), not a revision. The remaining path is a ref in full, so
/// `pull/12/head` and `feature/x` survive. A query `rev`/`ref` wins over the
/// path. `path:<dir>` names a checkout instead, and so do the local forms `nix
/// run` accepts: `.`, `./…`, `../…` and an absolute path. Anything else, or a
/// query that names no revision, returns None so the caller refuses the pin
/// rather than installing `main`. Pure, for tests.
pub fn flake_source(flake: &str) -> Option<Source> {
    let source = flake.split('#').next()?;
    if let Some(dir) = source.strip_prefix("path:") {
        if dir.is_empty() {
            return None;
        }
        return Some(Source::Path(PathBuf::from(dir)));
    }
    if let Some(dir) = local_path(source) {
        return Some(Source::Path(dir));
    }
    let rest = source.strip_prefix("github:")?;
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    let owner = segments.next()?;
    let repo = segments.next()?;
    let path_ref: Vec<&str> = segments.collect();
    let path_ref = if path_ref.is_empty() {
        None
    } else {
        Some(path_ref.join("/"))
    };
    let mut git_ref = path_ref;
    if let Some(query) = query {
        let mut pinned = false;
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if key != "rev" && key != "ref" {
                continue;
            }
            // The query is percent-encoded by the caller that built the ref,
            // so `feature%2Fx` must become `feature/x` before git sees it.
            let value = percent_decode(value)?;
            // An empty revision is a broken pin, not a request for `main`.
            if value.is_empty() {
                return None;
            }
            git_ref = Some(value);
            pinned = true;
        }
        if !pinned {
            return None;
        }
    }
    Some(Source::Git {
        url: format!("https://github.com/{owner}/{repo}.git"),
        git_ref,
    })
}

/// Percent-decode a flake query value. Nix flake refs use percent encoding,
/// not `application/x-www-form-urlencoded`, so `+` stays a plus. `None` is a
/// broken escape, which the caller treats as a broken pin. Pure, for tests.
fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        let high = hex_value(*bytes.get(index + 1)?)?;
        let low = hex_value(*bytes.get(index + 2)?)?;
        out.push(high * 16 + low);
        index += 3;
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A flake ref that names a directory rather than a repository: `nix run`
/// accepts `.`, `./checkout` and `/abs/checkout`, so the install must too. A
/// query has no meaning on a path, so one is refused rather than folded into
/// the directory name.
fn local_path(source: &str) -> Option<PathBuf> {
    let is_local = source == "."
        || source == ".."
        || source.starts_with("./")
        || source.starts_with("../")
        || source.starts_with('/');
    if !is_local || source.contains('?') {
        return None;
    }
    Some(PathBuf::from(source))
}

/// The repository settings the install reads. Kept apart from the process
/// environment so each precedence rule is testable without mutating it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RepoEnv {
    pub(crate) flake: Option<String>,
    pub(crate) config_repo: Option<String>,
    pub(crate) config_ref: Option<String>,
    pub(crate) config_dir: Option<String>,
    pub(crate) repo_url: Option<String>,
    pub(crate) repo_ref: Option<String>,
}

impl RepoEnv {
    pub(crate) fn from_process() -> Self {
        RepoEnv {
            flake: env_value("ANIX_FLAKE"),
            config_repo: env_value("ANIX_CONFIG_REPO"),
            config_ref: env_value("ANIX_CONFIG_REF"),
            config_dir: env_value("ANIX_CONFIG_DIR"),
            repo_url: env_value("ANIX_REPO_URL"),
            repo_ref: env_value("ANIX_REPO_REF"),
        }
    }
}

/// A trimmed, non-empty environment value, or None.
fn env_value(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The checkout to install from. ANIX_CONFIG_REPO and ANIX_CONFIG_REF are the
/// primary settings; ANIX_FLAKE is a deprecated override and ANIX_REPO_URL and
/// ANIX_REPO_REF keep overriding its URL and ref. Nothing supplies a default
/// repository: a command that must clone without one fails with
/// MissingConfigRepo.
fn repo_target() -> Result<Source> {
    repo_target_from(RepoEnv::from_process())
}

fn repo_target_from(settings: RepoEnv) -> Result<Source> {
    if let Some(repo) = settings.config_repo.as_deref() {
        let source = config_source(repo, settings.config_ref.as_deref()).ok_or_else(|| {
            anyhow::anyhow!(
                "ANIX_CONFIG_REPO={repo} is neither a git URL, a github: flake ref, \
                 nor a local checkout (., ./dir, /abs/dir, path:<checkout>)"
            )
        })?;
        return Ok(apply_repo_overrides(
            source,
            settings.repo_url.as_deref(),
            settings.repo_ref.as_deref(),
        ));
    }
    if let Some(config_ref) = settings.config_ref.as_deref() {
        bail!(
            "ANIX_CONFIG_REF={config_ref} needs ANIX_CONFIG_REPO; the ref names a commit \
             in that repository"
        );
    }
    if let Some(flake) = settings.flake.as_deref() {
        return match flake_source(flake) {
            Some(source) => Ok(apply_repo_overrides(
                source,
                settings.repo_url.as_deref(),
                settings.repo_ref.as_deref(),
            )),
            None => bail!(
                "ANIX_FLAKE={flake} is neither github:owner/repo[/ref], a local checkout \
                 (., ./dir, /abs/dir), nor path:<checkout>; \
                 pin with ANIX_FLAKE=github:owner/repo/<ref> or ANIX_REPO_REF=<ref>"
            ),
        };
    }
    // ANIX_REPO_URL alone is an explicit repository, not a default.
    if let Some(url) = settings.repo_url {
        return Ok(Source::Git {
            url,
            git_ref: settings.repo_ref,
        });
    }
    Err(MissingConfigRepo.into())
}

/// A config repository setting as a clone source. A flake ref keeps its own
/// parsing; a git URL is cloned as it stands; `git_ref` overrides either.
fn config_source(repo: &str, git_ref: Option<&str>) -> Option<Source> {
    let is_flake = repo.starts_with("github:")
        || repo.starts_with("path:")
        || local_path(repo).is_some();
    let source = if is_flake {
        flake_source(repo)?
    } else if repo.contains("://") || repo.starts_with("git@") || repo.ends_with(".git") {
        Source::Git {
            url: repo.to_string(),
            git_ref: None,
        }
    } else {
        return None;
    };
    Some(match source {
        Source::Git { url, git_ref: embedded } => Source::Git {
            url,
            git_ref: git_ref.map(str::to_string).or(embedded),
        },
        source @ Source::Path(_) => source,
    })
}

/// Apply the legacy ANIX_REPO_URL and ANIX_REPO_REF overrides to a source.
fn apply_repo_overrides(source: Source, url: Option<&str>, git_ref: Option<&str>) -> Source {
    match source {
        Source::Git {
            url: source_url,
            git_ref: source_ref,
        } => Source::Git {
            url: url.map(str::to_string).unwrap_or(source_url),
            git_ref: git_ref.map(str::to_string).or(source_ref),
        },
        source @ Source::Path(_) => source,
    }
}

/// The dry-run line for a clone, naming the revision it would detach at.
fn clone_note(url: &str, target: &Path, git_ref: Option<&str>) -> String {
    match git_ref {
        Some(git_ref) => format!(
            "clone {url} to {} and check out {git_ref}",
            target.display()
        ),
        None => format!("clone {url} to {}", target.display()),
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

/// A clone target beside `target`, unique to this process so a previous run
/// or a user's manual clone is never overwritten.
fn clone_temp_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("anix");
    target.with_file_name(format!("{name}.clone.{}", std::process::id()))
}

/// Clone beside a tree that already holds only `local/`, then move the clone
/// in without replacing that copy. `git clone` refuses a non-empty target.
fn clone_keeping_local(ui: &Ui, url: &str, git_ref: Option<&str>, target: &Path) -> Result<()> {
    let temp = clone_temp_path(target);
    if temp.exists() {
        bail!("{} already exists; move it aside and rerun", temp.display());
    }
    clone(ui, url, git_ref, &temp)?;
    for entry in fs::read_dir(&temp)? {
        let entry = entry?;
        let dest = target.join(entry.file_name());
        if dest.exists() {
            let _ = fs::remove_dir_all(&temp);
            bail!(
                "{} already exists in {}; move it aside and rerun",
                entry.file_name().to_string_lossy(),
                target.display()
            );
        }
        fs::rename(entry.path(), &dest)?;
    }
    fs::remove_dir_all(&temp)?;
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
/// a commit on one resolves without a fetch; a pull-request ref (`pull/12/head`)
/// does not exist as a local ref at all, so fetch it and check out the fetched
/// object. A failure stops the install: an empty clone is not a usable checkout.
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
        // The fetched object is named only by FETCH_HEAD; repeating the ref
        // name would fail the same way the first try did.
        let retry = git(
            ui,
            &["-C", dest.as_str(), "checkout", "--detach", "FETCH_HEAD"],
        )?;
        if !retry.success() {
            bail!(
                "fetched {git_ref} but could not check out FETCH_HEAD: {} (before the fetch: {})",
                git_message(&retry),
                git_message(&first)
            );
        }
    }
    ui.info(&format!("checked out {git_ref}"));
    Ok(())
}

/// What git said, so the error does not hide it. A captured command may put its
/// complaint on stdout, and a command that succeeded says nothing: both must
/// read as themselves, not as an exit status.
fn git_message(output: &proc::Output) -> String {
    let stderr = output.stderr.trim();
    let stdout = output.stdout.trim();
    let text = if !stderr.is_empty() { stderr } else { stdout };
    if !text.is_empty() {
        return text.to_string();
    }
    match output.status.code() {
        Some(0) => "git succeeded without a message".to_string(),
        Some(code) => format!("git exited with status {code}"),
        None => "git was killed by a signal".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::Mode;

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
    fn a_partial_clone_is_only_recloned_without_a_head() {
        // An interrupted clone (only `.git`, no HEAD) is removed and cloned
        // again; a cleaned worktree that still holds commits is never removed.
        assert!(partial_is_broken(true, false));
        assert!(!partial_is_broken(true, true));
        assert!(!partial_is_broken(false, false));

        let broken = partial_is_broken(true, false);
        assert_eq!(
            plan(true, false, true, broken, false, true, None, false),
            Plan::Reclone
        );
        assert_eq!(
            plan(true, false, true, broken, false, true, None, true),
            Plan::WouldReclone
        );
        // Without git, a dry run only prints `WouldReclone`: no deletion is
        // planned into action, so the unknown HEAD is left as broken.
        assert_eq!(
            plan(true, false, true, true, false, false, None, true),
            Plan::WouldReclone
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
    fn a_requested_pin_is_never_skipped() {
        // The table still reports why the tree cannot move; the callers turn
        // either skip into a fatal error when a ref was requested.
        assert_eq!(
            plan(true, true, true, false, true, true, Some("3d1e749"), false),
            Plan::SkipDirty
        );
        assert_eq!(
            plan(true, true, true, false, false, false, Some("3d1e749"), false),
            Plan::SkipNoGit
        );
        assert_eq!(
            plan(true, true, false, false, false, true, Some("3d1e749"), false),
            Plan::SkipNoGit
        );

        let dirty = pin_error(true, true, true, "3d1e749").to_string();
        assert!(dirty.contains("commit or stash"), "{dirty}");
        assert!(dirty.contains("3d1e749"), "{dirty}");

        let no_git = pin_error(true, false, false, "3d1e749").to_string();
        assert!(no_git.contains("needs git on PATH"), "{no_git}");
        assert!(no_git.contains("nix shell nixpkgs#git"), "{no_git}");

        let not_git = pin_error(false, true, false, "3d1e749").to_string();
        assert!(not_git.contains("not a git checkout"), "{not_git}");
    }

    /// The github source every case below resolves to.
    fn github(url: &str, git_ref: Option<&str>) -> Source {
        Source::Git {
            url: url.to_string(),
            git_ref: git_ref.map(str::to_string),
        }
    }

    #[test]
    fn an_adopted_checkout_follows_the_same_table() {
        // `adopt` only ever sees an existing checkout; the same table decides.
        assert_eq!(
            plan(true, true, true, false, false, true, None, false),
            Plan::Pull
        );
        assert_eq!(
            plan(true, true, true, false, true, true, None, false),
            Plan::SkipDirty
        );
        assert_eq!(
            plan(true, true, false, false, false, true, Some("4d3efb4"), false),
            Plan::SkipNoGit
        );
        assert_eq!(
            plan(true, true, true, false, false, true, Some("4d3efb4"), true),
            Plan::WouldCheckout
        );
    }

    #[test]
    fn the_github_flake_names_the_clone_and_the_ref() {
        let url = "https://github.com/win0na/anix.git";
        assert_eq!(flake_source("github:win0na/anix"), Some(github(url, None)));
        // The fragment names the flake output, not the revision.
        assert_eq!(
            flake_source("github:win0na/anix/832d3ef#anix"),
            Some(github(url, Some("832d3ef")))
        );
        assert_eq!(
            flake_source("github:win0na/anix/main"),
            Some(github(url, Some("main")))
        );
        // Every segment is the ref, not just the first one.
        assert_eq!(
            flake_source("github:win0na/anix/pull/12/head#anix"),
            Some(github(url, Some("pull/12/head")))
        );
        assert_eq!(
            flake_source("github:win0na/anix/feature/x"),
            Some(github(url, Some("feature/x")))
        );
    }

    #[test]
    fn a_query_pins_by_commit_or_branch() {
        let url = "https://github.com/win0na/anix.git";
        assert_eq!(
            flake_source("github:win0na/anix?rev=832d3ef"),
            Some(github(url, Some("832d3ef")))
        );
        assert_eq!(
            flake_source("github:win0na/anix?ref=main"),
            Some(github(url, Some("main")))
        );
        assert_eq!(
            flake_source("github:win0na/anix?rev=832d3ef#anix"),
            Some(github(url, Some("832d3ef")))
        );
        // A query ref wins over the path.
        assert_eq!(
            flake_source("github:win0na/anix/main?rev=832d3ef"),
            Some(github(url, Some("832d3ef")))
        );
    }

    #[test]
    fn a_local_flake_ref_is_a_checkout() {
        // `nix run` accepts these, so the install must not refuse them.
        assert_eq!(flake_source("."), Some(Source::Path(PathBuf::from("."))));
        assert_eq!(
            flake_source(".#anix"),
            Some(Source::Path(PathBuf::from(".")))
        );
        assert_eq!(
            flake_source("./checkout#anix"),
            Some(Source::Path(PathBuf::from("./checkout")))
        );
        assert_eq!(
            flake_source("../checkout#anix"),
            Some(Source::Path(PathBuf::from("../checkout")))
        );
        assert_eq!(
            flake_source("/abs/checkout#anix"),
            Some(Source::Path(PathBuf::from("/abs/checkout")))
        );
        // A query names no revision on a directory, so it is still refused,
        // and an unknown host is not a local path either.
        assert_eq!(flake_source("./checkout?rev=832d3ef"), None);
        assert_eq!(flake_source("gitlab:owner/repo"), None);
    }

    #[test]
    fn a_flake_source_that_is_not_github_or_a_path_is_refused() {
        // A path flake is a checkout, not a clone, and the fragment is dropped.
        assert_eq!(
            flake_source("path:/x#anix"),
            Some(Source::Path(PathBuf::from("/x")))
        );
        assert_eq!(
            flake_source("path:/x/y"),
            Some(Source::Path(PathBuf::from("/x/y")))
        );
        // No repo, an unknown query, an empty rev, or another host: the caller
        // must bail instead of silently installing main.
        assert_eq!(flake_source("github:owner"), None);
        assert_eq!(flake_source("github:owner/repo?dir=x"), None);
        assert_eq!(flake_source("github:owner/repo?rev="), None);
        assert_eq!(flake_source("https://github.com/owner/repo"), None);
        assert_eq!(flake_source("gitlab:owner/repo"), None);
        assert_eq!(flake_source("path:"), None);
    }

    #[test]
    fn a_clone_note_names_the_revision_to_check_out() {
        let target = Path::new("/home/x/.config/anix-config");
        assert_eq!(
            clone_note("https://github.com/win0na/anix.git", target, Some("3d1e749")),
            "clone https://github.com/win0na/anix.git to /home/x/.config/anix-config and check out 3d1e749"
        );
        assert_eq!(
            clone_note("https://github.com/win0na/anix.git", target, None),
            "clone https://github.com/win0na/anix.git to /home/x/.config/anix-config"
        );
    }

    #[test]
    fn a_windows_mount_is_only_on_wsl() {
        for (wsl, path, expected) in [
            (true, "/mnt/c/x", true),
            (true, "/mnt", true),
            (true, "/mnt/d", true),
            // WSL's own tmpfs mounts follow the flake's wsl|wslg rule.
            (true, "/mnt/wsl/x", false),
            (true, "/mnt/wsl", false),
            (true, "/mnt/wslg", false),
            (true, "/mnt/wslg/runtime-dir", false),
            (true, "/mnt/wslx", true),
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
    fn query_values_are_percent_decoded() {
        assert_eq!(percent_decode("832d3ef").as_deref(), Some("832d3ef"));
        assert_eq!(percent_decode("feature%2Fx").as_deref(), Some("feature/x"));
        assert_eq!(percent_decode("a%20b").as_deref(), Some("a b"));
        // Percent encoding, not form encoding: a plus is a plus.
        assert_eq!(percent_decode("a+b").as_deref(), Some("a+b"));
        // A broken escape is a broken pin, not a literal percent.
        assert_eq!(percent_decode("%zz"), None);
        assert_eq!(percent_decode("%2"), None);
        assert_eq!(percent_decode("%"), None);
        assert_eq!(percent_decode("%FF"), None);

        let url = "https://github.com/win0na/anix.git";
        assert_eq!(
            flake_source("github:win0na/anix?ref=feature%2Fx"),
            Some(github(url, Some("feature/x")))
        );
        assert_eq!(
            flake_source("github:win0na/anix?rev=832d3ef%2Fsub"),
            Some(github(url, Some("832d3ef/sub")))
        );
        assert_eq!(flake_source("github:win0na/anix?rev=%zz"), None);
    }

    #[test]
    fn a_checkout_needs_the_flake_and_one_marker() {
        let dir = std::env::temp_dir().join(format!("anix-checkout-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("crates/anix")).unwrap();
        assert!(!looks_like_checkout(&dir));
        fs::write(dir.join("flake.nix"), "").unwrap();
        assert!(looks_like_checkout(&dir));
        fs::remove_dir_all(&dir).unwrap();

        // The config repository marker is transitional: a checkout without the
        // CLI crate is still a checkout when it holds the host inventory.
        let config = std::env::temp_dir().join(format!("anix-config-checkout-{}", std::process::id()));
        let _ = fs::remove_dir_all(&config);
        fs::create_dir_all(config.join("hosts")).unwrap();
        fs::write(config.join("hosts/inventory.toml"), "").unwrap();
        assert!(!looks_like_checkout(&config));
        fs::write(config.join("flake.nix"), "").unwrap();
        assert!(looks_like_checkout(&config));
        fs::remove_dir_all(&config).unwrap();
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

    #[test]
    fn a_copied_local_directory_is_a_clone_target() {
        let dir = std::env::temp_dir().join(format!("anix-local-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("local")).unwrap();
        assert!(only_local(&dir));
        fs::write(dir.join(".DS_Store"), "").unwrap();
        assert!(only_local(&dir));
        fs::write(dir.join("sops-bootstrap.json"), "").unwrap();
        assert!(only_local(&dir));
        fs::write(dir.join("flake.nix"), "").unwrap();
        assert!(!only_local(&dir));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_clone_temp_path_is_process_unique() {
        let target = Path::new("/Users/w/.config/anix-config");
        assert_eq!(
            clone_temp_path(target),
            PathBuf::from(format!("/Users/w/.config/anix-config.clone.{}", std::process::id()))
        );
    }

    #[test]
    fn a_path_whose_history_cannot_be_read_is_not_a_verdict() {
        // The probe distinguishes "no HEAD" from "cannot tell"; only the
        // former may be deleted.
        if !nix::on_path("git") {
            return;
        }
        let dir = std::env::temp_dir().join(format!("anix-norepo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ui = Ui::new(false, false);
        assert_eq!(head_state(&ui, &dir), None);
        // A missing path is equally unreadable.
        assert_eq!(head_state(&ui, &dir.join("missing")), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn head_state_separates_an_empty_repo_from_a_commit() {
        if proc::run("git", &["--version"], Mode::Capture).is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("anix-head-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(run_git(None, &["init", &dir.display().to_string()]));
        let ui = Ui::new(false, false);
        // A fresh repository has no HEAD commit: the interrupted-clone case.
        assert_eq!(head_state(&ui, &dir), Some(false));
        fs::write(dir.join("file"), "").unwrap();
        assert!(run_git(Some(&dir), &["add", "."]));
        assert!(run_git(
            Some(&dir),
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-m",
                "one",
            ]
        ));
        // A cleaned worktree that still holds its commit is kept, not removed.
        assert_eq!(head_state(&ui, &dir), Some(true));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Run git in `dir` (the cwd when None) and report whether it succeeded.
    fn run_git(dir: Option<&Path>, args: &[&str]) -> bool {
        let mut all: Vec<String> = Vec::new();
        if let Some(dir) = dir {
            all.push("-C".to_string());
            all.push(dir.display().to_string());
        }
        all.extend(args.iter().map(|arg| arg.to_string()));
        let refs: Vec<&str> = all.iter().map(String::as_str).collect();
        proc::run("git", &refs, Mode::Capture)
            .map(|output| output.success())
            .unwrap_or(false)
    }

    #[test]
    fn a_pull_request_ref_is_checked_out_from_fetch_head() {
        // The CI ref is served as `refs/pull/12/head`, not a branch: a clone
        // does not have it, so only the fetch can supply the object.
        if proc::run("git", &["--version"], Mode::Capture).is_err() {
            return;
        }
        let base = std::env::temp_dir().join(format!("anix-pullref-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let origin = base.join("origin.git");
        let work = base.join("work");
        let clone = base.join("clone");
        let path = |path: &Path| path.display().to_string();
        assert!(run_git(None, &["init", "--bare", &path(&origin)]));
        assert!(run_git(None, &["init", &path(&work)]));
        fs::write(work.join("flake.nix"), "").unwrap();
        assert!(run_git(Some(&work), &["add", "."]));
        assert!(run_git(
            Some(&work),
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=test",
                "commit",
                "-m",
                "one",
            ]
        ));
        assert!(run_git(
            Some(&work),
            &["push", &path(&origin), "HEAD:refs/heads/main"]
        ));
        assert!(run_git(
            Some(&work),
            &["push", &path(&origin), "HEAD:refs/pull/12/head"]
        ));
        assert!(run_git(
            Some(&origin),
            &["symbolic-ref", "HEAD", "refs/heads/main"]
        ));
        assert!(run_git(None, &["clone", &path(&origin), &path(&clone)]));
        assert!(
            !run_git(
                Some(&clone),
                &["rev-parse", "--verify", "refs/pull/12/head"]
            ),
            "the clone must not already hold the pull ref"
        );

        let ui = Ui::new(false, false);
        checkout_at(&ui, &clone, "pull/12/head").expect("the fetched ref must be checked out");
        assert_eq!(
            proc::run(
                "git",
                &["-C", &path(&clone), "rev-parse", "--abbrev-ref", "HEAD"],
                Mode::Capture
            )
            .unwrap()
            .stdout
            .trim(),
            "HEAD"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn the_managed_path_prefers_an_explicit_config_dir() {
        let home = Path::new("/home/x");
        assert_eq!(
            managed_path(Some(home), None),
            Some(PathBuf::from("/home/x/.config/anix-config"))
        );
        // --config-dir and ANIX_CONFIG_DIR set the same explicit value, which
        // wins over the home default.
        assert_eq!(
            managed_path(Some(home), Some(Path::new("/srv/config"))),
            Some(PathBuf::from("/srv/config"))
        );
        // An empty value is unset, not a directory.
        assert_eq!(
            managed_path(Some(home), Some(Path::new(""))),
            Some(PathBuf::from("/home/x/.config/anix-config"))
        );
        assert_eq!(managed_path(None, None), None);
    }

    #[test]
    fn remote_config_paths_derive_from_one_base() {
        assert_eq!(remote_config_dir(), "$HOME/.config/anix-config");
        assert_eq!(
            remote_config_beside(".new"),
            "$HOME/.config/anix-config.new"
        );
        assert_eq!(
            remote_config_beside(".stage.$$"),
            "$HOME/.config/anix-config.stage.$$"
        );
        assert_eq!(
            remote_config_beside(".bak.20260101000000.42"),
            "$HOME/.config/anix-config.bak.20260101000000.42"
        );
        assert_eq!(
            remote_config_flake("anix"),
            "path:$HOME/.config/anix-config#anix"
        );
    }

    #[test]
    fn the_config_dir_flag_is_global() {
        use clap::Parser as _;
        let cli = crate::cli::Cli::try_parse_from(["anix", "--config-dir", "/srv/config", "doctor"])
            .expect("the flag parses before the subcommand");
        assert_eq!(cli.config_dir, Some(PathBuf::from("/srv/config")));
        // Global means it is accepted after the subcommand too.
        let cli = crate::cli::Cli::try_parse_from(["anix", "doctor", "--config-dir", "/srv/config"])
            .expect("the flag parses after the subcommand");
        assert_eq!(cli.config_dir, Some(PathBuf::from("/srv/config")));
    }

    #[test]
    fn the_config_repo_names_the_clone_and_the_ref() {
        let settings = RepoEnv {
            config_repo: Some("github:win0na/anix-config".to_string()),
            config_ref: Some("rewrite/ios-first".to_string()),
            ..RepoEnv::default()
        };
        assert_eq!(
            repo_target_from(settings).unwrap(),
            github(
                "https://github.com/win0na/anix-config.git",
                Some("rewrite/ios-first")
            )
        );

        // A plain git URL is cloned as it stands.
        let settings = RepoEnv {
            config_repo: Some("https://git.example/anix-config.git".to_string()),
            config_ref: Some("v1".to_string()),
            ..RepoEnv::default()
        };
        assert_eq!(
            repo_target_from(settings).unwrap(),
            Source::Git {
                url: "https://git.example/anix-config.git".to_string(),
                git_ref: Some("v1".to_string()),
            }
        );

        // A local checkout needs no clone.
        let settings = RepoEnv {
            config_repo: Some("/srv/anix-config".to_string()),
            ..RepoEnv::default()
        };
        assert_eq!(
            repo_target_from(settings).unwrap(),
            Source::Path(PathBuf::from("/srv/anix-config"))
        );
    }

    #[test]
    fn no_config_repo_has_no_default_url() {
        let error = repo_target_from(RepoEnv::default()).unwrap_err();
        assert!(error.is::<MissingConfigRepo>(), "{error:#}");
        let message = error.to_string();
        for needle in ["--config-repo", "ANIX_CONFIG_REPO", "ANIX_ROOT", "--config-dir"] {
            assert!(message.contains(needle), "{message}");
        }

        // A ref alone names no repository.
        let error = repo_target_from(RepoEnv {
            config_ref: Some("main".to_string()),
            ..RepoEnv::default()
        })
        .unwrap_err();
        assert!(error.to_string().contains("ANIX_CONFIG_REF"), "{error:#}");

        // The legacy ref alone is not a repository either.
        let error = repo_target_from(RepoEnv {
            repo_ref: Some("main".to_string()),
            ..RepoEnv::default()
        })
        .unwrap_err();
        assert!(error.is::<MissingConfigRepo>(), "{error:#}");
    }

    #[test]
    fn the_config_repo_wins_over_the_deprecated_flake() {
        let settings = RepoEnv {
            flake: Some("github:old/anix".to_string()),
            config_repo: Some("github:new/anix-config".to_string()),
            ..RepoEnv::default()
        };
        assert_eq!(
            repo_target_from(settings).unwrap(),
            github("https://github.com/new/anix-config.git", None)
        );
    }

    #[test]
    fn the_deprecated_flake_is_still_honored() {
        let settings = RepoEnv {
            flake: Some("github:win0na/anix/main".to_string()),
            ..RepoEnv::default()
        };
        assert_eq!(
            repo_target_from(settings).unwrap(),
            github("https://github.com/win0na/anix.git", Some("main"))
        );

        // A flake that names no repository is still an error: installing the
        // branch instead would run a revision the pin did not test.
        let settings = RepoEnv {
            flake: Some("gitlab:owner/repo".to_string()),
            ..RepoEnv::default()
        };
        assert!(repo_target_from(settings).is_err());
    }
}
