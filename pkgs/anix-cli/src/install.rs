use std::env;
use std::fs;
use std::io::{IsTerminal, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::config::{self, Config};
use crate::gitops;
use crate::host::{self, HostFlags, TailscaleBackend};
use crate::interop;
use crate::nix::{self, Nix};
use crate::probe;
use crate::proc;
use crate::secrets::Secrets;
use crate::ui::Ui;

pub fn run(ui: &Ui, args: &crate::cli::InstallArgs) -> Result<u8> {
    if let Some(name) = &args.provision_user {
        return crate::provision::run(ui, name);
    }

    if current_uid() == 0 {
        ui.fail("run as your user, not root");
        ui.hint("sudo puts the checkout, keys, and secrets under /root");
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

    if os == "linux" && !is_nixos() && crate::probe::is_wsl() {
        if !crate::probe::is_wsl2() {
            if ui.dry_run {
                ui.would("require WSL2 with systemd");
            } else {
                let distro = env::var("WSL_DISTRO_NAME")
                    .unwrap_or_else(|_| "<distro>".to_string());
                ui.fail(&format!(
                    "WSL2 is required; run: wsl --set-version '{distro}' 2"
                ));
                return Ok(1);
            }
        } else if !crate::probe::systemd() && env::var_os("ANIX_E2E_SOURCE").is_none() {
            if ui.dry_run {
                ui.would("require WSL2 with systemd");
            } else {
                ui.fail("systemd is not running in this WSL2 distro");
                ui.hint(
                    "add [boot] systemd=true to /etc/wsl.conf, run wsl --shutdown from Windows, then rerun",
                );
                return Ok(1);
            }
        }
    }

    if os == "linux"
        && !is_nixos()
        && !ui.dry_run
        && !matches!(interop::probe(), Some(ref windows) if windows.elevated)
    {
        return interop::check(ui);
    }

    nix::require(ui)?;

    let Some(root) = crate::checkout::ensure(ui)? else {
        // A dry run with no checkout: describe the rest of the plan, change
        // nothing, and leave the clone to the real run.
        ui.note(&describe(&Config::default()));
        ui.note("configuration, time zone, and host phases run after the clone");
        return Ok(0);
    };

    let loaded = config::load_from(&root);
    if let Some(error) = &loaded.error {
        bail!("local/anix.toml: {error}");
    }
    // A checkout is fresh only when none of the durable local files exist.
    // The directory itself is not a marker: write_host_flags and write_config
    // create it before their files land, so an interrupted first run must not
    // turn the retry into an existing checkout with both features off.
    let fresh = fresh_checkout(&root);
    let existing_flags = if host::path(&root)
        .metadata()
        .map(|metadata| metadata.len() > 0)
        .unwrap_or(false)
    {
        Some(HostFlags::load(&root)?)
    } else {
        None
    };
    let mut cfg = loaded.config.clone();
    configure(ui, &root, &mut cfg)?;
    confirm_time_zone(ui, &mut cfg, loaded.time_zone_set)?;

    if os == "linux" && is_nixos() && cfg.anix != config::current_user() {
        bail!(
            "run as {}, not {}; keys, secrets and the tunnel token belong to that account",
            cfg.anix,
            config::current_user()
        );
    }
    if os == "macos" {
        if let Some(error) = mac_user_error(&cfg, &config::current_user()) {
            bail!("{error}");
        }
    }

    let mac_app = os == "macos" && crate::tailscale::mac_app_installed();
    let flags = host_flags(
        fresh,
        existing_flags,
        args.tailscale,
        args.no_tailscale,
        args.minimal,
        mac_app,
    );
    if args.no_tailscale && existing_flags.is_some_and(|existing| existing.rex) {
        ui.warn("--no-tailscale also disables Rex; the next switch ends its sessions");
        ui.hint("use `anix rex disable` explicitly if that is what you want");
    }
    if args.minimal && existing_flags.is_some_and(|existing| existing.rex) {
        ui.warn("--minimal also disables Rex; the next switch ends its sessions");
        ui.hint("use `anix rex disable` explicitly if that is what you want");
    }
    // This runs on every WSL install path: NixOS-WSL still needs NAT + DNS
    // tunneling before the switch starts tailscaled. A real `.wslconfig` change
    // returns action 3 so the user can run `wsl --shutdown` and rerun. The gate
    // runs before `write_config`, so a stopped first run stays fresh and does
    // not leave a checkout that claims both features are on.
    if probe::is_wsl() && flags.tailscale {
        if let Some(code) = crate::tailscale::wsl_gate(ui, "`anix install`")? {
            if !(ui.dry_run && code == 0) {
                return Ok(code);
            }
        }
    }
    let host = crate::probe::host();
    let platform = install_platform(os, is_nixos(), host);
    if !review(ui, &cfg, flags, &platform)? {
        ui.summary("install cancelled");
        return Ok(1);
    }
    // Write the flags first. If the process dies before the config lands, the
    // retry sees host.toml and keeps the flags instead of deciding the machine
    // is an existing checkout with both features off.
    write_host_flags(ui, &root, flags)?;
    write_config(ui, &root, &cfg)?;
    if !ui.dry_run && gitops::is_checkout(&root) {
        let _ = crate::commands::hooks(&root);
    }

    let nix = Nix::new(ui, &root, host);
    let secrets = Secrets::new(&nix);

    let no_mac = args.no_mac || args.no_tailscale;

    if os == "macos" {
        mac(ui, &nix, &secrets, &cfg, args.keep_filevault, args.minimal)
    } else if is_nixos() {
        anix(
            ui,
            &nix,
            &secrets,
            &cfg,
            no_mac,
            args.keep_filevault,
            args.minimal,
        )
    } else {
        if cfg.anix != config::current_user() {
            bail!(
                "run as {}, not {}; keys and secrets belong to that account",
                cfg.anix,
                config::current_user()
            );
        }
        crate::wsl::run(
            ui,
            crate::wsl::Options {
                no_mac,
                keep_filevault: args.keep_filevault,
                minimal: args.minimal,
                tailscale: args.tailscale,
                no_tailscale: args.no_tailscale,
            },
            &root,
        )
    }
}

fn fresh_checkout(root: &Path) -> bool {
    // A zero-byte file is an interrupted write, not evidence of an installed
    // checkout. The secrets file is written atomically, but a crash or a
    // truncated restore must not turn the next fresh install into "existing"
    // with both flags off.
    fn nonempty(path: &Path) -> bool {
        path.metadata().map(|metadata| metadata.len() > 0).unwrap_or(false)
    }
    !nonempty(&root.join(config::CONFIG_RELATIVE))
        && !nonempty(&host::path(root))
        && !nonempty(&root.join(crate::secrets::SECRETS_REL))
        && !nonempty(&root.join(crate::secrets::SOPS_REL))
        && !nonempty(&root.join(crate::secrets::BUILDER_PUB_REL))
}

/// The host flags an install leaves behind. `fresh` means the durable local
/// files did not exist at entry; `existing` is `None` when the checkout has no
/// `host.toml` yet. Pure, for tests.
fn host_flags(
    fresh: bool,
    existing: Option<HostFlags>,
    tailscale: bool,
    no_tailscale: bool,
    minimal: bool,
    mac_app: bool,
) -> HostFlags {
    // A fresh Mac with standalone Tailscale.app chooses the GUI backend. An
    // explicit existing `tailscaleBackend` always wins; an absent one is the
    // legacy daemon default, upgraded only when this is a Mac install that
    // found Tailscale.app.
    let detected = mac_app.then_some(TailscaleBackend::App);
    if no_tailscale || minimal {
        return HostFlags {
            tailscale: false,
            rex: false,
            tailscale_backend: existing
                .and_then(|flags| flags.tailscale_backend)
                .or(detected),
        };
    }
    match existing {
        // An existing host.toml wins even when local/anix.toml is missing: a
        // partial checkout must not silently re-enable a machine.
        Some(flags) if tailscale => HostFlags {
            tailscale: true,
            rex: flags.rex,
            tailscale_backend: flags.tailscale_backend.or(detected),
        },
        Some(flags) => {
            let mut flags = flags;
            if mac_app && flags.tailscale_backend.is_none() {
                flags.tailscale_backend = Some(TailscaleBackend::App);
            }
            flags
        }
        None if fresh => HostFlags {
            tailscale: true,
            rex: true,
            tailscale_backend: detected,
        },
        None if tailscale => HostFlags {
            tailscale: true,
            rex: false,
            tailscale_backend: detected,
        },
        None => HostFlags {
            tailscale: false,
            rex: false,
            tailscale_backend: detected,
        },
    }
}

fn flags_label(flags: HostFlags) -> String {
    let mut text = format!("tailscale = {}, rex = {}", flags.tailscale, flags.rex);
    if let Some(backend) = flags.tailscale_backend {
        text.push_str(&format!(", backend = {}", backend.as_str()));
    }
    text
}

/// Report the host flags on a dry run and write them otherwise. This runs
/// before `write_config` so an interrupted first install cannot lose them.
fn write_host_flags(ui: &Ui, root: &Path, flags: HostFlags) -> Result<()> {
    let path = host::path(root);
    if ui.dry_run {
        ui.would(&format!("write {}: {}", path.display(), flags_label(flags)));
        return Ok(());
    }
    flags.write(root)?;
    ui.detail(&format!(
        "host flags: {} ({})",
        path.display(),
        flags_label(flags)
    ));
    Ok(())
}

pub(crate) fn current_uid() -> u32 {
    // `id -u` keeps the crate free of libc.
    proc::probe("id", &["-u"])
        .and_then(|value| value.parse().ok())
        .unwrap_or(1)
}

fn is_nixos() -> bool {
    Path::new("/etc/NIXOS").exists()
}

/// What the install plan says it will switch. Pure, for tests.
fn install_platform(os: &str, nixos: bool, host: &str) -> String {
    if os == "macos" {
        "switch amac".to_string()
    } else if nixos {
        format!("switch {host}")
    } else {
        format!("import NixOS-WSL and switch {host}")
    }
}

/// nix-darwin configures the account named by `amac`. Reaching it as another
/// login writes keys into one home and switches the other.
fn mac_user_error(cfg: &Config, current: &str) -> Option<String> {
    (cfg.amac != current).then(|| {
        format!(
            "run as {}, not {}; the amac configuration belongs to that account. Rerun as {}, or set amac = \"{}\" in local/anix.toml",
            cfg.amac, current, cfg.amac, current
        )
    })
}

fn warn_intel(ui: &Ui) {
    if std::env::consts::ARCH != "x86_64" {
        return;
    }
    ui.warn("this Mac is Intel (x86_64). nixpkgs 26.05 is the last release that");
    ui.warn("supports x86_64-darwin, so Nix security updates stop after 2026.");
}

fn configure(ui: &Ui, root: &Path, cfg: &mut Config) -> Result<()> {
    ui.step("configuration");
    ui.detail(&format!("checkout: {}", root.display()));
    ui.detail(&format!("host: {}", crate::probe::host()));

    if ui.dry_run {
        ui.note(&describe(cfg));
        return Ok(());
    }

    if ui.assume_yes {
        // `--yes` writes without a prompt, so the login the import and the
        // provision step accept is checked here.
        config::validate_login(&cfg.anix)?;
        cfg.validate()?;
        ui.detail(&describe(cfg));
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        ui.detail(&describe(cfg));
        bail!(
            "no terminal for the config prompts; rerun with --yes to accept these values, or connect with a tty (ssh -t)"
        );
    }

    // Every value is detected (Windows account, macOS login, project root), so
    // the first question offers the whole set and only a refusal opens the
    // individual prompts.
    ui.detail(&format!("Linux user: {}", cfg.anix));
    ui.detail(&format!("macOS account: {}", cfg.amac));
    ui.detail(&format!("Mac SSH host: {}", cfg.mac_host));
    ui.detail(&format!("project root: {}", cfg.projects_dir));
    let mut edited = false;
    if !ui.ask("Use these values?", true)? {
        edited = true;
        for attempt in 0..3 {
            let anix = ui.ask_text("Linux user", &cfg.anix)?;
            let amac = ui.ask_text("macOS short name", &cfg.amac)?;
            let mac_host = ui.ask_text("Mac SSH host", &cfg.mac_host)?;
            let projects = ui.ask_text("Project root", &cfg.projects_dir)?;
            cfg.anix = anix;
            cfg.amac = amac;
            cfg.mac_host = mac_host;
            cfg.projects_dir = projects;

            if let Err(error) = config::validate_login(&cfg.anix).and_then(|()| cfg.validate()) {
                ui.fail(&format!("{error:#}"));
                if attempt == 2 {
                    return Err(error);
                }
                ui.detail("try again");
                continue;
            }
            break;
        }
    }

    // The Mac identity is the one value the detection cannot prove: amac is
    // configured on the Mac itself, so confirm it even when the rest stands.
    // A run that just typed the values has confirmed it already.
    if !edited
        && !ui.ask(
            &format!("Mac: {} with SSH host {}?", cfg.amac, cfg.mac_host),
            true,
        )?
    {
        cfg.amac = ui.ask_text("macOS short name", &cfg.amac)?;
        cfg.mac_host = ui.ask_text("Mac SSH host", &cfg.mac_host)?;
    }
    config::validate_login(&cfg.anix)?;
    cfg.validate()?;
    ui.detail(&describe(cfg));
    Ok(())
}

fn describe(cfg: &Config) -> String {
    format!(
        "anix = {}, amac = {}, macHost = {}, projectsDir = {}, timeZone = {}",
        cfg.anix, cfg.amac, cfg.mac_host, cfg.projects_dir, cfg.time_zone
    )
}

/// The "type a zone" entry at the end of the time-zone list.
const OTHER_TIME_ZONE: &str = "Other (type a zone)";

/// The detected zone first, then the common list, then the current value when
/// it is not already there, then the "other" choice.
fn time_zone_choices(detected: &str, current: &str) -> Vec<String> {
    let mut choices = vec![detected.to_string()];
    for zone in config::COMMON_TIME_ZONES {
        if !choices.iter().any(|choice| choice == zone) {
            choices.push((*zone).to_string());
        }
    }
    if !choices.iter().any(|choice| choice == current) {
        choices.push(current.to_string());
    }
    choices.push(OTHER_TIME_ZONE.to_string());
    choices
}

/// Where the cursor starts: the configured zone, so a rerun keeps it.
fn default_time_zone_choice(choices: &[String], current: &str) -> usize {
    choices.iter().position(|choice| choice == current).unwrap_or(0)
}

/// The zone an unattended run keeps: a configured value survives, otherwise
/// the detected one is written. Pure, for tests.
fn unattended_time_zone(detected: &str, current: &str, time_zone_set: bool) -> String {
    if time_zone_set {
        current.to_string()
    } else {
        detected.to_string()
    }
}

/// The zone an interactive run proposes: a configured zone wins on a rerun,
/// otherwise the detected one. Pure, for tests.
fn proposed_time_zone(detected: &str, configured: &str, configured_set: bool) -> String {
    if configured_set && !configured.is_empty() {
        configured.to_string()
    } else {
        detected.to_string()
    }
}

/// Confirm the zone detection guessed, or pick another. `--yes` and a run
/// without a terminal keep a configured zone and otherwise take the detected
/// one; `--dry-run` prints only.
fn confirm_time_zone(ui: &Ui, cfg: &mut Config, time_zone_set: bool) -> Result<()> {
    let config::Detection {
        zone: detected,
        unmapped_windows,
    } = config::detect_time_zone_detailed();
    if let Some(raw) = &unmapped_windows {
        ui.warn(&format!(
            "Windows reports the time zone {raw}, which is not in the installer's list; choose {OTHER_TIME_ZONE} to enter it by hand"
        ));
    }
    if ui.dry_run {
        cfg.time_zone = unattended_time_zone(&detected, &cfg.time_zone, time_zone_set);
        ui.would(&format!("confirm time zone {}", cfg.time_zone));
        return Ok(());
    }

    ui.detail("time zone");
    ui.detail(&format!("detected: {detected}"));
    if ui.assume_yes || !std::io::stdin().is_terminal() {
        cfg.time_zone = unattended_time_zone(&detected, &cfg.time_zone, time_zone_set);
        ui.detail(&format!("time zone: {}", cfg.time_zone));
        return Ok(());
    }

    // The configured zone wins on a rerun. Otherwise the detected zone fits
    // almost every first run, so it is the question; only a refusal opens the
    // numbered list, whose cursor still starts at the configured zone.
    let proposed = proposed_time_zone(&detected, &cfg.time_zone, time_zone_set);
    let mut zone = proposed.clone();
    if !ui.ask(&format!("Use {proposed}?"), true)? {
        let choices = time_zone_choices(&detected, &cfg.time_zone);
        let default = default_time_zone_choice(&choices, &cfg.time_zone);
        let labels: Vec<&str> = choices.iter().map(String::as_str).collect();
        let pick = ui.ask_choice("Choose a time zone:", &labels, default)?;
        zone = choices[pick].clone();
        if zone == OTHER_TIME_ZONE {
            zone = ui.ask_text("Time zone", &detected)?;
        }
    }
    if let Err(error) = config::validate_time_zone(&zone) {
        ui.warn(&format!("{error:#}"));
        zone = detected;
    }
    cfg.time_zone = zone;
    ui.detail(&format!("time zone: {}", cfg.time_zone));
    Ok(())
}

pub(crate) fn write_config(ui: &Ui, root: &Path, cfg: &Config) -> Result<()> {
    let path = root.join(config::CONFIG_RELATIVE);
    let body = toml::to_string(cfg).context("could not format the config")?;
    let contents = format!(
        "# Machine configuration for this checkout. Gitignored: never commit or push.\n{body}"
    );

    if fs::read_to_string(&path)
        .map(|old| old == contents)
        .unwrap_or(false)
    {
        ui.detail(&format!("config: {}", path.display()));
        return Ok(());
    }
    if ui.dry_run {
        ui.would(&format!("write {}\n{contents}", path.display()));
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Write beside the target, flush, then rename over it. A crash mid-write
    // must not leave a truncated anix.toml that blocks every later command.
    let temp = path.with_extension("toml.tmp");
    let write = || -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &path)?;
        Ok(())
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    ui.ok(&format!("wrote {}", path.display()));
    Ok(())
}

fn anix(
    ui: &Ui,
    nix: &Nix,
    secrets: &Secrets,
    cfg: &Config,
    no_mac: bool,
    keep_filevault: bool,
    minimal: bool,
) -> Result<u8> {
    ui.step("installing anix");
    ui.detail(&format!("checkout: {}", nix.root.display()));
    ui.detail(&format!(
        "project root: {}; exported to amac over NFS",
        cfg.projects_dir
    ));
    if !nfsd_listed() {
        ui.warn("this kernel does not list nfsd, so the NFS export will not start");
        ui.warn("the Mac mount needs it; check: sudo modprobe nfsd");
    }

    let public = secrets.ensure_personal_key()?;
    secrets.ensure_builder_key()?;
    secrets.ensure_secrets()?;
    secrets.ensure_sops_personal(&public)?;
    secrets.ensure_recovery_key()?;
    ensure_host_key(ui)?;
    ensure_authorized_keys(ui)?;
    if let Err(error) = ensure_windows_authorized_keys(ui) {
        ui.warn(&format!("could not merge Windows SSH keys: {error:#}"));
    }

    switch_anix(ui, nix)?;
    let distro = env::var("WSL_DISTRO_NAME").unwrap_or_else(|_| "NixOS".into());
    crate::windows::ensure_extras(ui, nix.root, &cfg.anix, &distro);
    // The tunnel is optional and `code` may not be installed; the rest of the
    // install must not fail with it.
    if let Err(error) = ensure_code_tunnel(ui) {
        ui.warn(&format!("code tunnel step skipped: {error:#}"));
    }

    if !ui.dry_run && secrets.file().exists() {
        let installed = Path::new("/etc/nix/mac-builder");
        if installed.metadata().map(|m| m.len() > 0).unwrap_or(false) {
            ui.ok("sops is active; builder key installed");
        } else {
            ui.warn("sops did not install /etc/nix/mac-builder; rerun anix rebuild");
        }
    }

    if no_mac {
        ui.hint("Mac phase skipped (--no-mac); run `anix mac` when the Mac is reachable.");
    } else if ui.dry_run {
        ui.hint("would offer to prepare the Mac; run anix mac");
    } else if ui.assume_yes && !has_mac_password(ui, secrets) {
        ui.warn("mac-login-password is empty in local/secrets/secrets.yaml");
        ui.hint("set it in sops, or pass --no-mac to install anix alone");
        ui.hint("skipping the Mac phase; run `anix mac` when the password is stored");
    } else if ui.ask("Prepare the Mac now?", true)? {
        let options = crate::mac::Options {
            no_first_switch: false,
            disable_filevault: !keep_filevault,
            minimal,
        };
        match crate::mac::run(ui, &options) {
            Ok(0) => {}
            Ok(code) => {
                ui.warn(&format!(
                    "anix mac stopped with status {code}; rerun it when the Mac is reachable"
                ));
                return Ok(code);
            }
            Err(error) => {
                ui.warn(&format!("anix mac did not finish: {error:#}"));
                return Ok(1);
            }
        }
    } else {
        ui.hint("next: run `anix mac` from here to prepare the Mac (or `anix apw login`).");
    }
    ui.summary(if ui.dry_run {
        "would install anix"
    } else {
        "installed anix"
    });
    Ok(0)
}

pub fn prepare(ui: &Ui, secrets: &Secrets) -> Result<()> {
    ui.step("preparing keys and secrets");
    let public = secrets.ensure_personal_key()?;
    secrets.ensure_builder_key()?;
    secrets.ensure_sops_personal(&public)?;
    secrets.ensure_secrets()?;
    secrets.ensure_recovery_key()?;
    Ok(())
}

/// The last gate before anything is written: the values, the host flags, and
/// the action this host will take, then one confirmation. `--yes`, `--json`,
/// a dry run, and a run without a terminal never prompt.
fn review(ui: &Ui, cfg: &Config, flags: HostFlags, platform: &str) -> Result<bool> {
    ui.step("plan");
    ui.detail(&format!("host: {}", crate::probe::host()));
    ui.detail(&format!("Linux user: {}", cfg.anix));
    ui.detail(&format!(
        "macOS: {} with SSH host {}",
        cfg.amac, cfg.mac_host
    ));
    ui.detail(&format!("project root: {}", cfg.projects_dir));
    ui.detail(&format!("time zone: {}", cfg.time_zone));
    ui.detail(&flags_label(flags));
    ui.detail(&format!("action: {platform}"));
    if ui.json || ui.assume_yes || ui.dry_run || !std::io::stdin().is_terminal() {
        return Ok(true);
    }
    ui.ask("Proceed with install?", true)
}

fn mac(
    ui: &Ui,
    nix: &Nix,
    secrets: &Secrets,
    cfg: &Config,
    keep_filevault: bool,
    minimal: bool,
) -> Result<u8> {
    ui.step("installing amac");
    ui.detail(&format!("checkout: {}", nix.root.display()));
    ui.detail(&format!(
        "project root: {}; mounted from anix over NFS",
        cfg.projects_dir
    ));

    // A dry run must not need the checkout's keys or the tools, which is the
    // state a fresh Mac is in when the plan is inspected.
    if ui.dry_run {
        ui.would("check the command line tools, prepare keys and secrets, and switch amac");
        ui.summary("would install amac");
        return Ok(0);
    }

    let target_flags = HostFlags::load(nix.root)?;
    if target_flags.uses_tailscale_app() && !crate::tailscale::mac_app_installed() {
        ui.fail("Tailscale.app is not installed");
        ui.hint("install the standalone Tailscale.app from https://tailscale.com/download/mac, then rerun");
        return Ok(3);
    }

    let clt_password = if ui.assume_yes {
        secrets
            .get("mac-login-password")
            .map(|value| value.trim_end_matches('\n').to_string())
            .filter(|value| !value.is_empty())
    } else {
        None
    };
    ensure_clt(ui, clt_password.as_deref())?;

    if gitops::is_checkout(nix.root) {
        if gitops::dirty(nix.root) {
            ui.warn("checkout has local changes; not pulling");
        } else if !ui.dry_run && !gitops::pull_ff(nix.root)? {
            ui.warn("pull failed; using the current checkout");
        }
    }

    ensure_mac_host_key(ui)?;
    ensure_authorized_keys(ui)?;
    // A fresh install is self-contained: generate keys, secrets, and sops on
    // this Mac. An Apple Passwords bootstrap item or a 0600 export is restored
    // when present, but it is optional rather than an install prerequisite.
    if !secrets.personal_key_present() || !secrets.secrets_present() {
        if let Some(bootstrap) = crate::keychain::bootstrap()? {
            secrets.restore_bootstrap(&bootstrap.age_key, bootstrap.bundle.as_deref())?;
            ui.ok("loaded the sops bootstrap");
        }
    }
    let public = secrets.ensure_personal_key()?;
    secrets.ensure_sops_personal(&public)?;
    if !secrets.secrets_present()
        || secrets
            .get("mac-builder-key")
            .map(|value| value.trim().is_empty())
            .unwrap_or(true)
    {
        secrets.ensure_builder_key()?;
    }
    secrets.ensure_secrets()?;
    secrets.ensure_recovery_key()?;
    secrets.restore_builder_key()?;

    if minimal {
        let path = nix.root.join("local/host.toml");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, "tailscale = false\nrex = false\n")?;
        ui.warn("minimal first switch: Tailscale and Rex stay off; enable them after boot");
    }

    if !keep_filevault {
        let mut password = secrets
            .get("mac-login-password")
            .unwrap_or_default()
            .trim_end_matches('\n')
            .to_string();
        if password.is_empty() {
            if ui.assume_yes {
                bail!(
                    "mac-login-password is empty; set it in sops or pass --keep-filevault"
                );
            }
            let entered = ui.ask_secret("Mac login password:")?;
            if entered.is_empty() {
                bail!("a Mac login password is required for auto-login");
            }
            secrets.set_value("mac-login-password", &entered)?;
            password = entered;
        }
        let filevault = std::process::Command::new("fdesetup")
            .arg("status")
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).to_lowercase())
            .unwrap_or_default();
        if filevault.contains("decryption in progress") {
            ui.detail("FileVault decryption is already running; waiting");
            crate::mac::wait_filevault_off(ui)?;
        } else if !filevault.contains("filevault is off.") {
            crate::mac::disable_filevault_local(ui, &password, &cfg.amac)?;
        }
    } else {
        ui.warn("FileVault stays on (--keep-filevault); auto-login will not work");
    }

    if switch_mac(ui, nix)? == SwitchOutcome::RebootScheduled {
        ui.summary("reboot scheduled to finish the Tailscale daemon switch");
        return Ok(0);
    }

    let mac_flags = crate::host::HostFlags::load(nix.root)?;
    if mac_flags.tailscale {
        ui.step("bringing up host Tailscale");
        match crate::tailscale::mac_up(ui, nix.root) {
            Ok(0) => {}
            Ok(code) => ui.warn(&format!(
                "host Tailscale needs attention (status {code}); open Tailscale and rerun `anix tailscale enable`"
            )),
            Err(error) => ui.warn(&format!("host Tailscale did not start: {error:#}")),
        }
    }
    if mac_flags.rex {
        ui.step("repairing Rex after the first switch");
        // anix-cli is a Home Manager package on macOS, not a system package.
        // Prefer the newly switched profile over this process: an upgrade from
        // a CLI that predates `rex` cannot repair with the old binary.
        match mac_cli_after_switch() {
            Some(exe) => match ui.run(&exe.display().to_string(), &["rex", "repair", "--login"]) {
                Ok(ran) if ran.ok() => {}
                Ok(_) => ui.warn("Rex repair did not finish; the login LaunchAgent will retry"),
                Err(error) => {
                    ui.warn(&format!("could not run Rex repair: {error:#}"));
                    ui.warn("the login LaunchAgent will retry");
                }
            },
            None => {
                ui.warn("could not find the switched anix binary");
                ui.warn("the login LaunchAgent will retry Rex repair");
            }
        }
    }

    ui.step("after the switch");
    if ui.ask("Mount the NFS export now?", true)? {
        // Run the CLI's own subcommand: the old `scripts/mount-src` no longer
        // ships with the checkout.
        match env::current_exe() {
            Ok(exe) => {
                let exe = exe.display().to_string();
                // sudo resets the environment, so `ANIX_ROOT` has to be a
                // command-line assignment; the mount then resolves the same
                // checkout even when the caller is in `$HOME`.
                let root = format!("ANIX_ROOT={}", nix.root.display());
                let ran = ui.run("sudo", &[root.as_str(), exe.as_str(), "mount-src"])?;
                if !ran.ok() {
                    ui.warn(
                        "NFS mount failed; run: sudo anix mount-src (the LaunchDaemon retries)",
                    );
                }
            }
            Err(_) => ui.warn("cannot locate this anix binary; run: sudo anix mount-src"),
        }
    }
    ui.summary("installed amac");
    ui.hint("next: `anix doctor` checks the result.");
    Ok(0)
}

