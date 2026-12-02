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
const INSTALL_URL: &str = "https://raw.githubusercontent.com/win0na/anix/main/scripts/install";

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
    ensure_windows_tools(ui)?;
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
        if !secrets_material(&secrets) {
            install::prepare(ui, &secrets)?;
            if !secrets_material(&secrets) {
                bail!("keys or secrets are still missing after the prepare step");
            }
        }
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

    ui.step("plan");
    ui.note(&format!("distro: {DISTRO}"));
    ui.note(&format!("anix user: {}", cfg.anix));
    ui.note(&format!("mac host: {}", cfg.mac_host));
    ui.note(&format!("project root: {}", cfg.projects_dir));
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
        let backup = export_ubuntu(ui, &nix, &secrets, &source)?;
        ui.info(&format!("backup: {}", backup.display()));
    } else {
        ui.note("no Ubuntu export; rerun anix install --migrate if you need a backup first");
    }

    stage_and_run_helper(ui, root, &cfg)?;
    if !distro_exists(ui) {
        bail!("{DISTRO} was not created; read the helper log under %TEMP%\\anix");
    }
    ui.ok(&format!("{DISTRO} exists"));

    if !user_exists(ui, &cfg.anix) {
        first_switch(ui, root)?;
    }

    transfer_checkout(ui, root, &cfg.anix)?;
    transfer_keys(ui, &cfg.anix)?;
    if mode == Flow::Migrate {
        transfer_projects(ui, &cfg)?;
    } else {
        ui.note("projects were not copied; add them to the new distro yourself");
    }
    start_install(ui, &cfg, ui.assume_yes, no_mac)?;

    ui.step("done");
    ui.note(&format!(
        "NixOS is installed and the anix install is running in tmux as {}.",
        cfg.anix
    ));
    ui.note(&format!(
        "attach with: wsl -d {DISTRO} -u {} --exec /run/current-system/sw/bin/tmux attach -t anix-install",
        cfg.anix
    ));
    ui.note(&format!(
        "{source} is kept. Unregistering it deletes everything inside it, including"
    ));
    ui.note("the projects above; copy them into NixOS before you run:");
    ui.note(&format!("  wsl.exe --unregister {source}"));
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

fn ensure_windows_tools(ui: &Ui) -> Result<()> {
    if nix::on_path("wsl.exe") && nix::on_path("powershell.exe") {
        return Ok(());
    }
    let path = env::var_os("PATH").unwrap_or_default();
    let mut paths = env::split_paths(&path).collect::<Vec<_>>();
    for dir in [
        "/mnt/c/Windows/System32",
        "/mnt/c/Windows/System32/WindowsPowerShell/v1.0",
    ] {
        paths.push(PathBuf::from(dir));
    }
    env::set_var("PATH", env::join_paths(paths)?);
    if !nix::on_path("wsl.exe") || !nix::on_path("powershell.exe") {
        ui.fail("wsl.exe and powershell.exe are not reachable from WSL");
        bail!("windows tools missing")
    }
    Ok(())
}

fn powershell(ui: &Ui, script: &str) -> Result<String> {
    let output = ui.capture("powershell.exe", &["-NoProfile", "-Command", script])?;
    if !output.success() {
        bail!("powershell failed: {}", output.stderr.trim());
    }
    Ok(output.stdout.replace("\r", "").trim().to_string())
}

fn wslpath_u(ui: &Ui, windows: &str) -> Result<String> {
    let output = ui.capture("wslpath", &["-u", windows])?;
    if !output.success() {
        bail!("wslpath could not convert {windows}");
    }
    Ok(output.stdout.trim().to_string())
}

fn wsl(ui: &Ui, args: &[&str]) -> Result<Ran> {
    let mut all = vec!["-d".to_string(), DISTRO.to_string()];
    all.extend(args.iter().map(|arg| arg.to_string()));
    ui.run("wsl.exe", &all)
}

fn run_in(ui: &Ui, user: &str, script: &str) -> Result<Ran> {
    wsl(ui, &["-u", user, "--exec", "bash", "-lc", script])
}

