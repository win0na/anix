use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::config::{self, Config};
use crate::install;
use crate::interop;
use crate::nix::{self, Nix};
use crate::proc::{self, Mode};
use crate::secrets::{self, Secrets};
use crate::ui::{quote, Ran, Ui};

/// Fixed target; the image and distro are constants, not flags.
pub const DISTRO: &str = "NixOS";
const IMAGE_URL: &str =
    "https://github.com/nix-community/NixOS-WSL/releases/download/2605.7.2/nixos.wsl";
const IMAGE_SHA: &str = "e7180ad555fdcb8e1e057e2ef056de467603a5e502ff8531053738371be3f6b9";

/// The image to import. `install.ps1` defaults to the same pin; the PS1 lane
/// exports `ANIX_IMAGE_URL`/`ANIX_IMAGE_SHA` for the inner `-Migrate` command
/// so the script and this crate cannot drift apart. A blank value falls back
/// to the constant.
fn resolve_image(env_url: Option<&str>, env_sha: Option<&str>) -> (String, String) {
    let url = env_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(IMAGE_URL);
    let sha = env_sha
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(IMAGE_SHA);
    (url.to_string(), sha.to_string())
}

fn resolved_image() -> (String, String) {
    let url = env::var("ANIX_IMAGE_URL").ok();
    let sha = env::var("ANIX_IMAGE_SHA").ok();
    resolve_image(url.as_deref(), sha.as_deref())
}

pub fn image_url() -> String {
    resolved_image().0
}

pub fn image_sha() -> String {
    resolved_image().1
}

/// Which path this run takes: keep a copy of Ubuntu, or import beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Migrate,
    Fresh,
}

pub fn run_with(ui: &Ui, mode: Flow, no_mac: bool, root: &Path) -> Result<u8> {
    if uid() == 0 {
        ui.fail("run as your user, not root");
        return Ok(1);
    }
    if Path::new("/etc/NIXOS").exists() {
        ui.fail("already inside NixOS; run anix install instead");
        return Ok(1);
    }
    if !crate::probe::is_wsl() {
        ui.fail("run anix install inside Ubuntu WSL2");
        return Ok(1);
    }
    let source = match source_distro() {
        Ok(name) => name,
        Err(error) => {
            if env::var("WSL_DISTRO_NAME")
                .map(|name| name.trim().is_empty())
                .unwrap_or(true)
            {
                ui.fail(
                    "WSL_DISTRO_NAME is not set; run this inside the source distro, for example: WSL_DISTRO_NAME=Ubuntu anix install",
                );
            } else {
                ui.fail(&error.to_string());
            }
            return Ok(1);
        }
    };
    if !ui.dry_run {
        let code = interop::check(ui)?;
        if code != 0 {
            return Ok(code);
        }
    }
    if ui.dry_run {
        // The plan must print even where interop is broken; the tools are only
        // needed by the real run.
        ui.note("would check the Windows tools");
    } else {
        ensure_windows_tools(ui)?;
    }
    nix::require(ui)?;

    let loaded = config::load_from(root);
    if requires_config(ui.dry_run, loaded.path.is_some()) {
        bail!(
            "{} is missing; create it with anix and amac before migrating",
            root.join(config::CONFIG_RELATIVE).display()
        );
    }
    if let Some(error) = &loaded.error {
        bail!("local/anix.toml: {error}");
    }
    let cfg = loaded.config.clone();
    cfg.validate()?;
    validate_login(&cfg.anix)?;
    if cfg.anix != config::current_user() {
        bail!(
            "run as {}, not {}; keys and secrets belong to that account",
            cfg.anix,
            config::current_user()
        );
    }

    let nix = Nix::new(ui, root, "anix");
    let secrets = Secrets::new(&nix);

    if !ui.dry_run {
        let mut without_secrets = false;
        if !secrets_material(&secrets) {
            install::prepare(ui, &secrets)?;
            if !secrets_material(&secrets) {
                if unattended_without_secrets(
                    ui.assume_yes,
                    secrets
                        .file()
                        .metadata()
                        .map(|m| m.len() > 0)
                        .unwrap_or(false),
                ) {
                    // The unattended fresh path has no key to enter. The
                    // NixOS install continues in needs_login, so the migration
                    // must not stop here either.
                    without_secrets = true;
                    ui.warn(
                        "secrets are missing; the migrated host starts both nodes in needs_login",
                    );
                    ui.hint("run `anix tailscale key` after the first switch to store the key");
                } else {
                    bail!("keys or secrets are still missing after the prepare step");
                }
            }
        }
        if !without_secrets {
            let file = secrets.file();
            // check_keys decrypts through `nix shell`, so the precheck does not
            // depend on sops being on PATH.
            if let Err(error) = secrets.check_keys() {
                if let Some(message) = decryption_message(&error, &file) {
                    bail!("{message}");
                }
                return Err(error);
            }
        }
    }

    ui.step("plan");
    ui.detail(&format!("distro: {DISTRO}"));
    ui.detail(&format!("anix user: {}", cfg.anix));
    ui.detail(&format!("mac host: {}", cfg.mac_host));
    ui.detail(&format!("project root: {}", cfg.projects_dir));
    if ui.dry_run {
        ui.note(
            "keys and secrets are not checked in a dry run; run without --dry-run to prepare them",
        );
        if mode == Flow::Migrate {
            ui.note(
                "would export Ubuntu, import the image, transfer the checkout, and run anix install",
            );
        } else {
            ui.note("would import the image, transfer the checkout and keys, and run anix install");
        }
        return Ok(0);
    }

    if mode == Flow::Migrate {
        let backup = export_ubuntu(ui, &nix, &secrets)?;
        ui.info(&format!("backup: {}", backup.display()));
    } else {
        ui.hint("no Ubuntu export; rerun anix install --migrate if you need a backup first");
    }

    ui.step("preparing Windows");
    match distro_state(ui) {
        DistroState::Owned => {
            // The anix disk is already registered; re-provisioning it would
            // fail (the PS1 refuses to import over it), and its state is the
            // one an earlier run left. Go on to the user and first-switch
            // steps so an interactive rerun finishes.
            ui.detail(&format!(
                "{DISTRO} is already the anix disk; skipping the import and keeping its state"
            ));
        }
        DistroState::Absent => {
            let destination = windows_destination(ui)?;
            if !crate::windows::import_image(
                ui,
                root,
                DISTRO,
                &destination,
                &image_url(),
                &image_sha(),
            )? {
                bail!("the Windows import failed; read the install.ps1 output above");
            }
            match distro_state(ui) {
                DistroState::Owned => ui.ok(&format!("{DISTRO} exists")),
                DistroState::Absent => {
                    bail!("{DISTRO} was not created; read the install.ps1 output above")
                }
                DistroState::Foreign => bail!(
                    "{DISTRO} was registered somewhere other than {destination}; refusing to use it"
                ),
                DistroState::Unknown => bail!(
                    "could not verify {DISTRO} after the import; check `wsl --list` and the Lxss BasePath, then rerun"
                ),
            }
        }
        DistroState::Foreign => bail!(
            "a {DISTRO} distro exists but is not the anix disk; run `wsl --unregister {DISTRO}`, then rerun"
        ),
        DistroState::Unknown => bail!(
            "could not verify the existing {DISTRO} distro; enable Windows interop and rerun, or check `wsl --list` and the Lxss BasePath"
        ),
    }

    if !user_exists(ui, &cfg.anix)? {
        first_switch(ui, root)?;
    }

    transfer_checkout(ui, root, &cfg.anix)?;
    transfer_keys(ui, &cfg.anix)?;
    if mode == Flow::Migrate {
        transfer_projects(ui, &cfg)?;
    } else {
        ui.hint("projects were not copied; add them to the new distro yourself");
    }
    start_install(ui, &cfg, no_mac)?;

    ui.step("done");
    ui.summary("installed NixOS");
    ui.info(&format!(
        "the anix install is running in tmux as {}",
        cfg.anix
    ));
    ui.hint(&format!(
        "attach with: wsl -d {DISTRO} -u {} --exec /run/current-system/sw/bin/tmux attach -t anix-install",
        cfg.anix
    ));
    ui.hint(&format!(
        "{source} is kept. Unregistering it deletes everything inside it, including"
    ));
    ui.hint("the projects above; copy them into NixOS before you run:");
    ui.hint(&format!("  wsl.exe --unregister {source}"));
    Ok(0)
}