fn nfsd_listed() -> bool {
    fs::read_to_string("/proc/filesystems")
        .map(|text| text.split_whitespace().any(|entry| entry == "nfsd"))
        .unwrap_or(false)
}

/// The Mac phase needs the login password to run sudo and FileVault over SSH.
/// An empty value is the fresh `--yes` state, not a usable one.
fn has_mac_password(ui: &Ui, secrets: &Secrets) -> bool {
    if !reads_mac_password(ui.dry_run) {
        return false;
    }
    secrets
        .get("mac-login-password")
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

/// `sops decrypt` must not run under `--dry-run`; treat the password as absent
/// so the Mac step stays a would-do note.
fn reads_mac_password(dry_run: bool) -> bool {
    !dry_run
}

const HOST_KEY: &str = "/etc/ssh/ssh_host_ed25519_key";
const HOST_KEY_PUB: &str = "/etc/ssh/ssh_host_ed25519_key.pub";

/// Derive the public half of an existing host key. The paths are constants:
/// no user input reaches the shell.
const DERIVE_HOST_PUBLIC: &str = "ssh-keygen -y -f /etc/ssh/ssh_host_ed25519_key > /etc/ssh/ssh_host_ed25519_key.pub && chmod 644 /etc/ssh/ssh_host_ed25519_key.pub && chown root:root /etc/ssh/ssh_host_ed25519_key.pub";

fn nonempty(path: &Path) -> bool {
    path.metadata().map(|m| m.len() > 0).unwrap_or(false)
}

/// sops-nix reads the private key, but the CLI reads the public key to name the
/// recipient. Recreate a missing `.pub` instead of leaving the host key without
/// a recipient.
fn ensure_host_public(ui: &Ui, key: &Path, public: &Path) -> Result<()> {
    if nonempty(public) {
        return Ok(());
    }
    if ui.dry_run {
        ui.would(&format!("derive {}", public.display()));
        return Ok(());
    }
    let ran = ui.run("sudo", &["sh", "-c", DERIVE_HOST_PUBLIC])?;
    if !ran.ok() || !nonempty(public) {
        bail!(
            "could not derive {} from {}; run `sudo sh -c '{DERIVE_HOST_PUBLIC}'` and rerun anix install",
            public.display(),
            key.display()
        );
    }
    ui.ok(&format!("derived {}", public.display()));
    Ok(())
}

fn ensure_host_key(ui: &Ui) -> Result<()> {
    let key = Path::new(HOST_KEY);
    let public = Path::new(HOST_KEY_PUB);
    if nonempty(key) {
        ensure_host_public(ui, key, public)?;
        ui.detail(&format!("host key: {}", key.display()));
        return Ok(());
    }
    if ui.dry_run {
        ui.would(&format!("generate {}", key.display()));
        return Ok(());
    }
    let ran = ui.run(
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
    if !ran.ok() {
        let status = match ran.code() {
            Some(code) => format!("status {code}"),
            None => "killed by a signal".to_string(),
        };
        bail!(
            "ssh-keygen could not create {} ({status}); the switch needs it as the sops host recipient",
            key.display()
        );
    }
    if !nonempty(key) {
        bail!(
            "ssh-keygen reported success but {} is missing or empty",
            key.display()
        );
    }
    ui.ok(&format!("generated {}", key.display()));
    Ok(())
}


/// The host key as an error names it: its SSH fingerprint and public path.
fn host_key_label() -> String {
    let path = crate::secrets::host_key_pub();
    fs::read_to_string(&path)
        .ok()
        .and_then(|public| key_fingerprint(public.trim()))
        .map(|fingerprint| format!("{fingerprint} ({})", path.display()))
        .unwrap_or_else(|| path.display().to_string())
}

/// Whether the encrypted file needs the host recipient.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum HostRecipient {
    /// The encrypted file lists the recipient.
    Present,
    /// The recipient is known but the file does not list it.
    Absent,
    /// The public key could not be read, so the recipient is unknown, not absent.
    Unknown,
    /// No secrets file: sops is not activated, so there is no recipient to add.
    Inactive,
}

fn host_recipient_state(file_text: Option<&str>, recipient: Option<&str>) -> HostRecipient {
    match (file_text, recipient) {
        (None, _) => HostRecipient::Inactive,
        (Some(_), None) => HostRecipient::Unknown,
        (Some(text), Some(found)) if text.contains(found) => HostRecipient::Present,
        (Some(_), Some(_)) => HostRecipient::Absent,
    }
}

/// The error when a known host recipient is not in the encrypted secrets.
/// `file_text` is `None` when the file does not exist: sops is not activated,
/// so there is no recipient to add.
fn host_recipient_error(
    file_text: Option<&str>,
    recipient: Option<&str>,
    key: &str,
    path: &Path,
) -> Option<String> {
    if host_recipient_state(file_text, recipient) != HostRecipient::Absent {
        return None;
    }
    let found = recipient.unwrap_or_default();
    Some(format!(
        "the host key {key} (sops age recipient {found}) is not a recipient of {}; the switch would fail at sops activation. Run `sops --config local/.sops.yaml updatekeys -y {}` and rerun anix install",
        path.display(),
        path.display()
    ))
}

/// The error when the public key exists only in a form that cannot yield an
/// age recipient.
fn host_public_error(public: &Path) -> String {
    format!(
        "could not read the host public key {}, so the sops age recipient is unknown; run `sudo sh -c '{DERIVE_HOST_PUBLIC}'` and rerun anix install",
        public.display()
    )
}

/// sops activation runs after a long build, so add the host key as a recipient
/// and confirm the encrypted file lists it before switching.
pub(crate) fn ensure_mac_recipient(ui: &Ui, nix: &Nix) -> Result<()> {
    let secrets = Secrets::new(nix);
    let file = secrets.file();
    if !file.exists() {
        return Ok(());
    }
    // A fresh Mac may not have generated its host key yet; without it the
    // recipient is unknown and the switch would fail later at sops activation
    // with no useful cause.
    ensure_mac_host_key(ui)?;
    let Some(recipient) = secrets.host_recipient()? else {
        bail!("{}", host_public_error(&crate::secrets::host_key_pub()));
    };
    if !recipient.starts_with("age1") {
        bail!(
            "the Mac host key produced an invalid age recipient; check the ssh-to-age binary"
        );
    }
    // `anix mac` copies the encrypted file and the Mac host key, but not the
    // personal age key. If this Mac is already a recipient, there is nothing
    // to update and a switch must not demand the personal key. This is the
    // normal `anix install` -> `anix mac` -> `anix rebuild` path.
    let text = fs::read_to_string(&file)?;
    if text.contains(&recipient) {
        ui.detail(&format!("amac recipient: {recipient}"));
        return Ok(());
    }
    let public = secrets.ensure_personal_key().with_context(|| {
        format!(
            "the Mac host key {recipient} is not a recipient of {}; restore the personal age key for these secrets, then rerun",
            file.display()
        )
    })?;
    secrets.ensure_sops_personal(&public)?;
    ui.detail(&format!("amac recipient: {recipient}"));
    secrets.add_recipient("amac", &recipient)?;
    Ok(())
}

pub(crate) fn ensure_host_recipient(ui: &Ui, secrets: &Secrets) -> Result<()> {
    let file = secrets.file();
    let mut text = match fs::read_to_string(&file) {
        Ok(text) if !text.trim().is_empty() => Some(text),
        Ok(_) => {
            // Match `ensure_secrets`: a zero-byte file is an interrupted
            // write, not a file sops can update.
            if !ui.dry_run {
                let target = crate::host::write_target(&file)?;
                match fs::remove_file(&target) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("could not remove {}", target.display()));
                    }
                }
                ui.warn("removed the empty secrets file; sops is not activated");
            }
            None
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", file.display()));
        }
    };
    if text.is_none() {
        if !ui.dry_run {
            ui.detail("no secrets file; sops is not activated and the host key needs no recipient");
        }
        return Ok(());
    }

    let recipient = secrets.host_recipient()?;
    let label = host_key_label();
    let mut state = host_recipient_state(text.as_deref(), recipient.as_deref());
    if state == HostRecipient::Absent {
        let found = recipient.as_deref().unwrap_or_default();
        // A restored secrets file can be missing .sops.yaml or have a
        // zero-byte one. Recreate it from the personal key before add_recipient
        // tries to read it.
        if secrets.config().metadata().map(|m| m.len()).unwrap_or(0) == 0 {
            let public = secrets.ensure_personal_key()?;
            secrets.ensure_sops_personal(&public)?;
        }
        if ui.dry_run {
            // Keep the would-do line; sops is not run.
            secrets.add_recipient("anix", found)?;
        } else if let Err(error) = secrets.add_recipient("anix", found) {
            let state = host_recipient_error(text.as_deref(), Some(found), &label, &file)
                .unwrap_or_else(|| {
                    format!(
                        "the host key {label} is not a recipient of {}",
                        file.display()
                    )
                });
            bail!("{state}\n{error:#}");
        } else {
            text = Some(fs::read_to_string(&file)?);
            state = host_recipient_state(text.as_deref(), recipient.as_deref());
        }
    }

    if !ui.dry_run {
        match state {
            HostRecipient::Absent => {
                let error = host_recipient_error(
                    text.as_deref(),
                    recipient.as_deref(),
                    &label,
                    &file,
                )
                .unwrap_or_else(|| {
                    format!(
                        "the host key {label} is not a recipient of {}",
                        file.display()
                    )
                });
                bail!("{error}");
            }
            HostRecipient::Unknown => bail!("{}", host_public_error(&crate::secrets::host_key_pub())),
            _ => {}
        }
        if state == HostRecipient::Present {
            if let Some(found) = recipient.as_deref() {
                ui.note(&format!("host key is a sops recipient: {found}"));
            }
        }
    }
    Ok(())
}


