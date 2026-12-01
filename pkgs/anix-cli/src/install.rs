use std::env;
use std::fs;
use std::io::IsTerminal;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::config::{self, Config};
use crate::gitops;
use crate::interop;
use crate::nix::{self, Nix};
use crate::proc;
use crate::secrets::Secrets;
use crate::ui::Ui;

pub fn run(ui: &Ui, args: &crate::cli::InstallArgs) -> Result<u8> {
    if current_uid() == 0 {
        ui.fail("run as your user, not root");
        ui.note("sudo puts the checkout, keys, and secrets under /root");
        return Ok(1);
    }

    let os = env::consts::OS;
    if os == "macos" {
        warn_intel(ui);
    } else if os == "linux" {
        if !is_nixos() && !crate::probe::is_wsl() {
            ui.fail("run this on WSL2, NixOS, or macOS");
            return Ok(1);
        }
    } else {
        ui.fail(&format!("unsupported operating system: {os}"));
        return Ok(1);
    }

    if args.fresh && !(os == "linux" && !is_nixos()) {
        bail!("--fresh imports NixOS beside Ubuntu; it only applies inside Ubuntu WSL");
    }

    if os == "linux"
        && !is_nixos()
        && !ui.dry_run
        && !matches!(interop::probe(), Some(ref windows) if windows.elevated)
    {
        return interop::check(ui);
    }

    let Some(root) = checkout_root(ui)? else {
        return Ok(1);
    };
    nix::require(ui)?;

    let loaded = config::load_from(&root);
    if let Some(error) = &loaded.error {
        bail!("local/anix.toml: {error}");
    }
    let mut cfg = loaded.config.clone();
    configure(ui, &root, &mut cfg)?;

    if os == "linux" && is_nixos() && cfg.anix != config::current_user() {
        bail!(
            "run as {}, not {}; keys, secrets and the tunnel token belong to that account",
            cfg.anix,
            config::current_user()
        );
    }

    write_config(ui, &root, &cfg)?;
    if gitops::is_checkout(&root) {
        let _ = crate::commands::hooks(&root);
    }

    let host = if os == "macos" { "amac" } else { "anix" };
    let nix = Nix::new(ui, &root, host);
    let secrets = Secrets::new(&nix);

    if os == "macos" {
        mac(ui, &nix, &secrets, &cfg)
    } else if is_nixos() {
        anix(ui, &nix, &secrets, &cfg, args.no_mac)
    } else {
        wsl(ui, &nix, &secrets, &cfg, args.fresh)
    }
}

fn current_uid() -> u32 {
    // `id -u` keeps the crate free of libc.
    proc::probe("id", &["-u"])
        .and_then(|value| value.parse().ok())
        .unwrap_or(1)
}

fn is_nixos() -> bool {
    Path::new("/etc/NIXOS").exists()
}

fn warn_intel(ui: &Ui) {
    if std::env::consts::ARCH != "x86_64" {
        return;
    }
    ui.warn("this Mac is Intel (x86_64). nixpkgs 26.05 is the last release that");
    ui.warn("supports x86_64-darwin, so Nix security updates stop after 2026.");
}

fn checkout_root(ui: &Ui) -> Result<Option<PathBuf>> {
    let cwd = env::current_dir()?;
    if let Some(root) = config::find_root(&cwd) {
        return Ok(Some(root));
    }
    if let Some(home) = env::var_os("HOME") {
        let target = PathBuf::from(home).join(".config/anix");
        if target.join("flake.nix").is_file() {
            return Ok(Some(target));
        }
    }
    ui.fail("no checkout found; clone the repository and rerun");
    Ok(None)
}