fn uid() -> u32 {
    proc::probe("id", &["-u"])
        .and_then(|value| value.parse().ok())
        .unwrap_or(1)
}

fn secrets_material(secrets: &Secrets) -> bool {
    let key = secrets::personal_key()
        .map(|path| path.metadata().map(|m| m.len() > 0).unwrap_or(false))
        .unwrap_or(false);
    let builder = secrets::builder_key()
        .map(|path| path.metadata().map(|m| m.len() > 0).unwrap_or(false))
        .unwrap_or(false);
    key && builder
        && secrets
            .file()
            .metadata()
            .map(|m| m.len() > 0)
            .unwrap_or(false)
}

/// An unattended first run may deliberately leave the secrets file absent
/// (no Tailscale key could be entered). Only that shape may continue; a
/// missing personal or builder key is still a hard failure.
fn unattended_without_secrets(assume_yes: bool, file_has_content: bool) -> bool {
    assume_yes && !file_has_content
}

/// Retitle a `Secrets::check_keys` decryption failure. That precheck bails with
/// the sops stderr attached; keep the stderr but name the probable cause. Any
/// other error returns `None` so the caller can re-raise it untouched.
fn decryption_message(error: &anyhow::Error, file: &Path) -> Option<String> {
    let text = error.to_string();
    let reason = text
        .strip_prefix("cannot decrypt ")?
        .strip_prefix(&file.display().to_string())?;
    if !reason.is_empty() && !reason.starts_with(':') {
        return None;
    }
    Some(format!(
        "cannot decrypt {} with the personal age key{}",
        file.display(),
        reason
    ))
}

pub(crate) fn ensure_windows_tools(ui: &Ui) -> Result<()> {
    if nix::on_path("wsl.exe") && nix::on_path("powershell.exe") {
        return Ok(());
    }
    // `interop::powershell` already searches every mounted drive, so reuse its
    // result instead of hard-coding `/mnt/c`: a Windows install on another
    // drive (D:) is just as valid. Its `System32` sibling also holds
    // `wsl.exe` and `cmd.exe` (for winget).
    let mut extra: Vec<PathBuf> = Vec::new();
    if let Some(found) = interop::powershell() {
        let powershell = PathBuf::from(found);
        if let Some(dir) = powershell.parent() {
            extra.push(dir.to_path_buf());
        }
        if let Some(system32) = system32_dir(&powershell) {
            extra.push(system32);
        }
    }
    if !extra.is_empty() {
        let path = env::var_os("PATH").unwrap_or_default();
        let mut paths = env::split_paths(&path).collect::<Vec<_>>();
        paths.extend(extra);
        env::set_var("PATH", env::join_paths(paths)?);
    }
    if !nix::on_path("wsl.exe") || !nix::on_path("powershell.exe") {
        ui.fail("wsl.exe and powershell.exe are not reachable from WSL");
        bail!("windows tools missing")
    }
    Ok(())
}

/// `.../Windows/System32/WindowsPowerShell/v1.0/powershell.exe` -> the
/// `System32` that also holds `wsl.exe` and `cmd.exe`.
fn system32_dir(powershell: &Path) -> Option<PathBuf> {
    powershell
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("System32"))
        })
        .map(Path::to_path_buf)
}

pub(crate) fn powershell(ui: &Ui, script: &str) -> Result<String> {
    let output = ui.capture("powershell.exe", &["-NoProfile", "-Command", script])?;
    if !output.success() {
        bail!("powershell failed: {}", output.stderr.trim());
    }
    Ok(output.stdout.replace("\r", "").trim().to_string())
}

/// The Windows path for a Linux path, for a Windows process to open.
///
/// `wslpath` ships with Ubuntu's WSL image but not NixOS-WSL. Fall back to the
/// Plan 9 share Windows exposes for a running distro, which preserves file
/// bytes and permissions.
pub(crate) fn to_windows_path(path: &Path) -> Result<String> {
    let unix = path.display().to_string();
    if let Some(converted) = proc::probe("wslpath", &["-w", &unix]) {
        return Ok(converted);
    }
    unix_to_windows(&unix, &distro_name())
        .with_context(|| format!("could not convert {unix} to a Windows path"))
}

/// The Linux path for a Windows path. `wslpath` is preferred when present; the
/// fallback covers NixOS-WSL, which carries no WSL utilities.
pub(crate) fn to_unix_path(windows: &str) -> Result<String> {
    if let Some(converted) = proc::probe("wslpath", &["-u", windows]) {
        return Ok(converted);
    }
    windows_to_unix(windows, &distro_name())
        .with_context(|| format!("could not convert {windows} to a Linux path"))
}

/// The name WSL registered for this distro. A systemd service may start
/// without `WSL_DISTRO_NAME`; the imported image uses [`DISTRO`].
fn distro_name() -> String {
    env::var("WSL_DISTRO_NAME")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| DISTRO.to_string())
}

fn unix_to_windows(unix: &str, distro: &str) -> Option<String> {
    unix.starts_with('/')
        .then(|| format!("\\\\wsl.localhost\\{distro}{}", unix.replace('/', "\\")))
}

fn windows_to_unix(windows: &str, distro: &str) -> Option<String> {
    windows_to_unix_with(windows, distro, drive_mount)
}

/// `mount` maps a drive letter to this distro's automount point; it is injected
/// so the parser is testable without a Windows host.
fn windows_to_unix_with(
    windows: &str,
    distro: &str,
    mount: impl Fn(char) -> Option<PathBuf>,
) -> Option<String> {
    let mut path = windows.trim().replace('/', "\\");
    if let Some(rest) = path.strip_prefix("\\\\?\\") {
        path = rest.to_string();
    }
    if let Some(rest) = path
        .strip_prefix("\\\\wsl.localhost\\")
        .or_else(|| path.strip_prefix("\\\\wsl$\\"))
    {
        let (name, rest) = rest.split_once('\\').unwrap_or((rest, ""));
        if !name.eq_ignore_ascii_case(distro) {
            return None;
        }
        return Some(format!("/{}", rest.replace('\\', "/")));
    }
    let drive = path.chars().next()?;
    if !drive.is_ascii_alphabetic() || path.as_bytes().get(1) != Some(&b':') {
        return None;
    }
    let root = mount(drive)?;
    let rest = path[2..].trim_start_matches('\\');
    Some(if rest.is_empty() {
        root.display().to_string()
    } else {
        root.join(rest.replace('\\', "/")).display().to_string()
    })
}