fn ensure_mac_host_key(ui: &Ui) -> Result<()> {
    let key = Path::new("/etc/ssh/ssh_host_ed25519_key");
    if key.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        return Ok(());
    }
    if ui.dry_run {
        ui.would("generate /etc/ssh/ssh_host_ed25519_key");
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
        ui.would(&format!(
            "offer to add public keys to {}",
            path.display()
        ));
        return Ok(());
    }
    if ui.assume_yes || !std::io::stdin().is_terminal() {
        return Ok(());
    }

    ui.detail("authorized keys");
    ui.detail(&format!("editing {}", path.display()));
    let mut existing = read_authorized_keys(&path)?;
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
            ui.detail("already authorized");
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
        ui.detail("no keys added");
    }
    Ok(())
}

/// Merge the invoking Windows account's SSH public keys into this user's
/// `authorized_keys`. WSL only, and never fatal: a missing drive or an empty
/// profile just leaves the generated key to be added on the next run.
fn ensure_windows_authorized_keys(ui: &Ui) -> Result<()> {
    if !crate::probe::is_wsl() || ui.dry_run {
        return Ok(());
    }
    let Some(home) = env::var_os("HOME") else {
        return Ok(());
    };
    let path = PathBuf::from(home).join(".ssh/authorized_keys");

    // powershell lives in a Windows directory, which the NixOS PATH may not
    // carry; extending it is what makes the profile resolvable.
    if crate::windows::ensure_windows_tools(ui).is_err() {
        ui.detail("could not resolve the Windows profile; skipping SSH key merge");
        return Ok(());
    }
    let profile = crate::windows::powershell(ui, "$env:USERPROFILE")
        .and_then(|windows| crate::windows::to_unix_path(&windows))
        .map(PathBuf::from);
    let profile = match profile {
        Ok(profile) => profile,
        Err(_) => {
            ui.detail("could not resolve the Windows profile; skipping SSH key merge");
            return Ok(());
        }
    };

    let candidates = windows_public_keys(&profile.join(".ssh"));
    if candidates.is_empty() {
        ui.detail("no Windows SSH public keys found; generated key will be added on the next run");
        return Ok(());
    }

    let existing = read_authorized_keys(&path)?;
    let (merged, added) = merge_keys(&existing, &candidates);
    if added == 0 {
        ui.detail("Windows SSH keys already authorized");
        return Ok(());
    }
    write_authorized_keys(&path, &merged)?;
    ui.detail(&format!(
        "merged {added} Windows key(s) into {}",
        path.display()
    ));
    Ok(())
}