fn configure(ui: &Ui, root: &Path, cfg: &mut Config) -> Result<()> {
    ui.step("configuration");
    ui.info(&format!("checkout: {}", root.display()));
    ui.info(&format!("host: {}", crate::probe::host(env::consts::OS)));

    if ui.dry_run {
        ui.note(&describe(cfg));
        return Ok(());
    }

    if ui.assume_yes {
        ui.info(&describe(cfg));
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        ui.info(&describe(cfg));
        bail!(
            "no terminal for the config prompts; rerun with --yes to accept these values, or connect with a tty (ssh -t)"
        );
    }

    for attempt in 0..3 {
        let anix = ui.ask_text("Linux user", &cfg.anix)?;
        let amac = ui.ask_text("macOS short name", &cfg.amac)?;
        let mac_host = ui.ask_text("Mac SSH host", &cfg.mac_host)?;
        let projects = ui.ask_text("Project root", &cfg.projects_dir)?;
        cfg.anix = anix;
        cfg.amac = amac;
        cfg.mac_host = mac_host;
        cfg.projects_dir = projects;

        if let Err(error) = cfg.validate() {
            ui.fail(&format!("{error:#}"));
            if attempt == 2 {
                return Err(error);
            }
            ui.info("try again");
            continue;
        }
        break;
    }
    Ok(())
}

fn describe(cfg: &Config) -> String {
    format!(
        "anix = {}, amac = {}, macHost = {}, projectsDir = {}",
        cfg.anix, cfg.amac, cfg.mac_host, cfg.projects_dir
    )
}

fn write_config(ui: &Ui, root: &Path, cfg: &Config) -> Result<()> {
    let path = root.join(config::CONFIG_RELATIVE);
    let body = toml::to_string(cfg).context("could not format the config")?;
    let contents = format!(
        "# Machine configuration for this checkout. Gitignored: never commit or push.\n{body}"
    );

    if fs::read_to_string(&path)
        .map(|old| old == contents)
        .unwrap_or(false)
    {
        ui.info(&format!("config: {}", path.display()));
        return Ok(());
    }
    if ui.dry_run {
        ui.info(&format!("would write {}\n{contents}", path.display()));
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, contents)?;
    ui.ok(&format!("wrote {}", path.display()));
    Ok(())
}

fn anix(ui: &Ui, nix: &Nix, secrets: &Secrets, cfg: &Config, no_mac: bool) -> Result<u8> {
    ui.step("installing anix");
    ui.info(&format!("checkout: {}", nix.root.display()));
    ui.info(&format!(
        "project root: {}; exported to amac over NFS",
        cfg.projects_dir
    ));
    if !nfsd_listed() {
        ui.warn("this kernel does not list nfsd, so the NFS export will not start");
        ui.warn("the Mac mount needs it; check: sudo modprobe nfsd");
    }

    let public = secrets.ensure_personal_key(false)?;
    secrets.ensure_builder_key()?;
    secrets.ensure_secrets(false)?;
    secrets.ensure_sops_personal(&public)?;
    secrets.ensure_recovery_key()?;
    ensure_host_key(ui)?;
    ensure_authorized_keys(ui)?;

    if secrets.file().exists() {
        if let Some(recipient) = secrets.host_recipient()? {
            secrets.add_recipient("anix", &recipient)?;
        }
    }

    switch_anix(ui, nix)?;
    ensure_code_tunnel(ui)?;

    if !ui.dry_run && secrets.file().exists() {
        let installed = Path::new("/etc/nix/mac-builder");
        if installed.metadata().map(|m| m.len() > 0).unwrap_or(false) {
            ui.ok("sops is active; builder key installed");
        } else {
            ui.warn("sops did not install /etc/nix/mac-builder; rerun anix rebuild");
        }
    }

    if no_mac {
        ui.note("Mac phase skipped (--no-mac); run `anix mac` when the Mac is reachable.");
    } else if ui.assume_yes && !has_mac_password(secrets) {
        ui.note("Mac phase skipped: mac-login-password is empty.");
        ui.note("run `anix install` without --yes to store it and prepare the Mac.");
    } else if ui.ask("Prepare the Mac now?", true)? {
        let options = crate::mac::Options {
            no_first_switch: false,
            disable_filevault: false,
        };
        match crate::mac::run(ui, &options) {
            Ok(0) => {}
            Ok(code) => ui.warn(&format!(
                "anix mac stopped with status {code}; rerun it when the Mac is reachable"
            )),
            Err(error) => ui.warn(&format!("anix mac did not finish: {error:#}")),
        }
    } else {
        ui.note("next: run `anix mac` from here to prepare the Mac (or `anix apw login`).");
    }
    Ok(0)
}