/// The mount point WSL uses for a Windows drive: `/proc/mounts` carries a
/// custom `[automount] root`, and `/mnt/<letter>` is the default.
fn drive_mount(letter: char) -> Option<PathBuf> {
    let prefix = format!("{}:", letter.to_ascii_uppercase());
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let mut fields = line.split_whitespace();
            let (Some(source), Some(target)) = (fields.next(), fields.next()) else {
                continue;
            };
            if source
                .get(..2)
                .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
            {
                return Some(PathBuf::from(target));
            }
        }
    }
    let fallback = PathBuf::from("/mnt").join(letter.to_ascii_lowercase().to_string());
    fallback.is_dir().then_some(fallback)
}

/// A path is already usable when it starts at the root; only a Windows path
/// needs conversion, which turns `/mnt/c/...` into a drive path and back.
fn is_posix_path(path: &str) -> bool {
    path.starts_with('/')
}

fn unix_path(path: &str) -> Result<PathBuf> {
    if is_posix_path(path) {
        return Ok(PathBuf::from(path));
    }
    Ok(PathBuf::from(to_unix_path(path)?))
}

fn wsl(ui: &Ui, args: &[&str]) -> Result<Ran> {
    let mut all = vec!["-d".to_string(), DISTRO.to_string()];
    all.extend(args.iter().map(|arg| arg.to_string()));
    ui.run("wsl.exe", &all)
}

fn run_in(ui: &Ui, user: &str, script: &str) -> Result<Ran> {
    wsl(ui, &["-u", user, "--exec", "bash", "-lc", script])
}

/// What a distro carrying the target name means for this run. The registry
/// `BasePath` decides: only the anix disk may be reused, and only a missing
/// distro may be imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DistroState {
    /// No distro of that name; importing cannot destroy anything.
    Absent,
    /// Registered at the anix destination; reuse it as an earlier run left it.
    Owned,
    /// Registered somewhere else; importing would either fail or destroy it.
    Foreign,
    /// The registry could not be read, so ownership cannot be established.
    Unknown,
}

fn distro_state(ui: &Ui) -> DistroState {
    let base = match crate::windows::distro_base_path(DISTRO) {
        Ok(Some(base)) => base,
        Ok(None) => return DistroState::Absent,
        Err(_) => return DistroState::Unknown,
    };
    match windows_destination(ui) {
        Ok(destination) if same_destination(&base, &destination) => DistroState::Owned,
        Ok(_) => DistroState::Foreign,
        Err(_) => DistroState::Unknown,
    }
}

/// Whether a normalized registry `BasePath` names the anix destination. Pure,
/// for tests; `base` is already normalized by `distro_base_path`.
fn same_destination(base: &str, destination: &str) -> bool {
    base == crate::windows::normalize_windows_path(destination)
}

fn source_distro() -> Result<String> {
    let name = env::var("WSL_DISTRO_NAME")
        .context("WSL_DISTRO_NAME is not set; for example: WSL_DISTRO_NAME=Ubuntu anix install")?;
    source_distro_from(&name)
}

fn source_distro_from(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("WSL_DISTRO_NAME is empty; for example: WSL_DISTRO_NAME=Ubuntu anix install");
    }
    if name == DISTRO {
        bail!("already inside {DISTRO}; run anix install instead");
    }
    Ok(name.to_string())
}

/// The Linux login `provision::sanitize_user` produces and the first switch can
/// use: `[a-z_][a-z0-9_-]*`, never `root` and never empty. `config::validate`
/// is looser (it also allows dots and other names macOS accepts), so a value it
/// takes would otherwise reach an import or a prompt as `root`.
pub(crate) fn validate_login(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("the Linux user must not be empty");
    }
    if name == "root" {
        bail!("the Linux user must not be root; use your own login");
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first == '_' => {}
        _ => bail!("the Linux user must start with a lowercase letter or underscore: {name:?}"),
    }
    if !chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-') {
        bail!("the Linux user must use only letters, digits, underscore and dash: {name:?}");
    }
    Ok(())
}

/// Whether an `id -u` probe failure means the account is absent. Anything else
/// (a missing distro, a missing binary, a killed process) is a probe failure,
/// not an answer. Pure, for tests.
pub(crate) fn user_probe_result(success: bool, stderr: &str) -> Result<bool> {
    if success {
        return Ok(true);
    }
    let text = stderr.to_ascii_lowercase();
    if text.contains("no such user") || text.contains("unknown user") {
        return Ok(false);
    }
    bail!("could not tell whether the user exists: {stderr}")
}

fn user_exists(_ui: &Ui, user: &str) -> Result<bool> {
    // `wsl --exec id` searches a PATH without /run/current-system/sw/bin, so a
    // configured host would look userless and the first switch would rerun as
    // the image's `nixos` user, which no longer exists.
    let output = proc::run(
        "wsl.exe",
        &[
            "-d",
            DISTRO,
            "-u",
            "root",
            "--exec",
            "/run/current-system/sw/bin/id",
            user,
        ],
        Mode::Capture,
    )
    .context("could not run wsl.exe to probe the anix user")?;
    user_probe_result(output.success(), &output.stderr)
        .with_context(|| format!("probing {user} in {DISTRO}"))
}

/// Where the Ubuntu backup comes from. A tar the caller exported is always
/// encrypted again, so a stale `.age` cannot pass for this run's backup; only
/// a run with no tar reuses the `.age` an earlier run wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Backup {
    Tar(String),
    Existing,
}

fn backup_source(tar: Option<String>, age_present: bool) -> Option<Backup> {
    match tar {
        Some(tar) if !tar.trim().is_empty() => Some(Backup::Tar(tar)),
        _ if age_present => Some(Backup::Existing),
        _ => None,
    }
}

/// The refusal for an `.age` that does not open with the personal key. It names
/// the ways forward, or a rerun would reuse the same stale file. Pure, for
/// tests.
fn stale_backup_error(path: &Path) -> String {
    format!(
        "{} cannot be decrypted with this machine's personal age key; set \
         ANIX_BACKUP_TAR to a fresh export or remove it, then rerun. A backup \
         is required before the first switch",
        path.display()
    )
}

/// Whether `age -d` opens the backup with this machine's personal key. The key
/// file and the archive are quoted arguments, never shell text; stdin is
/// `/dev/null` so a passphrase-encrypted file fails instead of prompting in an
/// unattended run.
fn backup_decrypts(ui: &Ui, nix: &Nix, key: &Path, age_file: &Path) -> Result<()> {
    let age = nix.tool_path("age", "age")?;
    let script = format!(
        "{} -d -i {} {} >/dev/null < /dev/null",
        quote(&age),
        quote(&key.display().to_string()),
        quote(&age_file.display().to_string())
    );
    let ran = ui.run("bash", &["-c", &script])?;
    if !ran.ok() {
        bail!("age could not decrypt {}", age_file.display());
    }
    Ok(())
}