/// Read the keys file, where a missing file is an empty one. Any other error
/// is fatal: rewriting an unreadable file would drop the keys it holds.
fn read_authorized_keys(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Every non-empty line of every `*.pub` in one Windows profile's `.ssh`.
/// Other profiles under `C:\Users` are deliberately ignored: only the account
/// invoking the install may authorize keys. An unreadable directory is empty.
fn windows_public_keys(ssh: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    let Ok(files) = fs::read_dir(ssh) else {
        return keys;
    };
    for file in files.flatten() {
        let path = file.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("pub") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            let line = line.trim();
            if !line.is_empty() {
                keys.push(line.to_string());
            }
        }
    }
    keys
}

/// Merge candidate public keys into an `authorized_keys` body. Blank and
/// comment lines are skipped, a key already present (by type and body) is not
/// repeated, and the result keeps one trailing newline. Returns the new body
/// and the number of keys added. Pure, for tests.
fn merge_keys(existing: &str, candidates: &[String]) -> (String, usize) {
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    let mut added = 0;
    for candidate in candidates {
        let key = candidate.trim();
        if key.is_empty() || key.starts_with('#') {
            continue;
        }
        let already = lines.iter().any(|line| {
            let line = line.trim();
            !line.is_empty()
                && !line.starts_with('#')
                && key_material(line) == key_material(key)
        });
        if already {
            continue;
        }
        lines.push(key.to_string());
        added += 1;
    }
    let mut body = lines.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    (body, added)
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
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str(key);
    existing.push('\n');
    write_authorized_keys(path, existing)
}