pub fn prepare(ui: &Ui, secrets: &Secrets) -> Result<()> {
    ui.step("preparing keys and secrets");
    let public = secrets.ensure_personal_key(false)?;
    secrets.ensure_builder_key()?;
    secrets.ensure_sops_personal(&public)?;
    secrets.ensure_secrets(false)?;
    secrets.ensure_recovery_key()?;
    Ok(())
}

fn wsl(ui: &Ui, _nix: &Nix, _secrets: &Secrets, cfg: &Config, fresh: bool) -> Result<u8> {
    if cfg.anix != config::current_user() {
        bail!(
            "run as {}, not {}; keys and secrets belong to that account",
            cfg.anix,
            config::current_user()
        );
    }
    let mode = if fresh {
        crate::migrate::Flow::Fresh
    } else {
        crate::migrate::Flow::Migrate
    };
    crate::migrate::run(ui, mode)
}

fn mac(ui: &Ui, nix: &Nix, secrets: &Secrets, cfg: &Config) -> Result<u8> {
    ui.step("installing amac");
    ui.info(&format!("checkout: {}", nix.root.display()));
    ui.info(&format!(
        "project root: {}; mounted from anix over NFS",
        cfg.projects_dir
    ));

    ensure_clt(ui)?;

    if gitops::is_checkout(nix.root) {
        if gitops::dirty(nix.root) {
            ui.warn("checkout has local changes; not pulling");
        } else if ui.ask("Pull the latest main before the switch?", true)?
            && !ui.dry_run
            && !gitops::pull_ff(nix.root)?
        {
            ui.warn("pull failed; using the current checkout");
        }
    }

    if env::var_os("SSH_CONNECTION").is_some() && !ui.dry_run && !nix::on_path("darwin-rebuild") {
        bail!("run the first switch from Terminal.app, not SSH");
    }

    ensure_mac_host_key(ui)?;
    ensure_authorized_keys(ui)?;
    let public = secrets.ensure_personal_key(true)?;
    if !secrets.file().exists() {
        bail!(
            "{} is missing; run the anix install first, then copy local/ over",
            secrets.file().display()
        );
    }
    secrets.ensure_secrets(true)?;
    secrets.ensure_sops_personal(&public)?;

    if let Some(recipient) = secrets.host_recipient()? {
        ui.info(&format!("amac recipient: {recipient}"));
        secrets.add_recipient("amac", &recipient)?;
    }

    switch_mac(ui, nix)?;

    ui.step("after the switch");
    if ui.ask("Mount the NFS export now?", true)? {
        let mount = nix.root.join("scripts/mount-src");
        if mount.exists() {
            let ran = ui.run("sudo", &[mount.display().to_string()])?;
            if !ran.ok() {
                ui.warn("NFS mount failed; the LaunchDaemon retries");
            }
        } else {
            ui.warn("scripts/mount-src is missing; mount the export by hand");
        }
    }
    ui.note("next: `anix doctor` checks the result.");
    Ok(0)
}

fn nfsd_listed() -> bool {
    fs::read_to_string("/proc/filesystems")
        .map(|text| text.split_whitespace().any(|entry| entry == "nfsd"))
        .unwrap_or(false)
}

/// The Mac phase needs the login password to run sudo and FileVault over SSH.
/// An empty value is the fresh `--yes` state, not a usable one.
fn has_mac_password(secrets: &Secrets) -> bool {
    secrets
        .get("mac-login-password")
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

fn ensure_host_key(ui: &Ui) -> Result<()> {
    let key = Path::new("/etc/ssh/ssh_host_ed25519_key");
    if key.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        return Ok(());
    }
    if ui.dry_run {
        ui.info("would generate /etc/ssh/ssh_host_ed25519_key");
        return Ok(());
    }
    ui.run(
        "sudo",
        &[
            "ssh-keygen",
            "-t",
            "ed25519",
            "-N",
            "",
            "-f",
            &key.display().to_string(),
        ],
    )?;
    Ok(())
}