fn export_ubuntu(ui: &Ui, nix: &Nix, secrets: &Secrets) -> Result<PathBuf> {
    let profile = powershell(ui, "$env:USERPROFILE")?;
    let default = format!("{profile}\\anix-ubuntu-backup.tar.age");
    let windows = ui.ask_text("Ubuntu backup path", &default)?;
    let unix = unix_path(&windows)?;
    let age_present = unix.metadata().map(|m| m.len() > 0).unwrap_or(false);
    // A running distro cannot export itself, and every WSL build refuses that
    // from inside; install.ps1 -Migrate terminates the distro and exports it
    // from Windows, then points ANIX_BACKUP_TAR at the tar. Here we only
    // encrypt it, so `anix install --migrate` inside Ubuntu fails with the
    // manual export steps instead of a bare `wsl --export` refusal.
    let tar = env::var_os("ANIX_BACKUP_TAR").map(|value| value.to_string_lossy().into_owned());
    let tar_win = match backup_source(tar, age_present) {
        Some(Backup::Tar(tar_win)) => tar_win,
        Some(Backup::Existing) => {
            // An `.age` from an earlier run may belong to another key or a
            // passphrase; migrating it unopened would silently keep a backup
            // that cannot restore this distro.
            let key = secrets::personal_key()?;
            if let Err(error) = backup_decrypts(ui, nix, &key, &unix) {
                ui.warn(&format!(
                    "the existing backup {} cannot be decrypted: {error:#}",
                    unix.display()
                ));
                bail!("{}", stale_backup_error(&unix));
            }
            ui.info(&format!("reusing the existing backup: {}", unix.display()));
            return Ok(unix);
        }
        None => bail!(
            "ANIX_BACKUP_TAR is not set; a running distro cannot export itself. Run \
             install.ps1 -Migrate from Windows, or run `wsl --terminate <distro> && \
             wsl --export <distro> <tar>` and set ANIX_BACKUP_TAR to that tar"
        ),
    };
    let tar_unix = unix_path(&tar_win)?;
    if !tar_unix.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        bail!("ANIX_BACKUP_TAR {tar_win} is missing or empty; export Ubuntu from Windows first");
    }
    if !ui.ask(
        &format!("Encrypt the Ubuntu backup to {} before migrating?", unix.display()),
        true,
    )? {
        bail!("a backup is required before the first switch");
    }

    let recipient = secrets.age_pub(&secrets::personal_key()?)?;
    let age = nix.tool_path("age", "age")?;
    if let Some(parent) = unix.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = format!("{}.partial", unix.display());
    let tar = tar_unix.display().to_string();
    let script = format!(
        "set -euo pipefail\n{} -r {} -o {} < {}",
        quote(&age),
        quote(&recipient),
        quote(&partial),
        quote(&tar)
    );
    let ran = ui.run("bash", &["-c", &script]);
    // ANIX_BACKUP_TAR belongs to the caller: install.ps1 removes its own temp
    // after a successful export, and a manual export is theirs to keep.
    if !ran?.ok() {
        let _ = fs::remove_file(&partial);
        bail!("age failed; no backup was written");
    }
    fs::rename(&partial, &unix)?;
    Ok(unix)
}

/// Where the PS1 puts the new distro: `%LOCALAPPDATA%\anix\<DISTRO>`, resolved
/// on this machine rather than hard-coding a user path.
fn windows_destination(ui: &Ui) -> Result<String> {
    let local = powershell(ui, "$env:LOCALAPPDATA")?;
    Ok(format!("{local}\\anix\\{DISTRO}"))
}

/// The directory the first switch unpacks into. The E2E lane runs the distro
/// script on the host, where a fixed `/tmp/anix` would delete a real path, so
/// `ANIX_E2E_STAGE` is honored only alongside `ANIX_E2E_SOURCE`. A production
/// run has neither and always stages in `/tmp`.
fn first_switch_stage(source: Option<&str>, stage: Option<&str>) -> String {
    match (source, stage) {
        (Some(_), Some(stage)) if !stage.trim().is_empty() => stage.to_string(),
        _ => "/tmp/anix".to_string(),
    }
}

fn stage_for_this_run() -> String {
    let source = env::var("ANIX_E2E_SOURCE").ok();
    let stage = env::var("ANIX_E2E_STAGE").ok();
    first_switch_stage(source.as_deref(), stage.as_deref())
}

fn first_switch(ui: &Ui, root: &Path) -> Result<()> {
    ui.step("first switch");
    let stage = stage_for_this_run();
    let script = first_switch_script(&stage);
    let tar = first_switch_tar(root);
    let remote = ui.command(
        "wsl.exe",
        &[
            "-d", DISTRO, "-u", "root", "--exec", "bash", "-lc", &script,
        ],
    );
    let ran = ui.run("sh", &["-c", &format!("{tar} | {remote}")])?;
    if !ran.ok() {
        bail!("the first switch failed; rerun anix install");
    }
    wsl(ui, &["--terminate", DISTRO])?;
    Ok(())
}

/// The remote half of the first switch. The stage holds the whole checkout,
/// `local/` included (config, keys, secrets), so an EXIT trap removes it on
/// success and on failure alike; the distro is terminated straight after.
fn first_switch_script(stage: &str) -> String {
    // `/tmp` is a tmpfs and the from-source first switch fills it, which
    // surfaces as SIGBUS or EIO. `/var/lib/anix-build` and `/var/lib/anix-tmp`
    // are on the root disk, and their parent `/var/lib` is 0755, not
    // world-writable: Nix refuses a build directory whose parent is
    // world-writable, which is why this lives under /var/lib and not
    // `/var/tmp`. TMPDIR covers nixos-rebuild's own Python temporaries, which
    // would otherwise still land on the tmpfs `/tmp`.
    format!(
        "set -euo pipefail\nrm -rf {stage} && install -d -m 700 {stage}\ntrap 'rm -rf {stage}' EXIT\ntar -xf - -C {stage}\nrm -f {stage}/local/secrets/secrets.yaml\nsudo install -d -m 700 /var/lib/anix-tmp && sudo install -d -m 755 /var/lib/anix-build && sudo env \"PATH=/nix/var/nix/profiles/default/bin:$PATH\" TMPDIR=/var/lib/anix-tmp NIX_CONFIG='experimental-features = nix-command flakes' nixos-rebuild boot --flake path:{stage}#anix --option build-dir /var/lib/anix-build"
    )
}

/// The transient tree only the first switch builds from: `.git` and build
/// output do not belong in it.
fn first_switch_tar(root: &Path) -> String {
    format!(
        "tar -C {} --exclude=./.git --exclude=./result --exclude='./pkgs/*/target' -cf - .",
        quote(&root.display().to_string())
    )
}

/// The migration tarball. Unlike the first-switch tree, `.git` travels with
/// the checkout so the copy in NixOS can fast-forward on the next run.
fn checkout_tar(root: &Path) -> String {
    format!(
        "tar -C {} --exclude=./result --exclude='./pkgs/*/target' -cf - .",
        quote(&root.display().to_string())
    )
}