fn distro_exists(_ui: &Ui) -> bool {
    proc::run("wsl.exe", &["--list", "--quiet"], Mode::Capture)
        .map(|output| {
            output
                .stdout
                .replace(['\0', '\r'], "")
                .lines()
                .any(|line| line.trim() == DISTRO)
        })
        .unwrap_or(false)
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

fn user_exists(_ui: &Ui, user: &str) -> bool {
    // `wsl --exec id` searches a PATH without /run/current-system/sw/bin, so a
    // configured host would look userless and the first switch would rerun as
    // the image's `nixos` user, which no longer exists.
    proc::run(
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
    .map(|output| output.success())
    .unwrap_or(false)
}

fn export_ubuntu(ui: &Ui, nix: &Nix, secrets: &Secrets, source: &str) -> Result<PathBuf> {
    let profile = powershell(ui, "$env:USERPROFILE")?;
    let default = format!("{profile}\\anix-ubuntu-backup.tar.age");
    let windows = ui.ask_text("Ubuntu backup path", &default)?;
    let unix = PathBuf::from(wslpath_u(ui, &windows)?);
    if unix.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        ui.info(&format!("existing backup: {}", unix.display()));
        return Ok(unix);
    }
    if !ui.ask(
        &format!("Export Ubuntu to {} before migrating?", unix.display()),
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
    let script = format!(
        "set -euo pipefail\nwsl.exe --export {} - | {} -r {} -o {}",
        quote(source),
        quote(&age),
        quote(&recipient),
        quote(&partial)
    );
    let ran = ui.run("bash", &["-c", &script])?;
    if !ran.ok() {
        let _ = fs::remove_file(&partial);
        bail!("wsl --export or age failed; no backup was written");
    }
    fs::rename(&partial, &unix)?;
    Ok(unix)
}

fn stage_and_run_helper(ui: &Ui, root: &Path, cfg: &Config) -> Result<()> {
    let temp = powershell(ui, "$env:TEMP")?;
    let stage_win = format!("{temp}\\anix");
    let stage = PathBuf::from(wslpath_u(ui, &stage_win)?);
    fs::create_dir_all(&stage)?;
    let source = root.join("scripts/bootstrap-windows.ps1");
    let target = stage.join("bootstrap-windows.ps1");
    fs::copy(&source, &target).with_context(|| format!("could not copy {}", source.display()))?;
    let helper = format!("{stage_win}\\bootstrap-windows.ps1");

    let args = vec![
        "-DistroName".to_string(),
        DISTRO.to_string(),
        "-AnixUser".to_string(),
        cfg.anix.clone(),
        "-MacUser".to_string(),
        cfg.amac.clone(),
        "-MacHost".to_string(),
        cfg.mac_host.clone(),
        "-ProjectsDir".to_string(),
        cfg.projects_dir.clone(),
        "-ImageUrl".to_string(),
        IMAGE_URL.to_string(),
        "-ImageSha256".to_string(),
        IMAGE_SHA.to_string(),
        "-Yes".to_string(),
        "-SkipWslUpdate".to_string(),
        "-NoShutdown".to_string(),
        "-NoFirstSwitch".to_string(),
        "-NoClone".to_string(),
        "-NoBootstrap".to_string(),
        "-NoMac".to_string(),
    ];

    ui.step("preparing Windows");
    // Elevation is a prerequisite checked before the plan, so the helper runs
    // in this already-elevated interop. No UAC prompt to show over SSH.
    let mut command = vec![
        "-NoProfile".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        helper,
    ];
    command.extend(args);
    let refs: Vec<&str> = command.iter().map(String::as_str).collect();
    let ran = ui.run("powershell.exe", &refs)?;
    if !ran.ok() {
        bail!("the Windows helper failed; read the log under %TEMP%\\anix");
    }
    Ok(())
}

fn first_switch(ui: &Ui, root: &Path) -> Result<()> {
    ui.step("first switch");
    let stage = "/tmp/anix";
    let script = format!(
        "set -euo pipefail\nrm -rf {stage} && mkdir -p {stage}\ntar -xf - -C {stage}\nrm -f {stage}/local/secrets/secrets.yaml\nsudo env PATH=/nix/var/nix/profiles/default/bin:$PATH NIX_CONFIG='experimental-features = nix-command flakes' nixos-rebuild boot --flake path:{stage}#anix"
    );
    let tar = format!(
        "tar -C {} --exclude=./.git --exclude=./result --exclude='./pkgs/*/target' -cf - .",
        quote(&root.display().to_string())
    );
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

fn transfer_checkout(ui: &Ui, root: &Path, user: &str) -> Result<()> {
    ui.step("transferring the checkout");
    let script = r#"set -euo pipefail
stage="$HOME/.config/anix.stage.$$"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage"
tar -xf - -C "$stage"
if [ -s "$HOME/.config/anix/.git/HEAD" ]; then
  rm -rf "$stage"
  echo "keeping the existing checkout"
else
  rm -rf "$HOME/.config/anix"
  mv "$stage" "$HOME/.config/anix"
fi"#;
    let tar = format!(
        "tar -C {} --exclude=./.git --exclude=./result --exclude='./pkgs/*/target' -cf - .",
        quote(&root.display().to_string())
    );
    let remote = ui.command(
        "wsl.exe",
        &["-d", DISTRO, "-u", user, "--exec", "bash", "-lc", script],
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
[ ! -e "$HOME/.ssh/authorized_keys" ] || chmod 600 "$HOME/.ssh/authorized_keys"
test -s "$HOME/.config/sops/age/keys.txt"
test -s "$HOME/.ssh/mac-builder""#;
    // The fallback must stay inside the pipe: `tar A || tar B | wsl` would
    // send the first tar to this terminal and never reach the new distro.
    let tar = format!(
        "{{ tar -C {} -cf - .config/sops/age/keys.txt .ssh/mac-builder .ssh/mac-builder.pub .ssh/authorized_keys 2>/dev/null || tar -C {} -cf - .config/sops/age/keys.txt .ssh/mac-builder .ssh/mac-builder.pub; }}",
        quote(&home),
        quote(&home)
    );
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

/// The inner `anix install` line, with the flags this run was given.
fn install_command(assume_yes: bool, no_mac: bool) -> String {
    let mut command = format!(
        "cd \"$HOME/.config/anix\" && f=$(mktemp) && trap 'rm -f \"$f\"' EXIT && curl -fsSL {INSTALL_URL} -o \"$f\" && bash \"$f\""
    );
    if assume_yes {
        command.push_str(" --yes");
    }
    if no_mac {
        command.push_str(" --no-mac");
    }
    command
}

fn start_install(ui: &Ui, cfg: &Config, assume_yes: bool, no_mac: bool) -> Result<()> {
    ui.step("starting anix install inside NixOS");
    let command = install_command(assume_yes, no_mac);
    let script = format!(
        "set -euo pipefail\nif tmux has-session -t anix-install 2>/dev/null; then\necho 'anix-install already exists; attach with: tmux attach -t anix-install'\nexit 0\nfi\ntmux new-session -d -s anix-install -c \"$HOME/.config/anix\" '{}'\necho 'started tmux session anix-install'",
        command.replace('\'', "'\\''")
    );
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
    fn the_image_is_pinned() {
        assert!(IMAGE_URL.ends_with("2605.7.2/nixos.wsl"));
        assert_eq!(IMAGE_SHA.len(), 64);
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
    fn the_inner_install_gets_the_flags() {
        let plain = install_command(false, false);
        assert!(plain.contains("scripts/install"), "{plain}");
        assert!(plain.contains("mktemp"), "{plain}");
        assert!(plain.contains("trap 'rm -f \"$f\"' EXIT"), "{plain}");
        assert!(plain.contains("bash \"$f\""), "{plain}");
        assert!(!plain.contains("exec bash"), "{plain}");
        assert!(!plain.contains("--yes"), "{plain}");
        assert!(!plain.contains("--no-mac"), "{plain}");

        let yes = install_command(true, false);
        assert!(yes.contains(" --yes"), "{yes}");
        assert!(!yes.contains("--no-mac"), "{yes}");

        let quiet = install_command(false, true);
        assert!(quiet.contains(" --no-mac"), "{quiet}");
        assert!(!quiet.contains("--yes"), "{quiet}");

        let both = install_command(true, true);
        assert!(both.contains(" --yes --no-mac"), "{both}");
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