fn ensure_mac_host_key(ui: &Ui) -> Result<()> {
    let key = Path::new("/etc/ssh/ssh_host_ed25519_key");
    if key.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        return Ok(());
    }
    if ui.dry_run {
        ui.info("would generate /etc/ssh/ssh_host_ed25519_key");
        return Ok(());
    }
    ui.run("sudo", &["ssh-keygen", "-A"])?;
    Ok(())
}

/// Plain OpenSSH key types. Certificates and authorized_keys options are not
/// accepted: the prompt takes what `ssh-keygen -y` prints.
const KEY_TYPES: &[&str] = &[
    "ssh-ed25519",
    "ssh-rsa",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
];

/// Offer to authorize client keys for this account. Blank input finishes;
/// `--yes` and runs without a terminal leave `authorized_keys` alone.
fn ensure_authorized_keys(ui: &Ui) -> Result<()> {
    let Some(home) = env::var_os("HOME") else {
        return Ok(());
    };
    let path = PathBuf::from(home).join(".ssh/authorized_keys");
    if ui.dry_run {
        ui.info(&format!(
            "would offer to add public keys to {}",
            path.display()
        ));
        return Ok(());
    }
    if ui.assume_yes || !std::io::stdin().is_terminal() {
        return Ok(());
    }

    ui.step("authorized keys");
    ui.info(&format!("editing {}", path.display()));
    let mut existing = fs::read_to_string(&path).unwrap_or_default();
    let mut added = 0u32;
    loop {
        let line = ui.ask_line("Public key to authorize (blank to finish)")?;
        if line.is_empty() {
            break;
        }
        let key = match normalize_key(&line) {
            Ok(key) => key,
            Err(error) => {
                ui.warn(&format!("{error}"));
                continue;
            }
        };
        if is_authorized(&existing, &key) {
            ui.info("already authorized");
            continue;
        }
        append_authorized_key(&path, &mut existing, &key)?;
        added += 1;
        match key_fingerprint(&key) {
            Some(fingerprint) => ui.ok(&format!("authorized {fingerprint}")),
            None => ui.ok("authorized"),
        }
    }
    if added == 0 {
        ui.info("no keys added");
    }
    Ok(())
}

/// Collapse the whitespace in a pasted key so it matches the file format.
fn normalize_key(line: &str) -> Result<String> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.is_empty() {
        bail!("expected an OpenSSH public key");
    }
    if fields.len() < 2 {
        bail!("expected '<type> <key> [comment]'");
    }
    let kind = fields[0];
    if !KEY_TYPES.contains(&kind) {
        bail!("unsupported key type {kind}");
    }
    if !fields[1]
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
    {
        bail!("the key body is not base64");
    }
    Ok(fields.join(" "))
}

/// The type and body, which identify a key whatever its comment says.
fn key_material(line: &str) -> Option<(&str, &str)> {
    let mut fields = line.split_whitespace();
    Some((fields.next()?, fields.next()?))
}

fn is_authorized(existing: &str, key: &str) -> bool {
    key_material(key).is_some_and(|material| {
        existing
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .any(|line| key_material(line) == Some(material))
    })
}