/// Remote half of the checkout transfer. A destination with a usable
/// `.git/HEAD` is kept whole, so its `local/` state and secrets survive and
/// `anix install` fast-forwards it from git. A git-less checkout that still has
/// a `local/` directory is kept too: NixOS-side config and secrets must not be
/// thrown away. Only a tree with neither is replaced.
const KEEP_CHECKOUT: &str = r#"set -euo pipefail
stage="$HOME/.config/anix.stage.$$"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage"
tar -xf - -C "$stage"
if [ -s "$HOME/.config/anix/.git/HEAD" ] || [ -d "$HOME/.config/anix/local" ]; then
  rm -rf "$stage"
  echo 'keeping the existing checkout; its local state and secrets are preserved'
else
  rm -rf "$HOME/.config/anix"
  mv "$stage" "$HOME/.config/anix"
fi"#;

fn transfer_checkout(ui: &Ui, root: &Path, user: &str) -> Result<()> {
    ui.step("transferring the checkout");
    let tar = checkout_tar(root);
    let remote = ui.command(
        "wsl.exe",
        &[
            "-d",
            DISTRO,
            "-u",
            user,
            "--exec",
            "bash",
            "-lc",
            KEEP_CHECKOUT,
        ],
    );
    let ran = ui.run("sh", &["-c", &format!("{tar} | {remote}")])?;
    if !ran.ok() {
        bail!("could not copy the checkout into {DISTRO}");
    }
    Ok(())
}

fn transfer_keys(ui: &Ui, user: &str) -> Result<()> {
    ui.step("transferring keys");
    let home = env::var("HOME").context("HOME is not set")?;
    let script = r#"set -euo pipefail
tar -xf - -C "$HOME"
chmod 700 "$HOME/.config/sops/age" "$HOME/.ssh"
chmod 600 "$HOME/.config/sops/age/keys.txt" "$HOME/.ssh/mac-builder"
[ ! -e "$HOME/.ssh/mac-builder.pub" ] || chmod 600 "$HOME/.ssh/mac-builder.pub"
[ ! -e "$HOME/.ssh/authorized_keys" ] || chmod 600 "$HOME/.ssh/authorized_keys"
test -s "$HOME/.config/sops/age/keys.txt"
test -s "$HOME/.ssh/mac-builder""#;
    // A restore of only `keys.txt`, `mac-builder` and `secrets.yaml` leaves no
    // `.pub`; derive it before the tar instead of failing the transfer.
    let has_pub = ensure_builder_pub(ui, Path::new(&home));
    // Build the member list up front. A `tar A || tar B` fallback would send
    // the first tar's partial archive down the pipe and end the remote
    // extraction, so only one tar runs.
    let has_authorized = Path::new(&home).join(".ssh/authorized_keys").is_file();
    // sshd in NixOS is key-only on 4597. A rerun must not replace keys the
    // user added there with the Ubuntu source's older file, so the member is
    // only sent when the destination has nothing to keep.
    let dest_has_authorized = has_authorized && destination_has_authorized(ui, user);
    if dest_has_authorized {
        ui.detail(&format!("keeping the existing authorized_keys in {DISTRO}"));
    }
    let members = key_members(has_authorized, has_pub, dest_has_authorized)
        .iter()
        .map(|member| quote(member))
        .collect::<Vec<_>>()
        .join(" ");
    let tar = format!("tar -C {} -cf - {members}", quote(&home));
    let remote = ui.command(
        "wsl.exe",
        &["-d", DISTRO, "-u", user, "--exec", "bash", "-lc", script],
    );
    let ran = ui.run("sh", &["-c", &format!("{tar} | {remote}")])?;
    if !ran.ok() {
        bail!("could not copy the keys into {DISTRO}");
    }
    Ok(())
}

/// Derive `.ssh/mac-builder.pub` from the private key when a restore left it
/// out. Returns whether the transfer has a public key to send. The caller must
/// keep going when it does not: the private key is what a build needs, and
/// tarring a missing member would fail the whole transfer.
fn ensure_builder_pub(ui: &Ui, home: &Path) -> bool {
    let private = home.join(".ssh/mac-builder");
    let public = home.join(".ssh/mac-builder.pub");
    if public
        .metadata()
        .map(|meta| meta.len() > 0)
        .unwrap_or(false)
    {
        return true;
    }
    if !private.is_file() {
        return false;
    }
    let key = private.display().to_string();
    let Some(text) = proc::probe("ssh-keygen", &["-y", "-f", &key]) else {
        ui.warn(&format!(
            "{} is missing and ssh-keygen could not derive it; transferring without it",
            public.display()
        ));
        return false;
    };
    match fs::write(&public, format!("{text}\n")).and_then(|()| set_private_mode(&public)) {
        Ok(()) => {
            ui.info(&format!("derived {}", public.display()));
            true
        }
        Err(error) => {
            ui.warn(&format!(
                "could not write {} ({error}); transferring without it",
                public.display()
            ));
            false
        }
    }
}

/// A derived public key still belongs to the key pair, so keep it 0600 like
/// the private key beside it.
#[cfg(unix)]
fn set_private_mode(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn set_private_mode(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Whether the destination already holds a non-empty `authorized_keys`. sshd is
/// key-only, so replacing that file would lock the user out of keys added on the
/// NixOS side. A probe failure reads as absent: the remote tar that follows
/// would fail too, and the current overwrite behavior is then unchanged.
fn destination_has_authorized(ui: &Ui, user: &str) -> bool {
    if ui.dry_run {
        return false;
    }
    ui.capture(
        "wsl.exe",
        &[
            "-d",
            DISTRO,
            "-u",
            user,
            "--exec",
            "bash",
            "-lc",
            "test -s \"$HOME/.ssh/authorized_keys\"",
        ],
    )
    .map(|output| output.success())
    .unwrap_or(false)
}

/// The files `transfer_keys` sends. `authorized_keys` only travels when the
/// source has one and the destination has no non-empty file to keep; the rest
/// are created by the prepare step. `mac-builder.pub` is left out when it could
/// neither be found nor derived.
fn key_members(
    has_authorized: bool,
    has_pub: bool,
    dest_has_authorized: bool,
) -> Vec<&'static str> {
    let mut members = vec![".config/sops/age/keys.txt", ".ssh/mac-builder"];
    if has_pub {
        members.push(".ssh/mac-builder.pub");
    }
    if has_authorized && !dest_has_authorized {
        members.push(".ssh/authorized_keys");
    }
    members
}

fn transfer_projects(ui: &Ui, cfg: &Config) -> Result<()> {
    let home = env::var("HOME")?;
    let projects = if cfg.projects_dir.starts_with('/') {
        cfg.projects_dir.clone()
    } else {
        format!("{home}/{}", cfg.projects_dir)
    };
    if !Path::new(&projects).is_dir() {
        ui.warn(&format!(
            "{projects} does not exist; no projects transferred"
        ));
        return Ok(());
    }
    ui.step("transferring projects");
    let excludes = [
        "target",
        "node_modules",
        "DerivedData",
        ".direnv",
        ".cache",
        "__pycache__",
        ".next",
        ".venv",
        "Pods",
        "xcuserdata",
    ]
    .iter()
    .map(|name| format!("--exclude='*/{name}'"))
    .collect::<Vec<_>>()
    .join(" ");
    let parent = Path::new(&projects)
        .parent()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| home.clone());
    let name = Path::new(&projects)
        .file_name()
        .with_context(|| format!("{projects} has no directory name"))?
        .to_string_lossy();
    let tar = format!(
        "tar -C {} -cf - {excludes} {}",
        quote(&parent),
        quote(name.as_ref())
    );
    let script = format!(
        "set -euo pipefail\nmkdir -p {} && tar -xf - --keep-newer-files -C {}",
        quote(&parent),
        quote(&parent)
    );
    let remote = ui.command(
        "wsl.exe",
        &[
            "-d", DISTRO, "-u", &cfg.anix, "--exec", "bash", "-lc", &script,
        ],
    );
    let ran = ui.run("sh", &["-c", &format!("{tar} | {remote}")])?;
    if !ran.ok() {
        ui.warn("some project files could not be transferred");
    }
    Ok(())
}