/// Replace `authorized_keys` in one step: write the whole body to a sibling
/// temp with mode 0600, flush it to disk, then rename it over the target. A
/// failed write or a crash leaves the existing keys untouched, where writing
/// the file in place would truncate them first.
fn write_authorized_keys(path: &Path, body: &str) -> Result<()> {
    let dir = path.parent().context("authorized_keys has no parent")?;
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let temp = dir.join(".authorized_keys.tmp");
    let write = || -> Result<()> {
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
        {
            Ok(file) => file,
            // A crash between the write and the rename leaves one behind.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                fs::remove_file(&temp)?;
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&temp)?
            }
            Err(error) => return Err(error.into()),
        };
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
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

const CLT_TIMEOUT: &str =
    "the command line tools are still missing; finish the installer and rerun anix install";
const CLT_POLL_INTERVAL: Duration = Duration::from_secs(5);
const CLT_POLL_LIMIT: Duration = Duration::from_secs(15 * 60);

/// The unattended `--yes` poll decision. Pure so the timeout is testable
/// without sleeping.
#[derive(Debug, PartialEq, Eq)]
enum CltWait {
    Done,
    Wait,
    Timeout,
}

fn clt_wait_step(elapsed: Duration, installed: bool) -> CltWait {
    if installed {
        CltWait::Done
    } else if elapsed >= CLT_POLL_LIMIT {
        CltWait::Timeout
    } else {
        CltWait::Wait
    }
}

