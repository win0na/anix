use std::env;
use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::config::{self, Config};
use crate::install;
use crate::interop;
use crate::nix::{self, Nix};
use crate::proc::{self, Mode};
use crate::secrets::{self, Secrets};
use crate::ui::{quote, Ran, Ui};
use crate::windows::{ensure_windows_tools, powershell, DISTRO};

/// The install flags that must survive the Ubuntu-WSL bridge into the inner
/// `install.sh` on NixOS.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub no_mac: bool,
    pub keep_filevault: bool,
    pub minimal: bool,
    pub tailscale: bool,
    pub no_tailscale: bool,
}

const IMAGE_URL: &str =
    "https://github.com/nix-community/NixOS-WSL/releases/download/2605.7.2/nixos.wsl";
const IMAGE_SHA: &str = "e7180ad555fdcb8e1e057e2ef056de467603a5e502ff8531053738371be3f6b9";

/// The image to import. `install.ps1` defaults to the same pin, and the import
/// below passes the resolved URL and digest explicitly, so the script and this
/// crate cannot drift apart. A blank value falls back to the constant.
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

fn image_url() -> String {
    resolved_image().0
}

fn image_sha() -> String {
    resolved_image().1
}

/// Import the pinned NixOS-WSL image beside the Ubuntu distro, then install
/// into it. The Ubuntu distro is left untouched.
pub fn run(ui: &Ui, options: Options, root: &Path) -> Result<u8> {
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
    if !ui.dry_run {
        let code = interop::check(ui)?;
        if code != 0 {
            return Ok(code);
        }
    }
    if ui.dry_run {
        // The plan must print even where interop is broken; the tools are only
        // needed by the real run.
        ui.would("check the Windows tools");
    } else {
        ensure_windows_tools(ui)?;
    }
    nix::require(ui)?;

    let loaded = config::load_from(root);
    if requires_config(ui.dry_run, loaded.path.is_some()) {
        bail!(
            "{} is missing; create it with anix and amac before installing",
            root.join(config::CONFIG_RELATIVE).display()
        );
    }
    if let Some(error) = &loaded.error {
        bail!("local/anix.toml: {error}");
    }
    let cfg = loaded.config.clone();
    cfg.validate()?;
    config::validate_login(&cfg.anix)?;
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
                    // NixOS install continues in needs_login, so the import
                    // must not stop here either.
                    without_secrets = true;
                    ui.warn(
                        "secrets are missing; the new host starts both nodes in needs_login",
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

    if ui.dry_run {
        ui.note(
            "keys and secrets are not checked in a dry run; run without --dry-run to prepare them",
        );
        ui.would(
            "import the image, transfer the checkout, keys, and projects, and run anix install",
        );
        return Ok(0);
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
    transfer_projects(ui, &cfg)?;
    start_install(ui, &cfg, options)?;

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
    let source = env::var("WSL_DISTRO_NAME")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty() && name != DISTRO);
    if let Some(source) = source {
        ui.hint(&format!(
            "{source} is kept; unregistering it deletes everything inside it, including the projects copied above:"
        ));
        ui.hint(&format!("  wsl.exe --unregister {source}"));
    }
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
    if output.success() {
        return Ok(true);
    }
    // A missing distro or an unusable binary must stop the run with the
    // output, not look like the image's userless state.
    let text = output.stderr.to_ascii_lowercase();
    if text.contains("no such user") || text.contains("unknown user") {
        return Ok(false);
    }
    bail!(
        "could not tell whether {user} exists in {DISTRO}: {}",
        output.stderr
    )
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

/// The checkout tarball. Unlike the first-switch tree, `.git` travels with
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
/// thrown away. Only a tree with neither is replaced. This manages the config
/// checkout; the app checkout and its `install.sh` are separate.
const KEEP_CHECKOUT: &str = r#"set -euo pipefail
stage="@CONFIG@.stage.$$"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage"
tar -xf - -C "$stage"
if [ -s "@CONFIG@/.git/HEAD" ] || [ -d "@CONFIG@/local" ]; then
  rm -rf "$stage"
  echo 'keeping the existing checkout; its local state and secrets are preserved'
else
  rm -rf "@CONFIG@"
  mv "$stage" "@CONFIG@"
fi"#;

/// The transfer script with the remote config checkout filled in.
fn keep_checkout_script() -> String {
    KEEP_CHECKOUT.replace("@CONFIG@", crate::checkout::remote_config_dir())
}

fn transfer_checkout(ui: &Ui, root: &Path, user: &str) -> Result<()> {
    ui.step("transferring the checkout");
    let tar = checkout_tar(root);
    let keep = keep_checkout_script();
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
            &keep,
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

/// A relative project root lives under each host's own `$HOME`, so the remote
/// extraction must resolve `$HOME` instead of reusing this host's absolute
/// path. An absolute root names the same path on both sides.
fn remote_projects_parent(projects_dir: &str, parent: &str) -> String {
    if projects_dir.starts_with('/') {
        quote(parent)
    } else {
        // Keep the relative parent, so `code/src` lands at `$HOME/code/src`
        // and the member is not flattened into `$HOME`.
        match projects_dir.rsplit_once('/') {
            Some((dir, _)) => format!("\"$HOME\"/{}", quote(dir)),
            None => "\"$HOME\"".to_string(),
        }
    }
}

fn transfer_projects(ui: &Ui, cfg: &Config) -> Result<()> {
    // A project root on `/mnt/<drive>` is already the Windows share both
    // distros see; extracting onto it would copy the tree onto itself.
    if cfg.projects_dir.starts_with("/mnt/") {
        ui.detail("project root is on the Windows share; no copy needed");
        return Ok(());
    }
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
    let remote_parent = remote_projects_parent(&cfg.projects_dir, &parent);
    let script = format!(
        "set -euo pipefail\nmkdir -p {remote_parent} && tar -xf - --keep-newer-files -C {remote_parent}"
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
fn install_command(
    options: Options,
    flake: Option<&str>,
    repo: &crate::checkout::RepoEnv,
) -> String {
    // install.sh is app bootstrap, so it lives in the app checkout at
    // ~/.config/anix; the config checkout is ~/.config/anix-config.
    let mut command = String::from(
        "cd \"$HOME/.config/anix\" && if [ ! -f install.sh ]; then echo 'install.sh is missing from the transferred checkout; rerun anix install' >&2; exit 1; fi && ",
    );
    if let Some(flake) = flake {
        command.push_str(&format!("ANIX_FLAKE={} ", quote(flake)));
    }
    // ANIX_FLAKE is the compatibility override. The config repository
    // settings decide the checkout install.sh clones on the inner host.
    for (name, value) in [
        ("ANIX_CONFIG_REPO", repo.config_repo.as_deref()),
        ("ANIX_CONFIG_REF", repo.config_ref.as_deref()),
        ("ANIX_CONFIG_DIR", repo.config_dir.as_deref()),
    ] {
        if let Some(value) = value {
            command.push_str(&format!("{name}={} ", quote(value)));
        }
    }
    command.push_str("bash install.sh --yes");
    if options.no_mac {
        command.push_str(" --no-mac");
    }
    if options.keep_filevault {
        command.push_str(" --keep-filevault");
    }
    if options.minimal {
        command.push_str(" --minimal");
    }
    if options.tailscale {
        command.push_str(" --tailscale");
    }
    if options.no_tailscale {
        command.push_str(" --no-tailscale");
    }
    command
}

/// Wrap the install so its exit status lands in `install.status` even when it
/// fails; the tmux session stays up and CI waits on the file. The status file
/// is app-owned, so it stays in the app checkout at ~/.config/anix.
fn status_script(command: &str) -> String {
    format!(
        "if ( {command} ); then rc=0; else rc=$?; fi; echo \"$rc\" > \"$HOME/.config/anix/install.status\""
    )
}

/// The remote shell that starts the install in tmux. The status file is reset
/// to a non-numeric `started` marker before tmux starts, so a session that dies
/// before the inner script writes leaves a marker that no waiter mistakes for a
/// finished status; the already-running branch returns above the reset and
/// keeps its status. tmux starts in the app checkout because `install.sh` is
/// there.
fn install_session_script(command: &str) -> String {
    format!(
        "set -euo pipefail\nif tmux has-session -t anix-install 2>/dev/null; then\necho 'anix-install already exists; attach with: tmux attach -t anix-install'\nexit 0\nfi\nrm -f \"$HOME/.config/anix/install.status\"\necho started > \"$HOME/.config/anix/install.status\"\ntmux new-session -d -s anix-install -c \"$HOME/.config/anix\" '{}'\necho 'started tmux session anix-install'",
        command.replace('\'', "'\\''")
    )
}

fn start_install(ui: &Ui, cfg: &Config, options: Options) -> Result<()> {
    ui.step("starting anix install inside NixOS");
    let flake = env::var("ANIX_FLAKE")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let repo = crate::checkout::RepoEnv::from_process();
    let command = status_script(&install_command(options, flake.as_deref(), &repo));
    let script = install_session_script(&command);
    let ran = run_in(ui, &cfg.anix, &script)?;
    if !ran.ok() {
        bail!("could not start the install inside {DISTRO}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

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
        let dir = env::temp_dir().join(format!("anix-cli-wsl-{}-{}", std::process::id(), n));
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
    fn a_relative_project_root_extracts_into_the_remote_home() {
        assert_eq!(remote_projects_parent("src", "/home/runner"), "\"$HOME\"");
    }

    #[test]
    fn a_nested_relative_project_root_keeps_its_parent() {
        assert_eq!(
            remote_projects_parent("code/src", "/home/runner/code"),
            "\"$HOME\"/code"
        );
        assert_eq!(
            remote_projects_parent("a/b/c", "/home/runner/a/b"),
            "\"$HOME\"/a/b"
        );
    }

    #[test]
    fn an_absolute_project_root_keeps_the_same_path() {
        assert_eq!(
            remote_projects_parent("/home/runner/src", "/home/runner"),
            "/home/runner"
        );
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
    fn the_inner_install_gets_the_flags() {
        let plain = install_command(Options::default(), None, &crate::checkout::RepoEnv::default());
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

        let no_mac = install_command(Options { no_mac: true, ..Default::default() }, None, &crate::checkout::RepoEnv::default());
        assert!(
            no_mac.contains("bash install.sh --yes --no-mac"),
            "{no_mac}"
        );

        let flags = install_command(
            Options {
                keep_filevault: true,
                minimal: true,
                no_tailscale: true,
                ..Default::default()
            },
            None,
            &crate::checkout::RepoEnv::default(),
        );
        assert!(flags.contains("--keep-filevault"), "{flags}");
        assert!(flags.contains("--minimal"), "{flags}");
        assert!(flags.contains("--no-tailscale"), "{flags}");
        let tailscale = install_command(
            Options {
                tailscale: true,
                ..Default::default()
            },
            None,
            &crate::checkout::RepoEnv::default(),
        );
        assert!(tailscale.contains("--tailscale"), "{tailscale}");
    }

    #[test]
    fn the_inner_install_forwards_the_outer_flake() {
        let flake = "github:win0na/anix?rev=abc123#anix";
        let command = install_command(Options::default(), Some(flake), &crate::checkout::RepoEnv::default());
        assert!(
            command.contains(&format!("ANIX_FLAKE={} bash install.sh", quote(flake))),
            "{command}"
        );
        assert!(command.contains("ANIX_FLAKE='github:win0na/anix?rev=abc123#anix'"));
        // No flake in the outer process, no variable in the inner one.
        assert!(!install_command(Options::default(), None, &crate::checkout::RepoEnv::default()).contains("ANIX_FLAKE"));
    }

    #[test]
    fn the_status_file_is_written_even_when_the_install_fails() {
        let command = install_command(Options::default(), None, &crate::checkout::RepoEnv::default());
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
    fn the_checkout_tar_keeps_git_but_the_first_switch_does_not() {
        let root = Path::new("/home/winona/.config/anix-config");
        let transfer = checkout_tar(root);
        assert!(!transfer.contains("--exclude=./.git"), "{transfer}");
        assert!(
            transfer.contains("tar -C /home/winona/.config/anix-config"),
            "{transfer}"
        );

        let first = first_switch_tar(root);
        assert!(first.contains("--exclude=./.git"), "{first}");
    }

    #[test]
    fn an_existing_checkout_is_kept_whole() {
        let script = keep_checkout_script();
        assert!(script.contains("[ -s \"$HOME/.config/anix-config/.git/HEAD\" ]"));
        // A git-less checkout with NixOS-side local/ edits is kept too.
        assert!(script.contains("[ -d \"$HOME/.config/anix-config/local\" ]"));
        let keep = script.split("else").next().unwrap();
        assert!(
            !keep.contains("rm -rf \"$HOME/.config/anix-config\""),
            "{keep}"
        );
        assert!(keep.contains("keeping the existing checkout"), "{keep}");
        assert!(keep.contains("secrets are preserved"), "{keep}");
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
        let file = Path::new("/home/winona/.config/anix-config/secrets.yaml");
        let failed = anyhow::anyhow!(
            "cannot decrypt {}: sops: no identity matched any of the recipients",
            file.display()
        );
        assert_eq!(
            decryption_message(&failed, file).as_deref(),
            Some(
                "cannot decrypt /home/winona/.config/anix-config/secrets.yaml with the personal age key: \
                 sops: no identity matched any of the recipients"
            )
        );

        let bare = anyhow::anyhow!("cannot decrypt {}", file.display());
        assert_eq!(
            decryption_message(&bare, file).as_deref(),
            Some("cannot decrypt /home/winona/.config/anix-config/secrets.yaml with the personal age key")
        );
    }

    #[test]
    fn other_key_errors_are_left_alone() {
        let file = Path::new("/home/winona/.config/anix-config/secrets.yaml");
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