/// A fresh checkout has no `local/anix.toml`. Only a real run needs it; a dry
/// run prints the plan without touching secrets.
fn requires_config(dry_run: bool, has_config: bool) -> bool {
    !dry_run && !has_config
}

/// The inner `anix install` line, run from the transferred checkout rather
/// than re-fetching `main`. The outer flake is forwarded (when set) so CI's
/// pinned revision is the one the inner install builds.
///
/// `--yes` is always passed. The outer run already wrote `local/anix.toml`
/// (or accepted the values), and the tmux pane gives the inner script a pty,
/// so without it `configure` and `confirm_time_zone` would block on a prompt
/// in a session nobody is watching.
fn install_command(no_mac: bool, flake: Option<&str>) -> String {
    let mut command = String::from(
        "cd \"$HOME/.config/anix\" && if [ ! -f install.sh ]; then echo 'install.sh is missing from the transferred checkout; rerun anix install' >&2; exit 1; fi && ",
    );
    if let Some(flake) = flake {
        command.push_str(&format!("ANIX_FLAKE={} ", quote(flake)));
    }
    command.push_str("bash install.sh --yes");
    if no_mac {
        command.push_str(" --no-mac");
    }
    command
}

/// Wrap the install so its exit status lands in `install.status` even when it
/// fails; the tmux session stays up and CI waits on the file.
fn status_script(command: &str) -> String {
    format!(
        "if ( {command} ); then rc=0; else rc=$?; fi; echo \"$rc\" > \"$HOME/.config/anix/install.status\""
    )
}

/// The remote shell that starts the install in tmux. The status file is reset
/// to a non-numeric `started` marker before tmux starts, so a session that dies
/// before the inner script writes leaves a marker that no waiter mistakes for a
/// finished status; the already-running branch returns above the reset and
/// keeps its status.
fn install_session_script(command: &str) -> String {
    format!(
        "set -euo pipefail\nif tmux has-session -t anix-install 2>/dev/null; then\necho 'anix-install already exists; attach with: tmux attach -t anix-install'\nexit 0\nfi\nrm -f \"$HOME/.config/anix/install.status\"\necho started > \"$HOME/.config/anix/install.status\"\ntmux new-session -d -s anix-install -c \"$HOME/.config/anix\" '{}'\necho 'started tmux session anix-install'",
        command.replace('\'', "'\\''")
    )
}