fn clt_installed() -> bool {
    proc::run("xcode-select", &["-p"], crate::proc::Mode::Capture)
        .map(|output| output.success())
        .unwrap_or(false)
}

/// `xcode-select --install` returns at once and the installer runs detached.
/// Wait for the tools so a `--yes` run does not fail straight after starting
/// it.
fn wait_for_clt() -> bool {
    let mut elapsed = Duration::ZERO;
    loop {
        match clt_wait_step(elapsed, clt_installed()) {
            CltWait::Done => return true,
            CltWait::Timeout => return false,
            CltWait::Wait => {
                std::thread::sleep(CLT_POLL_INTERVAL);
                elapsed += CLT_POLL_INTERVAL;
            }
        }
    }
}

fn ensure_clt(ui: &Ui, password: Option<&str>) -> Result<()> {
    if clt_installed() {
        return Ok(());
    }
    if ui.dry_run {
        ui.would("install the Xcode command line tools");
        return Ok(());
    }
    if ui.assume_yes {
        let Some(password) = password else {
            bail!(
                "the command line tools are missing and mac-login-password is empty; set it in sops"
            );
        };
        ui.detail("installing the command line tools with softwareupdate");
        crate::mac::install_clt_local(ui, password)?;
        ui.detail("waiting up to 15 minutes for xcode-select");
        if !wait_for_clt() {
            bail!("{CLT_TIMEOUT}");
        }
        ui.ok("the command line tools are installed");
    } else {
        if !ui.ask("Install the Xcode command line tools now?", true)? {
            bail!("the command line tools are required");
        }
        let _ = ui.run("xcode-select", &["--install"]);
        ui.hint("finish the installer window, then press Enter");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        if !clt_installed() {
            bail!("the command line tools are still missing");
        }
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

/// The unit names in `systemctl --failed` output, one per line.
fn failed_unit_names(failed: &str) -> Vec<String> {
    failed
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

pub(crate) fn switch_anix(ui: &Ui, nix: &Nix) -> Result<()> {
    // Every Linux caller that can create a new secrets file must add the host
    // key before sops-nix activation runs as root. Keep this in the switch so
    // `tailscale key`, `tailscale enable`, and `rex enable` all get it.
    let secrets = Secrets::new(nix);
    ensure_host_recipient(ui, &secrets)?;
    let host = nix.host;
    if ui.dry_run {
        ui.would(&format!(
            "run sudo nixos-rebuild switch --flake {}#{host}",
            nix.flake()
        ));
        return Ok(());
    }
    // The Linux node can only claim its tailnet name once Windows has released
    // it, and the switch can drop an SSH session before any post-switch step
    // runs.
    let windows_named = crate::tailscale::prepare_host_switch(ui, nix.root)?;
    ui.step(&format!("switching {host}"));
    let staged = crate::commands::stage_checkout(nix.root)?;
    let flake = staged.flake(host);
    // `/tmp` is a tmpfs and a from-source build fills it, which shows up
    // as SIGBUS or EIO. `/var/lib/anix-build` and `/var/lib/anix-tmp` are on
    // the root disk, and their parent `/var/lib` is 0755, not world-writable:
    // Nix refuses a build directory whose parent is world-writable, which is
    // why this lives under /var/lib and not `/var/tmp`. Root creates both
    // before the rebuild; TMPDIR keeps nixos-rebuild's own Python temporaries
    // off the tmpfs too.
    let tmp = ui.run("sudo", &["install", "-d", "-m", "700", "/var/lib/anix-tmp"])?;
    if !tmp.ok() {
        bail!("could not create /var/lib/anix-tmp for the Nix build TMPDIR");
    }
    let made = ui.run("sudo", &["install", "-d", "-m", "755", "/var/lib/anix-build"])?;
    if !made.ok() {
        bail!("could not create /var/lib/anix-build for the Nix build directory");
    }
    let log = crate::commands::state_log("install.log");
    let ran = ui.run_log_label(
        "sudo",
        &[
            "env",
            "TMPDIR=/var/lib/anix-tmp",
            "nixos-rebuild",
            "switch",
            "--flake",
            &flake,
            "--option",
            "build-dir",
            "/var/lib/anix-build",
        ],
        &log,
        &format!("rebuilding {host}"),
    )?;
    drop(staged);
    match ran.code() {
        Some(0) => {}
        Some(4) => {
            // Applied, but units failed. Only the WSL image tolerates the
            // units its kernel cannot run; elsewhere a failure is a failure.
            let failed = proc::probe(
                "systemctl",
                &["--failed", "--no-legend", "--no-pager", "--plain"],
            )
            .unwrap_or_default();
            let units = failed_unit_names(&failed);
            let bad: Vec<&str> = units
                .iter()
                .filter(|unit| {
                    let bare = unit.split('.').next().unwrap_or(unit);
                    !wsl_tolerated_unit(bare)
                })
                .map(String::as_str)
                .collect();
            if !crate::probe::is_wsl() || !bad.is_empty() {
                let list = if bad.is_empty() {
                    if units.is_empty() {
                        "unknown".to_string()
                    } else {
                        units.join(" ")
                    }
                } else {
                    bad.join(" ")
                };
                crate::commands::tail_failed(ui, &log);
                bail!(
                    "the switch applied, but these units failed: {list}; fix them and rerun anix rebuild"
                );
            }
            ui.warn(&format!(
                "the switch applied, but these units failed: {}",
                if units.is_empty() {
                    "unknown".to_string()
                } else {
                    units.join(" ")
                }
            ));
            ui.warn("if nfs-server is listed, the WSL kernel has not loaded nfsd");
        }
        Some(code) => {
            crate::commands::tail_failed(ui, &log);
            bail!("the {host} switch failed (status {code})");
        }
        None => {
            crate::commands::tail_failed(ui, &log);
            bail!("the {host} switch was killed");
        }
    }
    // The switch already applied, so every post-switch step only warns. A
    // failed pre-switch Windows pass gets one retry here, before the Linux
    // node tries to claim `anix`; a successful pass needs no second elevated
    // action.
    if !windows_named && HostFlags::load(nix.root).unwrap_or_default().tailscale {
        let _ = crate::tailscale::ensure_windows_node(ui, nix.root);
    }
    crate::tailscale::repair_host_name(ui, nix.root);
    Ok(())
}

fn mac_cli_candidates(prefix: &str, user: &str, home: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = vec![PathBuf::from(format!(
        "{prefix}/etc/profiles/per-user/{user}/bin/anix"
    ))];
    if let Some(home) = home {
        candidates.push(home.join(".nix-profile/bin/anix"));
    }
    candidates
}

fn mac_cli_after_switch() -> Option<PathBuf> {
    let prefix = if env::var_os("ANIX_E2E_SOURCE").is_some() {
        env::var("ANIX_E2E_PROFILE_ROOT").unwrap_or_default()
    } else {
        String::new()
    };
    let home = env::var_os("HOME").map(PathBuf::from);
    if let Some(found) = mac_cli_candidates(&prefix, &config::current_user(), home.as_deref())
        .into_iter()
        .find(|path| path.is_file())
    {
        return Some(found);
    }
    proc::probe("sh", &["-c", "command -v anix"])
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            // The first switch may not have installed the profile and the
            // invoking shell may not have anix on PATH. The running binary is
            // still a usable CLI for the post-switch repair.
            std::env::current_exe()
                .ok()
                .filter(|path| path.is_file())
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SwitchOutcome {
    Done,
    RebootScheduled,
}

pub(crate) fn switch_mac(ui: &Ui, nix: &Nix) -> Result<SwitchOutcome> {
    if ui.dry_run {
        ui.would("run the first or normal darwin-rebuild switch");
        return Ok(SwitchOutcome::Done);
    }
    ensure_mac_recipient(ui, nix)?;
    if crate::tailscale::mac_switch_to_daemon(ui, nix.root)? {
        return Ok(SwitchOutcome::RebootScheduled);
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
        return Ok(SwitchOutcome::Done);
    }

    if env::var_os("SSH_CONNECTION").is_some() {
        crate::mac::first_switch_via_terminal(ui, nix.root)?;
        return Ok(SwitchOutcome::Done);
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

    ui.detail("running the first darwin-rebuild");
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
    Ok(SwitchOutcome::Done)
}

fn ensure_code_tunnel(ui: &Ui) -> Result<()> {
    // A missing `code` is not an install failure: the tunnel is optional, and
    // the systemd unit is a tolerated one.
    if !nix::on_path("code") {
        ui.warn("code is not installed; skipping the optional VS Code tunnel login");
        return Ok(());
    }
    let token = match env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".vscode/cli/token.json"),
        None => return Ok(()),
    };
    if token.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        ui.detail("code tunnel: already logged in");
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
            anix_host: "anix".into(),
            projects_dir: "src".into(),
            time_zone: "Europe/Paris".into(),
        };
        assert_eq!(
            describe(&cfg),
            "anix = winona, amac = winona, macHost = amac, projectsDir = src, timeZone = Europe/Paris"
        );
    }

    #[test]
    fn the_time_zone_list_starts_with_the_detected_zone() {
        let choices = time_zone_choices("America/Chicago", "America/Chicago");
        assert_eq!(choices[0], "America/Chicago");
        assert!(!choices[1..].contains(&"America/Chicago".to_string()));
        assert_eq!(choices.last().unwrap(), OTHER_TIME_ZONE);
        // The detected zone replaces the duplicate in the common list.
        assert_eq!(choices.iter().filter(|zone| *zone == "America/Chicago").count(), 1);
        assert_eq!(default_time_zone_choice(&choices, "America/Chicago"), 0);
        assert!(choices.contains(&"Asia/Tokyo".to_string()));
    }

    #[test]
    fn the_current_zone_is_the_default_and_listed() {
        let choices = time_zone_choices("UTC", "Pacific/Auckland");
        assert_eq!(choices[0], "UTC");
        assert!(choices.contains(&"Pacific/Auckland".to_string()));
        assert_eq!(
            default_time_zone_choice(&choices, "Pacific/Auckland"),
            choices.len() - 2
        );
    }

    #[test]
    fn yes_keeps_a_configured_time_zone() {
        assert_eq!(
            unattended_time_zone("America/Chicago", "Europe/Paris", true),
            "Europe/Paris"
        );
        assert_eq!(
            unattended_time_zone("America/Chicago", "UTC", false),
            "America/Chicago"
        );
    }

    #[test]
    fn an_interactive_rerun_proposes_the_configured_time_zone() {
        assert_eq!(
            proposed_time_zone("America/Chicago", "Europe/Paris", true),
            "Europe/Paris"
        );
        assert_eq!(
            proposed_time_zone("America/Chicago", "Europe/Paris", false),
            "America/Chicago"
        );
        assert_eq!(proposed_time_zone("UTC", "", true), "UTC");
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
    fn install_plan_names_the_host_it_switches() {
        assert_eq!(install_platform("linux", true, "anix"), "switch anix");
        assert_eq!(install_platform("linux", true, "awsl"), "switch awsl");
        assert_eq!(
            install_platform("linux", false, "awsl"),
            "import NixOS-WSL and switch awsl"
        );
        assert_eq!(install_platform("macos", false, "amac"), "switch amac");
    }

    #[test]
    fn a_mac_login_must_match_amac() {
        let mut cfg = Config::default();
        cfg.amac = "winona".into();
        assert_eq!(mac_user_error(&cfg, "winona"), None);
        let error = mac_user_error(&cfg, "someone").unwrap();
        assert!(error.contains("winona"), "{error}");
        assert!(error.contains("someone"), "{error}");
        assert!(error.contains("amac"), "{error}");
    }

    #[test]
    fn failed_units_are_the_first_field() {
        let output = "getty@tty1.service loaded failed failed Getty on tty1\n\nnfs-server.service loaded failed failed NFS server\n";
        assert_eq!(
            failed_unit_names(output),
            vec!["getty@tty1.service", "nfs-server.service"]
        );
        assert!(failed_unit_names("").is_empty());
    }

    #[test]
    fn a_missing_host_recipient_is_an_error() {
        let path = Path::new("/repo/local/secrets/secrets.yaml");
        let key = "SHA256:abc (/etc/ssh/ssh_host_ed25519_key.pub)";
        let recipient = "age1hostkey";

        // No secrets file: sops is not activated, so nothing is missing.
        assert_eq!(host_recipient_state(None, None), HostRecipient::Inactive);
        assert_eq!(host_recipient_error(None, None, key, path), None);

        // Present in the encrypted file: sops can decrypt for this host.
        let listed = "sops:\n  age:\n    - recipient: age1hostkey\n";
        assert_eq!(
            host_recipient_state(Some(listed), Some(recipient)),
            HostRecipient::Present
        );
        assert_eq!(
            host_recipient_error(Some(listed), Some(recipient), key, path),
            None
        );

        // Known but absent: the error names the key, the recipient, and the fix.
        let other = "sops:\n  age:\n    - recipient: age1personal\n";
        assert_eq!(
            host_recipient_state(Some(other), Some(recipient)),
            HostRecipient::Absent
        );
        let error = host_recipient_error(Some(other), Some(recipient), key, path).unwrap();
        assert!(error.contains(recipient), "{error}");
        assert!(error.contains("SHA256:abc"), "{error}");
        assert!(error.contains("secrets.yaml"), "{error}");
        assert!(error.contains("is not a recipient"), "{error}");
        assert!(
            error.contains("sops --config local/.sops.yaml updatekeys"),
            "{error}"
        );
    }

    #[test]
    fn an_unreadable_host_recipient_is_unknown_not_absent() {
        let path = Path::new("/repo/local/secrets/secrets.yaml");
        let key = "SHA256:abc (/etc/ssh/ssh_host_ed25519_key.pub)";
        let public = Path::new("/etc/ssh/ssh_host_ed25519_key.pub");
        let text = "sops: {}\n";

        assert_eq!(
            host_recipient_state(Some(text), None),
            HostRecipient::Unknown
        );
        // An unreadable public key must not be reported as "no recipient".
        assert_eq!(host_recipient_error(Some(text), None, key, path), None);

        let error = host_public_error(public);
        assert!(error.contains("could not read the host public key"), "{error}");
        assert!(error.contains("ssh-keygen -y -f"), "{error}");
        assert!(error.contains("rerun anix install"), "{error}");
    }

    #[test]
    fn a_dry_run_never_reads_the_mac_password() {
        assert!(!reads_mac_password(true));
        assert!(reads_mac_password(false));
    }

    #[test]
    fn the_clt_poll_waits_then_times_out() {
        assert_eq!(clt_wait_step(Duration::ZERO, true), CltWait::Done);
        assert_eq!(clt_wait_step(Duration::ZERO, false), CltWait::Wait);
        assert_eq!(
            clt_wait_step(CLT_POLL_LIMIT - CLT_POLL_INTERVAL, false),
            CltWait::Wait
        );
        assert_eq!(clt_wait_step(CLT_POLL_LIMIT, false), CltWait::Timeout);
        assert_eq!(clt_wait_step(CLT_POLL_LIMIT, true), CltWait::Done);
        assert!(CLT_TIMEOUT.contains("finish the installer and rerun anix install"));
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
    fn configure_refuses_a_login_provision_would_reject() {
        let ui = Ui::new(false, true);
        let root = std::env::temp_dir().join(format!("anix-configure-root-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        for bad in ["root", ""] {
            let mut cfg = Config::default();
            cfg.anix = bad.to_string();
            assert!(configure(&ui, &root, &mut cfg).is_err(), "{bad:?}");
        }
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
    fn merges_windows_keys_without_duplicates() {
        let existing = "# devices\nssh-ed25519 AAAA one\n";
        let candidates = vec![
            "ssh-ed25519 AAAA one".to_string(),
            "  ssh-rsa BBBB two  ".to_string(),
            "".to_string(),
            "# a comment".to_string(),
            "ssh-rsa BBBB two".to_string(),
            "ssh-rsa CCCC three".to_string(),
        ];
        let (merged, added) = merge_keys(existing, &candidates);
        assert_eq!(added, 2);
        assert_eq!(
            merged,
            "# devices\nssh-ed25519 AAAA one\nssh-rsa BBBB two\nssh-rsa CCCC three\n"
        );
        assert!(merged.ends_with('\n'));
    }

    #[test]
    fn merging_into_an_empty_file_keeps_one_trailing_newline() {
        let (merged, added) = merge_keys("", &["ssh-ed25519 AAAA one".to_string()]);
        assert_eq!(added, 1);
        assert_eq!(merged, "ssh-ed25519 AAAA one\n");

        let (empty, added) = merge_keys("", &[]);
        assert_eq!(added, 0);
        assert_eq!(empty, "");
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

    #[test]
    fn a_second_write_keeps_the_first_key() {
        let dir = std::env::temp_dir().join(format!("anix-atomic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(".ssh/authorized_keys");

        let mut first = read_authorized_keys(&path).unwrap();
        append_authorized_key(&path, &mut first, "ssh-ed25519 AAAA one").unwrap();
        let mut second = read_authorized_keys(&path).unwrap();
        append_authorized_key(&path, &mut second, "ssh-rsa BBBB two").unwrap();

        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "ssh-ed25519 AAAA one\nssh-rsa BBBB two\n"
        );
        assert!(
            !path.with_file_name(".authorized_keys.tmp").exists(),
            "the temp file must be renamed away"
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

    #[test]
    fn a_failed_rewrite_leaves_the_keys_alone() {
        let dir = std::env::temp_dir().join(format!("anix-atomic-fail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(".ssh/authorized_keys");
        let mut existing = read_authorized_keys(&path).unwrap();
        append_authorized_key(&path, &mut existing, "ssh-ed25519 AAAA one").unwrap();

        // A directory where the temp file belongs makes every write fail.
        fs::create_dir_all(path.with_file_name(".authorized_keys.tmp")).unwrap();
        assert!(write_authorized_keys(&path, "ssh-ed25519 CCCC three\n").is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "ssh-ed25519 AAAA one\n"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_the_invoking_profile_keys_are_scanned() {
        let dir = std::env::temp_dir().join(format!("anix-win-keys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mine = dir.join("me/.ssh");
        let other = dir.join("other/.ssh");
        fs::create_dir_all(&mine).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(mine.join("id_ed25519.pub"), "ssh-ed25519 AAAA mine\n").unwrap();
        fs::write(other.join("id_ed25519.pub"), "ssh-ed25519 BBBB other\n").unwrap();
        fs::write(mine.join("known_hosts"), "not a key\n").unwrap();

        let keys = windows_public_keys(&mine);
        assert_eq!(keys, vec!["ssh-ed25519 AAAA mine".to_string()]);
        assert!(!keys.iter().any(|key| key.contains("BBBB")));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fresh_install_enables_tailscale_and_rex() {
        assert_eq!(
            host_flags(true, None, false, false, false, false),
            HostFlags {
                tailscale: true,
                rex: true,
                tailscale_backend: None
            }
        );
        // --tailscale does not change a fresh install.
        assert_eq!(
            host_flags(true, None, true, false, false, false),
            HostFlags {
                tailscale: true,
                rex: true,
                tailscale_backend: None
            }
        );
        // --no-tailscale is the CI/scratch branch.
        assert_eq!(
            host_flags(true, None, false, true, false, false),
            HostFlags {
                tailscale: false,
                rex: false,
                tailscale_backend: None
            }
        );
    }

    #[test]
    fn minimal_turns_both_features_off() {
        assert_eq!(
            host_flags(true, None, false, false, true, false),
            HostFlags {
                tailscale: false,
                rex: false,
                tailscale_backend: None
            }
        );
    }

    #[test]
    fn an_existing_checkout_without_host_flags_stays_off() {
        assert_eq!(
            host_flags(false, None, false, false, false, false),
            HostFlags {
                tailscale: false,
                rex: false,
                tailscale_backend: None
            }
        );
        assert_eq!(
            host_flags(false, None, true, false, false, false),
            HostFlags {
                tailscale: true,
                rex: false,
                tailscale_backend: None
            }
        );
    }

    #[test]
    fn a_partial_checkout_with_flags_is_not_re_enabled() {
        let flags = HostFlags {
            tailscale: false,
            rex: false,
            tailscale_backend: None
        };
        assert_eq!(host_flags(true, Some(flags), false, false, false, false), flags);
        assert_eq!(
            host_flags(true, Some(flags), true, false, false, false),
            HostFlags {
                tailscale: true,
                rex: false,
                tailscale_backend: None
            }
        );
    }

    #[test]
    fn fresh_uses_durable_files_not_the_local_directory() {
        let root = std::env::temp_dir().join(format!(
            "anix-cli-fresh-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("local/secrets")).unwrap();
        assert!(fresh_checkout(&root), "an empty local/ is still fresh");
        fs::write(root.join(crate::secrets::SOPS_REL), "x").unwrap();
        assert!(!fresh_checkout(&root), "a sops config marks an existing checkout");
        fs::remove_file(root.join(crate::secrets::SOPS_REL)).unwrap();
        fs::write(root.join(crate::secrets::BUILDER_PUB_REL), "x").unwrap();
        assert!(!fresh_checkout(&root), "a builder public key marks an existing checkout");
        fs::remove_file(root.join(crate::secrets::BUILDER_PUB_REL)).unwrap();
        fs::write(root.join(config::CONFIG_RELATIVE), "anix = \"x\"\n").unwrap();
        assert!(!fresh_checkout(&root), "a config marks an existing checkout");
        fs::remove_file(root.join(config::CONFIG_RELATIVE)).unwrap();
        fs::write(root.join(crate::secrets::SECRETS_REL), "x").unwrap();
        assert!(!fresh_checkout(&root), "secrets mark an existing checkout");
        fs::remove_file(root.join(crate::secrets::SECRETS_REL)).unwrap();
        fs::write(host::path(&root), "tailscale = true\nrex = true\n").unwrap();
        assert!(!fresh_checkout(&root), "host.toml marks an existing checkout");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mac_cli_candidates_try_the_per_user_profile_before_nix_profile() {
        let candidates = mac_cli_candidates("", "winona", Some(Path::new("/Users/winona")));
        assert_eq!(
            candidates,
            vec![
                PathBuf::from("/etc/profiles/per-user/winona/bin/anix"),
                PathBuf::from("/Users/winona/.nix-profile/bin/anix"),
            ]
        );
    }

    #[test]
    fn existing_host_flags_are_preserved_unless_flagged() {
        let flags = HostFlags {
            tailscale: false,
            rex: true,
            tailscale_backend: None
        };
        assert_eq!(host_flags(false, Some(flags), false, false, false, false), flags);
        assert_eq!(
            host_flags(false, Some(flags), true, false, false, false),
            HostFlags {
                tailscale: true,
                rex: true,
                tailscale_backend: None
            }
        );
        assert_eq!(
            host_flags(false, Some(flags), false, true, false, false),
            HostFlags {
                tailscale: false,
                rex: false,
                tailscale_backend: None
            }
        );
    }

    #[test]
    fn a_fresh_mac_with_tailscale_app_selects_the_app_backend() {
        assert_eq!(
            host_flags(true, None, false, false, false, true),
            HostFlags {
                tailscale: true,
                rex: true,
                tailscale_backend: Some(TailscaleBackend::App)
            }
        );
        // Without the app the legacy daemon default stays implicit.
        assert_eq!(
            host_flags(true, None, false, false, false, false),
            HostFlags {
                tailscale: true,
                rex: true,
                tailscale_backend: None
            }
        );
        let existing = HostFlags {
            tailscale: true,
            rex: true,
            tailscale_backend: None
        };
        assert_eq!(
            host_flags(false, Some(existing), false, false, false, true)
                .backend(),
            TailscaleBackend::App
        );
        let daemon = HostFlags {
            tailscale: true,
            rex: true,
            tailscale_backend: Some(TailscaleBackend::Daemon),
        };
        assert_eq!(
            host_flags(false, Some(daemon), false, false, false, true),
            daemon,
            "an explicit daemon backend must win over app detection"
        );
    }
}