fn append_authorized_key(path: &Path, existing: &mut String, key: &str) -> Result<()> {
    let dir = path.parent().context("authorized_keys has no parent")?;
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str(key);
    existing.push('\n');
    fs::write(path, &*existing)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn key_fingerprint(key: &str) -> Option<String> {
    let input = format!("{key}\n");
    let output = proc::run_capture_stdin("ssh-keygen", &["-lf", "-"], &[], input.as_bytes()).ok()?;
    if !output.success() {
        return None;
    }
    output.stdout.split_whitespace().nth(1).map(str::to_string)
}

fn ensure_clt(ui: &Ui) -> Result<()> {
    if proc::run("xcode-select", &["-p"], crate::proc::Mode::Capture)
        .map(|output| output.success())
        .unwrap_or(false)
    {
        return Ok(());
    }
    if ui.dry_run {
        ui.info("would install the Xcode command line tools");
        return Ok(());
    }
    if !ui.ask("Install the Xcode command line tools now?", true)? {
        bail!("the command line tools are required");
    }
    let _ = ui.run("xcode-select", &["--install"]);
    ui.note("finish the installer window, then press Enter");
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    if proc::run("xcode-select", &["-p"], crate::proc::Mode::Capture)
        .map(|output| !output.success())
        .unwrap_or(true)
    {
        bail!("the command line tools are still missing");
    }
    Ok(())
}

/// Units that fail by design on a WSL host. nfsd and the nftables helpers are
/// kernel modules the image may not load; the console getty has no real tty.
fn wsl_tolerated_unit(bare: &str) -> bool {
    bare.starts_with("nfs-")
        || bare.starts_with("rpc-")
        || bare.starts_with("getty@")
        || bare.starts_with("serial-getty@")
        || matches!(
            bare,
            "rpcbind" | "nftables" | "code-tunnel" | "console-getty"
        )
}

fn switch_anix(ui: &Ui, nix: &Nix) -> Result<()> {
    if ui.dry_run {
        ui.info(&format!(
            "would run sudo nixos-rebuild switch --flake {}#anix",
            nix.flake()
        ));
        return Ok(());
    }
    ui.step("switching anix");
    let flake = format!("{}#anix", nix.flake());
    let ran = ui.run("sudo", &["nixos-rebuild", "switch", "--flake", &flake])?;
    match ran.code() {
        Some(0) => Ok(()),
        Some(4) => {
            // Applied, but units failed. A missing nfsd on WSL shows up here.
            let failed = proc::probe(
                "systemctl",
                &["--failed", "--no-legend", "--no-pager", "--plain"],
            )
            .unwrap_or_default();
            let bad: Vec<&str> = failed
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .filter(|unit| {
                    let bare = unit.split('.').next().unwrap_or(unit);
                    !wsl_tolerated_unit(bare)
                })
                .collect();
            if !bad.is_empty() {
                bail!(
                    "the switch applied, but these units failed: {}; fix them and rerun anix install",
                    bad.join(" ")
                );
            }
            ui.warn(&format!(
                "the switch applied, but these units failed: {}",
                if failed.is_empty() {
                    "unknown"
                } else {
                    &failed
                }
            ));
            ui.warn("if nfs-server is listed, the WSL kernel has not loaded nfsd");
            Ok(())
        }
        Some(code) => bail!("the anix switch failed (status {code})"),
        None => bail!("the anix switch was killed"),
    }
}

fn switch_mac(ui: &Ui, nix: &Nix) -> Result<()> {
    if ui.dry_run {
        ui.info("would run the first or normal darwin-rebuild switch");
        return Ok(());
    }
    let attr = match std::env::consts::ARCH {
        "aarch64" | "arm64" => "amac",
        "x86_64" => {
            ui.warn("this Mac is Intel; nixpkgs 26.05 is the last release for x86_64-darwin");
            "amac-intel"
        }
        other => bail!("unsupported Mac architecture: {other}"),
    };
    let flake = format!("{}#{attr}", nix.flake());

    if nix::on_path("darwin-rebuild") {
        ui.step("switching amac");
        let ran = ui.run("sudo", &["darwin-rebuild", "switch", "--flake", &flake])?;
        if !ran.ok() {
            bail!("darwin-rebuild failed");
        }
        return Ok(());
    }

    for file in [
        "/etc/nix/nix.conf",
        "/etc/nix/nix.custom.conf",
        "/etc/bashrc",
        "/etc/zshrc",
        "/etc/zprofile",
        "/etc/shells",
    ] {
        let backup = format!("{file}.before-nix-darwin");
        if Path::new(file).exists() && !Path::new(&backup).exists() {
            ui.run("sudo", &["mv", file, &backup])?;
        }
    }

    ui.step("running the first darwin-rebuild");
    let nix_bin = proc::probe("which", &["nix"]).unwrap_or_else(|| "nix".to_string());
    let ran = ui.run(
        "sudo",
        &[
            &nix_bin,
            "--extra-experimental-features",
            "nix-command flakes",
            "run",
            "github:LnL7/nix-darwin/nix-darwin-26.05#darwin-rebuild",
            "--",
            "switch",
            "--flake",
            &flake,
        ],
    )?;
    if !ran.ok() {
        bail!("the first darwin-rebuild failed");
    }
    Ok(())
}

fn ensure_code_tunnel(ui: &Ui) -> Result<()> {
    let token = match env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".vscode/cli/token.json"),
        None => return Ok(()),
    };
    if token.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        ui.info("code tunnel: already logged in");
    } else if !ui.assume_yes
        && ui.ask(
            "Log in to the VS Code tunnel now (GitHub device login)?",
            false,
        )?
    {
        let ran = ui.run_env(
            "code",
            &["tunnel", "user", "login", "--provider", "github"],
            &[("VSCODE_CLI_USE_FILE_KEYCHAIN", "1")],
        )?;
        if !ran.ok() {
            ui.warn("code tunnel login did not finish; run the same command later");
        }
    } else {
        // A detached tmux install must not block on a browser login.
        ui.warn("code tunnel is not logged in; run as your user:");
        ui.warn("  VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github");
    }
    let ran = ui.run("sudo", &["systemctl", "restart", "code-tunnel"])?;
    if !ran.ok() {
        ui.warn("could not restart code-tunnel; check the device login");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_names_every_value() {
        let cfg = Config {
            anix: "winona".into(),
            amac: "winona".into(),
            mac_host: "amac".into(),
            projects_dir: "src".into(),
        };
        assert_eq!(
            describe(&cfg),
            "anix = winona, amac = winona, macHost = amac, projectsDir = src"
        );
    }

    #[test]
    fn wsl_console_and_nfs_units_are_tolerated() {
        assert!(wsl_tolerated_unit("getty@tty1"));
        assert!(wsl_tolerated_unit("serial-getty@ttyS0"));
        assert!(wsl_tolerated_unit("nfs-server"));
        assert!(wsl_tolerated_unit("rpc-statd"));
        assert!(!wsl_tolerated_unit("sshd"));
        assert!(!wsl_tolerated_unit("home-manager-winona"));
    }

    #[test]
    fn yes_uses_the_config_without_a_terminal() {
        let ui = Ui::new(false, true);
        let mut cfg = Config::default();
        let root = std::env::temp_dir().join(format!("anix-configure-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        configure(&ui, &root, &mut cfg).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn normalizes_public_keys() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJHSb3uT0BboyR2yfD89yjW/131XZMUamnKbo9BbdZTT ipad";
        assert_eq!(normalize_key(&format!("  {key}\n")).unwrap(), key);
        assert!(normalize_key("").is_err());
        assert!(normalize_key("ssh-ed25519").is_err());
        assert!(normalize_key("ssh-magic AAAA").is_err());
        assert!(normalize_key("ssh-ed25519 not*base64").is_err());
    }

    #[test]
    fn detects_an_authorized_key_by_material() {
        let existing = "# devices\nssh-ed25519 AAAA one\n";
        assert!(is_authorized(existing, "ssh-ed25519 AAAA two"));
        assert!(!is_authorized(existing, "ssh-ed25519 BBBB two"));
    }

    #[test]
    fn appends_one_key_per_line_with_tight_modes() {
        let dir = std::env::temp_dir().join(format!("anix-keys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(".ssh/authorized_keys");
        let mut existing = "ssh-ed25519 AAAA one".to_string();
        append_authorized_key(&path, &mut existing, "ssh-ed25519 BBBB two").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "ssh-ed25519 AAAA one\nssh-ed25519 BBBB two\n"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