fn start_install(ui: &Ui, cfg: &Config, no_mac: bool) -> Result<()> {
    ui.step("starting anix install inside NixOS");
    let flake = env::var("ANIX_FLAKE")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let command = status_script(&install_command(no_mac, flake.as_deref()));
    let script = install_session_script(&command);
    let ran = run_in(ui, &cfg.anix, &script)?;
    if !ran.ok() {
        bail!("could not start the install inside {DISTRO}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_anix_disk_is_owned_by_its_base_path() {
        let destination = "C:\\Users\\Winona\\AppData\\Local\\anix\\NixOS";
        // Lxss stores a verbatim prefix, a trailing slash, and its own case.
        assert!(same_destination(
            &crate::windows::normalize_windows_path(
                "\\\\?\\C:\\Users\\Winona\\AppData\\Local\\anix\\NixOS\\"
            ),
            destination
        ));
        assert!(same_destination(
            &crate::windows::normalize_windows_path("c:/users/winona/appdata/local/anix/nixos"),
            destination
        ));
        // Any other disk is foreign, including a sibling with a longer name.
        assert!(!same_destination(
            &crate::windows::normalize_windows_path("D:\\WSL\\NixOS"),
            destination
        ));
        assert!(!same_destination(
            &crate::windows::normalize_windows_path(
                "C:\\Users\\Winona\\AppData\\Local\\anix\\NixOS2"
            ),
            destination
        ));
    }

    #[test]
    fn only_an_absent_secrets_file_may_continue_unattended() {
        assert!(unattended_without_secrets(true, false));
        assert!(!unattended_without_secrets(true, true));
        assert!(!unattended_without_secrets(false, false));
        assert!(!unattended_without_secrets(false, true));
    }

    fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("anix-cli-migrate-{}-{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_image_is_pinned() {
        assert!(IMAGE_URL.ends_with("2605.7.2/nixos.wsl"));
        assert_eq!(IMAGE_SHA.len(), 64);
    }

    #[test]
    fn the_image_env_overrides_the_pin() {
        let (url, sha) = resolve_image(Some("https://example.invalid/a.wsl"), Some("abc"));
        assert_eq!(url, "https://example.invalid/a.wsl");
        assert_eq!(sha, "abc");
        // A blank value falls back to the constant, not an empty argument.
        let (url, sha) = resolve_image(Some("  "), Some(""));
        assert_eq!(url, IMAGE_URL);
        assert_eq!(sha, IMAGE_SHA);
        let (url, sha) = resolve_image(None, None);
        assert_eq!((url.as_str(), sha.as_str()), (IMAGE_URL, IMAGE_SHA));
    }

    #[test]
    fn the_target_is_fixed() {
        assert_eq!(DISTRO, "NixOS");
    }

    #[test]
    fn the_backup_exports_the_current_distro() {
        assert_eq!(source_distro_from(" Ubuntu ").unwrap(), "Ubuntu");
        assert!(source_distro_from("NixOS").is_err());
        assert!(source_distro_from("").is_err());
    }

    #[test]
    fn a_stale_backup_is_named_with_its_ways_forward() {
        let error = stale_backup_error(Path::new("/mnt/c/backup.tar.age"));
        assert!(error.contains("/mnt/c/backup.tar.age"), "{error}");
        assert!(error.contains("personal age key"), "{error}");
        assert!(error.contains("ANIX_BACKUP_TAR"), "{error}");
        assert!(error.contains("required before the first switch"), "{error}");
    }

    #[test]
    fn the_first_switch_removes_its_stage_on_every_exit() {
        let script = first_switch_script("/tmp/anix");
        // The stage holds local/anix.toml and local/mac-builder.pub; it must
        // not be readable by other users while it exists.
        assert!(script.contains("install -d -m 700 /tmp/anix"), "{script}");
        assert!(!script.contains("mkdir -p /tmp/anix"), "{script}");
        assert!(script.contains("trap 'rm -rf /tmp/anix' EXIT"), "{script}");
        assert!(
            script.contains("rm -f /tmp/anix/local/secrets/secrets.yaml"),
            "{script}"
        );
        let trap = script.find("trap 'rm -rf /tmp/anix' EXIT").unwrap();
        let tar = script.find("tar -xf -").unwrap();
        assert!(trap < tar, "the trap must be armed before the tree lands");
        let build = script.find("nixos-rebuild boot").unwrap();
        assert!(trap < build, "{script}");
    }

    #[test]
    fn the_e2e_stage_is_ignored_outside_the_e2e_lane() {
        // Production has no ANIX_E2E_SOURCE, so the override cannot redirect
        // the script's `rm -rf` at a real path.
        assert_eq!(
            first_switch_stage(None, Some("/tmp/e2e/stage")),
            "/tmp/anix"
        );
        assert_eq!(first_switch_stage(Some("/src"), None), "/tmp/anix");
        assert_eq!(
            first_switch_stage(Some("/src"), Some("/tmp/e2e/stage")),
            "/tmp/e2e/stage"
        );
        // An empty value is not a path.
        assert_eq!(first_switch_stage(Some("/src"), Some("  ")), "/tmp/anix");

        // The chosen stage is the one the script removes and builds from.
        let stage = first_switch_stage(Some("/src"), Some("/tmp/e2e/stage"));
        let script = first_switch_script(&stage);
        assert!(script.contains("rm -rf /tmp/e2e/stage"), "{script}");
        assert!(!script.contains("/tmp/anix"), "{script}");
    }

    #[test]
    fn a_login_matches_the_provision_sanitizer() {
        for name in ["winona", "_svc", "jane-doe", "u123"] {
            assert!(validate_login(name).is_ok(), "{name}");
        }
        for name in ["", "root", "Winona", "jane.doe", "1winona", "-x", "a b"] {
            assert!(validate_login(name).is_err(), "{name}");
        }
        assert!(validate_login("root").unwrap_err().to_string().contains("root"));
        assert!(validate_login("").unwrap_err().to_string().contains("empty"));
    }

    #[test]
    fn a_user_probe_failure_is_not_an_absent_user() {
        assert_eq!(user_probe_result(true, "").unwrap(), true);
        assert_eq!(
            user_probe_result(false, "id: 'winona': no such user").unwrap(),
            false
        );
        // A missing distro or an unusable binary must stop the run with the
        // output, not look like the image's userless state.
        let error = user_probe_result(
            false,
            "There is no distribution with the supplied name.",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("no distribution"), "{error}");
        assert!(user_probe_result(false, "id: unknown user").is_ok());
    }

    #[test]
    fn a_supplied_tar_replaces_a_stale_age() {
        // The caller exported this run's tar: encrypt it, even when an `.age`
        // from an earlier run is already there.
        assert_eq!(
            backup_source(Some("/mnt/c/backup.tar".into()), true),
            Some(Backup::Tar("/mnt/c/backup.tar".into()))
        );
        assert_eq!(
            backup_source(Some("/mnt/c/backup.tar".into()), false),
            Some(Backup::Tar("/mnt/c/backup.tar".into()))
        );
        // No tar: reuse a non-empty `.age`, or stop with the manual steps.
        assert_eq!(backup_source(None, true), Some(Backup::Existing));
        assert_eq!(backup_source(None, false), None);
        // A blank variable is no tar at all, so it cannot mask a dead end.
        assert_eq!(backup_source(Some("  ".into()), true), Some(Backup::Existing));
        assert_eq!(backup_source(Some(String::new()), false), None);
    }

    #[test]
    fn a_posix_backup_path_skips_wslpath() {
        assert!(is_posix_path("/mnt/c/backup.tar.age"));
        assert!(is_posix_path("/tmp/backup.tar"));
        assert!(!is_posix_path("C:\\Users\\winona\\backup.tar.age"));
        assert!(!is_posix_path("\\\\wsl$\\Ubuntu\\home"));
    }

    #[test]
    fn a_linux_path_becomes_a_distro_unc_path() {
        assert_eq!(
            unix_to_windows("/home/winona/.config/anix/install.ps1", "NixOS").as_deref(),
            Some(r"\\wsl.localhost\NixOS\home\winona\.config\anix\install.ps1")
        );
        assert_eq!(
            unix_to_windows("/", "NixOS").as_deref(),
            Some(r"\\wsl.localhost\NixOS\")
        );
        assert_eq!(unix_to_windows("relative/install.ps1", "NixOS"), None);
    }

    #[test]
    fn a_windows_drive_becomes_its_automount_path() {
        let mount = |drive: char| (drive == 'C').then(|| PathBuf::from("/mnt/c"));
        for windows in [
            r"C:\Users\Winona\.wslconfig",
            r"C:/Users/Winona/.wslconfig",
            r"\\?\C:\Users\Winona\.wslconfig",
        ] {
            assert_eq!(
                windows_to_unix_with(windows, "NixOS", mount).as_deref(),
                Some("/mnt/c/Users/Winona/.wslconfig"),
                "{windows}"
            );
        }
        // A drive this distro does not mount is not a path it can read.
        assert_eq!(
            windows_to_unix_with(r"Z:\Users\Winona", "NixOS", mount),
            None
        );
    }

    #[test]
    fn a_distro_unc_path_comes_back_to_its_linux_path() {
        let mount = |_drive: char| None;
        for windows in [
            r"\\wsl.localhost\NixOS\home\winona",
            r"\\wsl$\NixOS\home\winona",
        ] {
            assert_eq!(
                windows_to_unix_with(windows, "NixOS", mount).as_deref(),
                Some("/home/winona"),
                "{windows}"
            );
        }
        assert_eq!(
            windows_to_unix_with(r"\\wsl.localhost\Ubuntu\home\winona", "NixOS", mount),
            None
        );
    }

    #[test]
    fn the_inner_install_gets_the_flags() {
        let plain = install_command(false, None);
        assert!(plain.starts_with("cd \"$HOME/.config/anix\""), "{plain}");
        assert!(plain.contains("install.sh"), "{plain}");
        assert!(plain.contains("[ ! -f install.sh ]"), "{plain}");
        assert!(plain.contains("is missing"), "{plain}");
        assert!(!plain.contains("curl"), "{plain}");
        assert!(!plain.contains("raw.githubusercontent.com"), "{plain}");
        // The tmux pane has a pty, so the inner install always answers yes:
        // the config came from the outer run and a prompt would block forever.
        assert!(plain.contains("bash install.sh --yes"), "{plain}");
        assert!(!plain.contains("--no-mac"), "{plain}");

        let no_mac = install_command(true, None);
        assert!(
            no_mac.contains("bash install.sh --yes --no-mac"),
            "{no_mac}"
        );
    }

    #[test]
    fn the_inner_install_forwards_the_outer_flake() {
        let flake = "github:win0na/anix?rev=abc123#anix";
        let command = install_command(false, Some(flake));
        assert!(
            command.contains(&format!("ANIX_FLAKE={} bash install.sh", quote(flake))),
            "{command}"
        );
        assert!(command.contains("ANIX_FLAKE='github:win0na/anix?rev=abc123#anix'"));
        // No flake in the outer process, no variable in the inner one.
        assert!(!install_command(false, None).contains("ANIX_FLAKE"));
    }

    #[test]
    fn the_status_file_is_written_even_when_the_install_fails() {
        let command = install_command(false, None);
        let wrapped = status_script(&command);
        assert!(wrapped.contains("[ ! -f install.sh ]"), "{wrapped}");
        assert!(wrapped.contains("if ( cd "), "{wrapped}");
        assert!(wrapped.contains("else rc=$?"), "{wrapped}");
        assert!(
            wrapped.contains("echo \"$rc\" > \"$HOME/.config/anix/install.status\""),
            "{wrapped}"
        );
    }

    #[test]
    fn a_dead_session_leaves_a_started_marker() {
        let script = install_session_script("true");
        let sentinel = script
            .find("echo started > \"$HOME/.config/anix/install.status\"")
            .expect("sentinel write");
        // Numeric markers look finished to a waiter on install.status.
        assert!(!script.contains("echo 1 >"), "{script}");
        let tmux = script.find("tmux new-session").expect("tmux start");
        assert!(sentinel < tmux, "sentinel must be written before tmux: {script}");
        // The already-running branch returns before any reset, so a live
        // session's status is not overwritten.
        let exists = script.find("already exists").expect("exists branch");
        let reset = script.find("rm -f \"$HOME/.config/anix/install.status\"").expect("reset");
        let exit = script.find("exit 0").expect("early exit");
        assert!(exists < exit && exit < reset, "{script}");
    }

    #[test]
    fn the_key_tarball_lists_only_existing_members() {
        let with = key_members(true, true, false);
        assert_eq!(
            with,
            vec![
                ".config/sops/age/keys.txt",
                ".ssh/mac-builder",
                ".ssh/mac-builder.pub",
                ".ssh/authorized_keys",
            ]
        );

        let without = key_members(false, true, false);
        assert_eq!(
            without,
            vec![
                ".config/sops/age/keys.txt",
                ".ssh/mac-builder",
                ".ssh/mac-builder.pub",
            ]
        );
        assert!(!without.contains(&".ssh/authorized_keys"));
    }

    #[test]
    fn a_non_empty_destination_authorized_keys_is_kept() {
        // sshd is key-only, so replacing the destination's file would drop
        // keys added on the NixOS side.
        let kept = key_members(true, true, true);
        assert!(!kept.contains(&".ssh/authorized_keys"));
        assert_eq!(
            kept,
            vec![
                ".config/sops/age/keys.txt",
                ".ssh/mac-builder",
                ".ssh/mac-builder.pub",
            ]
        );
        // With nothing at the destination the source file still travels.
        assert!(key_members(true, true, false).contains(&".ssh/authorized_keys"));
    }

    #[test]
    fn a_missing_public_key_is_not_tarred() {
        // A restore of only keys.txt, mac-builder and secrets.yaml has no
        // .pub; tarring the missing path would fail the transfer.
        let members = key_members(false, false, false);
        assert_eq!(
            members,
            vec![".config/sops/age/keys.txt", ".ssh/mac-builder"]
        );
        assert!(!members.contains(&".ssh/mac-builder.pub"));
    }

    #[test]
    fn a_restored_private_key_yields_its_public_key() {
        let home = tempdir();
        let ssh = home.join(".ssh");
        fs::create_dir_all(&ssh).unwrap();
        let private = ssh.join("mac-builder");
        let generated = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "anix-test", "-f"])
            .arg(&private)
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !generated {
            // ssh-keygen is unavailable here; the fallback path is still
            // covered by `a_missing_public_key_is_not_tarred`.
            return;
        }
        let public = ssh.join("mac-builder.pub");
        let expected = fs::read_to_string(&public).unwrap();
        fs::remove_file(&public).unwrap();

        let ui = Ui::new(false, true);
        assert!(ensure_builder_pub(&ui, &home));
        let derived = fs::read_to_string(&public).unwrap();
        assert_eq!(derived, expected);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&public).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn the_migration_tar_keeps_git_but_the_first_switch_does_not() {
        let root = Path::new("/home/winona/.config/anix");
        let transfer = checkout_tar(root);
        assert!(!transfer.contains("--exclude=./.git"), "{transfer}");
        assert!(
            transfer.contains("tar -C /home/winona/.config/anix"),
            "{transfer}"
        );

        let first = first_switch_tar(root);
        assert!(first.contains("--exclude=./.git"), "{first}");
    }

    #[test]
    fn an_existing_checkout_is_kept_whole() {
        assert!(KEEP_CHECKOUT.contains("[ -s \"$HOME/.config/anix/.git/HEAD\" ]"));
        // A git-less checkout with NixOS-side local/ edits is kept too.
        assert!(KEEP_CHECKOUT.contains("[ -d \"$HOME/.config/anix/local\" ]"));
        let keep = KEEP_CHECKOUT.split("else").next().unwrap();
        assert!(!keep.contains("rm -rf \"$HOME/.config/anix\""), "{keep}");
        assert!(keep.contains("keeping the existing checkout"), "{keep}");
        assert!(keep.contains("secrets are preserved"), "{keep}");
    }

    #[test]
    fn system32_is_derived_from_a_powershell_path() {
        let ps = Path::new("/mnt/d/Windows/System32/WindowsPowerShell/v1.0/powershell.exe");
        assert_eq!(
            system32_dir(ps).as_deref(),
            Some(Path::new("/mnt/d/Windows/System32"))
        );
        assert_eq!(system32_dir(Path::new("/usr/bin/pwsh")), None);
    }

    #[test]
    fn a_missing_config_only_blocks_a_real_run() {
        assert!(requires_config(false, false));
        assert!(!requires_config(true, false));
        assert!(!requires_config(false, true));
        assert!(!requires_config(true, true));
    }

    #[test]
    fn a_decrypt_failure_names_the_personal_age_key() {
        let file = Path::new("/home/winona/.config/anix/secrets.yaml");
        let failed = anyhow::anyhow!(
            "cannot decrypt {}: sops: no identity matched any of the recipients",
            file.display()
        );
        assert_eq!(
            decryption_message(&failed, file).as_deref(),
            Some(
                "cannot decrypt /home/winona/.config/anix/secrets.yaml with the personal age key: \
                 sops: no identity matched any of the recipients"
            )
        );

        let bare = anyhow::anyhow!("cannot decrypt {}", file.display());
        assert_eq!(
            decryption_message(&bare, file).as_deref(),
            Some("cannot decrypt /home/winona/.config/anix/secrets.yaml with the personal age key")
        );
    }

    #[test]
    fn other_key_errors_are_left_alone() {
        let file = Path::new("/home/winona/.config/anix/secrets.yaml");
        let spawn = anyhow::anyhow!("failed to run nix shell; is nix installed?");
        assert_eq!(decryption_message(&spawn, file), None);

        let missing = anyhow::anyhow!(
            "{} is missing cachix-token; sops-nix would fail the switch",
            file.display()
        );
        assert_eq!(decryption_message(&missing, file), None);

        let elsewhere = anyhow::anyhow!("cannot decrypt other.yaml: sops: bad recipient");
        assert_eq!(decryption_message(&elsewhere, file), None);
    }
}
