use std::env;
use std::ffi::CString;
use std::fs;
use std::io::{IsTerminal, Read as _, Write as _};
use std::os::raw::{c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::process::Command as ProcessCommand;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use anyhow::{bail, Context, Result};
use clap::{Args as ClapArgs, Subcommand};
use serde_json::{json, Value};

use crate::config;
use crate::host::{self, HostFlags, TailscaleBackend};
use crate::install;
use crate::nix::Nix;
use crate::probe;
use crate::secrets::Secrets;
use crate::ui::Ui;
use crate::windows;

#[derive(Debug, ClapArgs)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Report the host node, MagicDNS, builtin Rex path, and Windows node.
    Status,
    /// Enable host Tailscale and apply the switch.
    Enable,
    /// Disable host Tailscale in local/host.toml only.
    Disable,
    /// Set or rotate the sops tailscale-authkey (WSL may need a restart).
    Key,
}

pub fn run(ui: &Ui, args: &Args) -> Result<u8> {
    if crate::install::current_uid() == 0 {
        if matches!(&args.command, Command::Status) && ui.json {
            status_json_error(1, "run as your user, not root")?;
        } else {
            ui.fail("run as your user, not root");
            ui.hint("sudo writes local/host.toml and the sops key as root");
        }
        return Ok(1);
    }
    match env::consts::OS {
        "linux" => {}
        "macos" => return run_mac(ui, args),
        other => {
            ui.fail(&format!("anix tailscale does not support {other}"));
            return Ok(3);
        }
    }
    match &args.command {
        Command::Status => status(ui),
        Command::Enable => enable(ui),
        Command::Disable => disable(ui),
        Command::Key => key(ui),
    }
}

/// macOS: the app's own CLI, the Homebrew formula, or PATH. No fixed version
/// floor; feature flags are probed instead.
pub(crate) struct MacBin {
    pub program: String,
    pub env: Vec<(&'static str, &'static str)>,
}

pub(crate) const MAC_APP_DIR: &str = "/Applications/Tailscale.app";
pub(crate) const MAC_APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
pub(crate) const MAC_HOMEBREW_ARM: &str = "/opt/homebrew/bin/tailscale";
pub(crate) const MAC_HOMEBREW_INTEL: &str = "/usr/local/bin/tailscale";
pub(crate) const MAC_SYSTEM: &str = "/run/current-system/sw/bin/tailscale";

/// Whether the standalone Tailscale.app bundle is present. The install and
/// transition checks use the bundle directory; command probes still require
/// the bundled CLI to answer `status --json`.
pub(crate) fn mac_app_installed() -> bool {
    Path::new(MAC_APP_DIR).is_dir()
}

fn mac_prefers_app() -> bool {
    checkout()
        .and_then(|root| HostFlags::load(&root).ok())
        .is_some_and(|flags| flags.uses_tailscale_app())
}

fn mac_candidates_for(prefer_app: bool) -> [(&'static str, bool); 4] {
    if prefer_app {
        [
            (MAC_APP, true),
            (MAC_SYSTEM, false),
            (MAC_HOMEBREW_ARM, false),
            (MAC_HOMEBREW_INTEL, false),
        ]
    } else {
        [
            // Daemon mode prefers the nix-darwin CLI; the app is only a
            // fallback when no daemon is installed yet.
            (MAC_SYSTEM, false),
            (MAC_APP, true),
            (MAC_HOMEBREW_ARM, false),
            (MAC_HOMEBREW_INTEL, false),
        ]
    }
}

fn mac_candidates() -> [(&'static str, bool); 4] {
    mac_candidates_for(mac_prefers_app())
}

/// Which candidate to try, given which paths exist. Pure, for tests.
#[cfg(test)]
pub(crate) fn select_mac_candidate(exists: &[bool]) -> Option<usize> {
    exists.iter().position(|present| *present)
}

fn run_mac(ui: &Ui, args: &Args) -> Result<u8> {
    match &args.command {
        Command::Status => mac_status(ui),
        Command::Enable => mac_enable(ui),
        Command::Disable => disable(ui),
        Command::Key => mac_key(ui),
    }
}

fn mac_probe(bin: &MacBin) -> bool {
    let output = ProcessCommand::new(&bin.program)
        .args(["status", "--json"])
        .envs(bin.env.iter().copied())
        .output();
    match output {
        Ok(output) => {
            // A logged-out node can exit non-zero; the JSON and its
            // BackendState are what identify a usable CLI.
            let text = String::from_utf8_lossy(&output.stdout);
            serde_json::from_str::<Value>(&text)
                .map(|value| value.get("BackendState").is_some())
                .unwrap_or(false)
        }
        _ => false,
    }
}

fn mac_bin() -> Result<MacBin> {
    for (path, app_cli) in mac_candidates() {
        if !Path::new(path).is_file() {
            continue;
        }
        let bin = MacBin {
            program: path.to_string(),
            env: if app_cli {
                vec![("TAILSCALE_BE_CLI", "1")]
            } else {
                Vec::new()
            },
        };
        if mac_probe(&bin) {
            return Ok(bin);
        }
    }
    if crate::nix::on_path("tailscale") {
        let bin = MacBin {
            program: "tailscale".to_string(),
            env: Vec::new(),
        };
        if mac_probe(&bin) {
            return Ok(bin);
        }
    }
    bail!(
        "Tailscale CLI is missing or cannot report BackendState; install/update via `anix tailscale enable` or the host switch"
    )
}

/// pflag prints `--auth-key` but not `--auth-key=file`; the description must
/// mention `file:` separately. Old builds used `--authkey`.
pub(crate) fn up_help_ok(help: &str) -> bool {
    let help = help.to_ascii_lowercase();
    (help.contains("--auth-key") || help.contains("--authkey")) && help.contains("file:")
}

pub(crate) fn set_help_ok(help: &str) -> bool {
    help.contains("--hostname")
}

fn check_mac_features(ui: &Ui, bin: &MacBin) -> Result<()> {
    let up = ui.capture_env(&bin.program, &["up", "--help"], &bin.env)?;
    let up_text = format!("{}\n{}", up.stdout, up.stderr);
    if !up_help_ok(&up_text) {
        bail!("this Tailscale CLI cannot read `--auth-key=file:`; update it via the host switch");
    }
    let set = ui.capture_env(&bin.program, &["set", "--help"], &bin.env)?;
    let set_text = format!("{}\n{}", set.stdout, set.stderr);
    if !set_help_ok(&set_text) {
        bail!("this Tailscale CLI lacks `tailscale set --hostname`; update it via the host switch");
    }
    Ok(())
}

fn mac_status_with(ui: &Ui, bin: &MacBin) -> Result<Value> {
    let output = ui.capture_env(&bin.program, &["status", "--json"], &bin.env)?;
    let text = output.stdout.trim();
    if text.is_empty() {
        bail!("tailscale status failed: {}", output.stderr.trim());
    }
    serde_json::from_str(text).context("could not parse tailscale status")
}

fn mac_status_json(ui: &Ui) -> Result<Value> {
    let bin = mac_bin()?;
    mac_status_with(ui, &bin)
}

fn mac_status(ui: &Ui) -> Result<u8> {
    let Some(root) = checkout() else {
        if ui.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "configured": false,
                    "healthy": false,
                    "exit_code": 3,
                    "error": "no anix checkout",
                }))?
            );
        } else {
            ui.fail("no anix checkout; cannot read local/host.toml");
            ui.hint("run anix install first");
        }
        return Ok(3);
    };
    let flags = match HostFlags::load(&root) {
        Ok(flags) => flags,
        Err(error) => {
            if ui.json {
                status_json_error(3, &format!("{error:#}"))?;
            } else {
                ui.fail(&format!("{error:#}"));
            }
            return Ok(3);
        }
    };
    if !flags.tailscale {
        if ui.json {
            let payload = json!({
                "configured": false,
                "healthy": false,
                "exit_code": 0,
                "backend_state": Value::Null,
                "host": Value::Null,
                "magic_dns_suffix": Value::Null,
                "rex": Value::Null,
                "windows": Value::Null,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            ui.result("host Tailscale: disabled in local/host.toml");
            if flags.rex {
                ui.hint("Rex is enabled and keeps its own tsnet node.");
            }
        }
        return Ok(0);
    }

    if let Err(error) = mac_bin().and_then(|bin| check_mac_features(ui, &bin)) {
        if ui.json {
            status_json_error(3, &format!("{error:#}"))?;
        } else {
            ui.fail(&format!("{error:#}"));
            if mac_installed() {
                ui.hint("Tailscale.app is installed but its CLI is not ready; open Tailscale once, then rerun `anix tailscale status`");
            } else {
                ui.hint("install the standalone Tailscale.app from https://tailscale.com/download/mac, or use the daemon backend");
            }
        }
        return Ok(3);
    }
    let status = match mac_status_json(ui) {
        Ok(status) => status,
        Err(error) => {
            if ui.json {
                status_json_error(3, &format!("{error:#}"))?;
            } else {
                ui.fail(&format!("{error:#}"));
                ui.hint("open Tailscale, finish login, then rerun `anix tailscale status`");
            }
            return Ok(3);
        }
    };
    let summary = summarize(&status);
    let rex = summary.magic_dns_suffix.as_ref().map(|suffix| {
        format!(
            "https://{}",
            crate::rex::rex_peer_dns(&status, suffix, "rex-amac")
        )
    });
    let running = summary.backend_state.as_deref() == Some("Running");
    let identity_ok = host_named(&summary, "amac");
    let magic_ok = summary.magic_dns_suffix.is_some();
    let needs_login = matches!(
        summary.backend_state.as_deref(),
        Some("NeedsLogin") | Some("NeedsMachineAuth")
    );
    let code = if !running {
        if needs_login {
            3
        } else {
            1
        }
    } else if identity_ok && magic_ok {
        0
    } else {
        3
    };

    if ui.json {
        let payload = json!({
            "configured": true,
            "healthy": running && identity_ok && magic_ok,
            "exit_code": code,
            "backend_state": summary.backend_state.clone(),
            "host": {
                "hostname": summary.hostname.clone(),
                "dns_name": summary.dns_name.clone(),
                "identity_ok": identity_ok,
            },
            "magic_dns_suffix": summary.magic_dns_suffix.clone(),
            "magic_dns_ok": magic_ok,
            "rex": {
                "url": rex.clone(),
                "verified": false,
            },
            "windows": summary.windows.as_ref().map(|node| json!({
                "hostname": node.hostname,
                "dns_name": node.dns_name,
                "online": node.online,
            })),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        let base = match (&summary.hostname, &summary.dns_name) {
            (Some(name), Some(dns)) => format!("{name} ({dns})"),
            (Some(name), None) => name.clone(),
            (None, Some(dns)) => dns.clone(),
            (None, None) => "unknown".to_string(),
        };
        let host = if running && !identity_ok {
            format!("{base} (expected amac)")
        } else {
            base
        };
        let status = if running && identity_ok && magic_ok {
            "ok"
        } else if running {
            "action needed"
        } else if needs_login {
            "action needed: log in"
        } else {
            "down"
        };
        let magic = summary
            .magic_dns_suffix
            .clone()
            .unwrap_or_else(|| "not reported".to_string());
        let rex_url = rex
            .clone()
            .unwrap_or_else(|| "unavailable until MagicDNS is reported".to_string());
        let windows = summary
            .windows
            .as_ref()
            .map(|node| {
                format!(
                    "{} ({})",
                    node.hostname,
                    if node.online { "online" } else { "offline" }
                )
            })
            .unwrap_or_else(|| "apc not announced".to_string());
        ui.key_values(&[
            ("Host Tailscale", status.to_string()),
            ("Host node", host),
            (
                "State",
                summary
                    .backend_state
                    .clone()
                    .unwrap_or_else(|| "not reported".to_string()),
            ),
            ("MagicDNS", magic),
            ("Rex", rex_url),
            ("Windows", windows),
        ]);
        if running && !identity_ok {
            ui.hint("rename the node in the tailnet admin console, then rerun anix tailscale enable");
        } else if needs_login {
            ui.hint("run `anix tailscale enable` to log in the host node");
        }
        if !magic_ok {
            ui.hint("enable MagicDNS in the tailnet admin console");
        }
    }

    Ok(code)
}

fn mac_app_bin() -> Result<MacBin> {
    if !Path::new(MAC_APP).is_file() {
        bail!(
            "Tailscale.app is not installed; install the standalone app from https://tailscale.com/download/mac, or use the daemon backend"
        );
    }
    Ok(MacBin {
        program: MAC_APP.to_string(),
        env: vec![("TAILSCALE_BE_CLI", "1")],
    })
}

fn mac_daemon_bin() -> Result<MacBin> {
    let bin = MacBin {
        program: MAC_SYSTEM.to_string(),
        env: Vec::new(),
    };
    if Path::new(MAC_SYSTEM).is_file() && mac_probe(&bin) {
        return Ok(bin);
    }
    bail!("the nix-darwin tailscale daemon is not running; run `anix tailscale enable` or the host switch")
}

/// The app may not have been launched since install, so its CLI has no
/// backend yet. Open it once and retry briefly; keep "not installed" distinct
/// from "installed but not running".
fn mac_app_bin_with_app(ui: &Ui) -> Result<MacBin> {
    let bin = mac_app_bin()?;
    if mac_probe(&bin) {
        return Ok(bin);
    }
    ui.info("Tailscale.app is installed but its CLI is not ready; opening it");
    let _ = ui.run("open", &["-a", "Tailscale"])?;
    for attempt in 0..15 {
        if mac_probe(&bin) {
            return Ok(bin);
        }
        if attempt < 14 {
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    }
    bail!(
        "Tailscale.app is installed but its CLI did not report BackendState; open Tailscale, finish login, then rerun `anix tailscale enable`"
    )
}

fn mac_installed() -> bool {
    Path::new(MAC_APP_DIR).is_dir()
        || mac_candidates()
            .iter()
            .any(|(path, _)| Path::new(path).is_file())
        || crate::nix::on_path("tailscale")
}

fn mac_enable(ui: &Ui) -> Result<u8> {
    let root = require_checkout()?;
    let nix = Nix::new(ui, &root, "amac");
    let mut flags = HostFlags::load(&root)?;
    flags.tailscale = true;
    if flags.tailscale_backend.is_none() && mac_app_installed() {
        flags.tailscale_backend = Some(TailscaleBackend::App);
    }
    // `anix mac` already performed the first switch; the internal env asks for
    // only the node-up half.
    let no_switch = env::var_os("ANIX_TAILSCALE_NO_SWITCH").is_some();
    if ui.dry_run {
        ui.would(&format!(
            "write {}: tailscale = true, rex = {}",
            host::path(&root).display(),
            flags.rex
        ));
        if !no_switch {
            ui.would("switch the host");
        }
        ui.would("open Tailscale if needed, then run `tailscale up --auth-key=file:… --hostname=amac`");
        return Ok(0);
    }
    flags.write(&root)?;
    ui.info(&format!("wrote {}", host::path(&root).display()));
    if !no_switch {
        if install::switch_mac(ui, &nix)? == install::SwitchOutcome::RebootScheduled {
            return Ok(0);
        }
    }
    mac_up(ui, &root)
}

fn mac_rename(ui: &Ui, bin: &MacBin) -> Result<()> {
    if let Err(error) = check_mac_features(ui, bin) {
        bail!("{error:#}");
    }
    let renamed = ui.run_env(&bin.program, &["set", "--hostname=amac"], &bin.env)?;
    if !renamed.ok() {
        bail!("`tailscale set --hostname=amac` failed");
    }
    Ok(())
}

/// After the first host switch, bring the host node up without rewriting
/// `local/host.toml`. `mac.rs` can call this from the post-switch repair.
pub(crate) fn mac_up(ui: &Ui, root: &Path) -> Result<u8> {
    let nix = Nix::new(ui, root, "amac");
    let flags = HostFlags::load(root)?;
    let app_mode = flags.backend() == TailscaleBackend::App;
    if app_mode && !mac_app_installed() {
        ui.fail("Tailscale.app is not installed");
        ui.hint("install the standalone Tailscale.app from https://tailscale.com/download/mac, then rerun `anix tailscale enable`");
        return Ok(3);
    }
    let bin = match if app_mode {
        mac_app_bin_with_app(ui)
    } else {
        mac_daemon_bin()
    } {
        Ok(bin) => bin,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    // `tailscale up` can trip over unrelated accidental-setting drift. If the
    // node is already running, there is nothing to enroll unless the app
    // node still carries another name; then rename it in place.
    if let Ok(status) = mac_status_with(ui, &bin) {
        let summary = summarize(&status);
        if summary.backend_state.as_deref() == Some("Running") {
            if host_named(&summary, "amac") {
                ui.ok("host Tailscale is already running as amac");
                return Ok(0);
            }
            if app_mode {
                if let Err(error) = mac_rename(ui, &bin) {
                    ui.fail(&format!("{error:#}"));
                    return Ok(3);
                }
                ui.info("renamed the Tailscale.app node to amac");
                return verify_mac_identity_with(ui, &bin);
            }
        }
    }
    if let Err(error) = check_mac_features(ui, &bin) {
        ui.fail(&format!("{error:#}"));
        return Ok(3);
    }

    let secrets = Secrets::new(&nix);
    let key = match secrets.tailscale_key() {
        Ok(key) => key,
        Err(_) => {
            ui.warn("no readable tailscale-authkey on the Mac");
            if app_mode {
                ui.hint("open Tailscale.app and log in; the host node is named amac");
                ui.hint("or store a key with `anix tailscale key`, then rerun this command");
            } else {
                ui.hint("run `anix tailscale key` to store the daemon auth key, then rerun this command");
            }
            return Ok(3);
        }
    };
    let keyfile = KeyFile::new(&key)?;
    let auth = format!("--auth-key=file:{}", keyfile.path().display());
    let ran = ui.run_env(
        &bin.program,
        &[
            "up",
            auth.as_str(),
            "--hostname=amac",
            "--accept-dns=true",
            "--accept-routes=false",
        ],
        &bin.env,
    )?;
    // Removed on success, failure, and `?` unwinding; the signal handler covers
    // Ctrl-C and SIGTERM.
    drop(keyfile);
    if !ran.ok() {
        ui.fail("tailscale up failed; check the key, then rerun `anix tailscale enable`");
        return Ok(3);
    }
    verify_mac_identity_with(ui, &bin)
}

fn verify_mac_identity_with(ui: &Ui, bin: &MacBin) -> Result<u8> {
    let mut last: Option<Summary> = None;
    for attempt in 0..5 {
        if let Ok(status) = mac_status_with(ui, bin) {
            let summary = summarize(&status);
            if running_as(&summary, "amac") {
                match (&summary.hostname, &summary.dns_name) {
                    (Some(name), Some(dns)) => {
                        ui.ok(&format!("host Tailscale is up as {name} ({dns})"))
                    }
                    (Some(name), None) => ui.ok(&format!("host Tailscale is up as {name}")),
                    (None, Some(dns)) => ui.ok(&format!("host Tailscale is up as {dns}")),
                    (None, None) => ui.ok("host Tailscale is up as amac"),
                }
                return Ok(0);
            }
            last = Some(summary);
        }
        if attempt < 4 {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    match last {
        Some(summary) => {
            ui.fail(&format!(
                "Tailscale ended on {}, not amac",
                host_label(&summary)
            ));
            ui.hint("delete or rename the other amac node in the tailnet admin console, then rerun anix tailscale enable");
        }
        None => {
            ui.fail("Tailscale did not report its node identity after `tailscale up`");
        }
    }
    Ok(3)
}

fn mac_key(ui: &Ui) -> Result<u8> {
    let root = require_checkout()?;
    let nix = Nix::new(ui, &root, "amac");
    let secrets = Secrets::new(&nix);
    if ui.dry_run {
        ui.would("prompt for a Tailscale auth key, store it, and apply the host switch");
        return Ok(0);
    }
    let flags = HostFlags::load(&root)?;
    // The Mac may hold the same sops bundle and age key as anix, so it can
    // rotate the reusable key too. The switch rewrites /run/secrets and the
    // tailscale-up daemon watches that file.
    secrets.set_tailscale_key()?;
    if flags.tailscale || flags.rex {
        ui.info("applying tailscale-authkey with a host switch");
        if crate::install::switch_mac(ui, &nix)? == crate::install::SwitchOutcome::RebootScheduled {
            ui.ok("stored tailscale-authkey; the daemon switch resumes after the reboot");
            return Ok(0);
        }
        if flags.uses_tailscale_app() {
            ui.ok("stored tailscale-authkey and applied the switch");
            return mac_up(ui, &root);
        }
        ui.ok("stored tailscale-authkey and applied the switch");
    } else {
        ui.ok("stored tailscale-authkey; host Tailscale and Rex are off");
    }
    Ok(0)
}

pub(crate) const MAC_RESUME_PLIST: &str = "/Library/LaunchDaemons/io.anix.tailscale-resume.plist";
pub(crate) const MAC_RESUME_SCRIPT: &str = "/var/db/anix/tailscale-resume.sh";
pub(crate) const MAC_RESUME_STATUS: &str = "/var/db/anix/tailscale-resume.status";
const MAC_RESUME_LABEL: &str = "io.anix.tailscale-resume";

pub(crate) fn mac_flake_attr() -> Result<&'static str> {
    match env::consts::ARCH {
        "aarch64" | "arm64" => Ok("amac"),
        "x86_64" => Ok("amac-intel"),
        other => bail!("unsupported Mac architecture: {other}"),
    }
}

/// The one-shot root daemon that finishes an app -> daemon switch after the
/// reboot. It runs as root before login, applies the switch that enables the
/// nix-darwin tailscale service, waits for the node to come up, then removes
/// its own plist so it cannot rerun.
pub(crate) fn mac_resume_script_content(flake: &str) -> String {
    let flake = crate::ssh::shell_word(flake);
    format!(
        r#"#!/bin/sh
# Generated by anix: finish the Tailscale.app -> daemon switch after reboot.
set -u
status={status}
plist={plist}
log=/var/log/anix-tailscale-resume.log
export PATH=/nix/var/nix/profiles/default/bin:/run/current-system/sw/bin:/usr/bin:/bin:/usr/sbin:/sbin
exec >>"$log" 2>&1
echo "==> anix tailscale resume $(/bin/date)"
mkdir -p /var/db/anix
for f in /etc/nix/nix.conf /etc/nix/nix.custom.conf /etc/bashrc /etc/zshrc /etc/zprofile /etc/shells; do
  if [ -e "$f" ] && [ ! -e "$f.before-nix-darwin" ]; then
    /bin/mv "$f" "$f.before-nix-darwin"
  fi
done
i=0
while [ ! -S /nix/var/nix/daemon-socket/socket ] && [ "$i" -lt 60 ]; do
  i=$((i + 1))
  /bin/sleep 2
done
rb=
for candidate in /run/current-system/sw/bin/darwin-rebuild /nix/var/nix/profiles/system/sw/bin/darwin-rebuild /nix/var/nix/profiles/default/bin/darwin-rebuild; do
  if [ -x "$candidate" ]; then rb=$candidate; break; fi
done
if [ -n "$rb" ]; then
  "$rb" switch --flake {flake}
else
  nix=/nix/var/nix/profiles/default/bin/nix
  if [ ! -x "$nix" ]; then
    echo "neither darwin-rebuild nor nix is available" >&2
    echo failed >"$status"
    exit 1
  fi
  "$nix" --extra-experimental-features 'nix-command flakes' \
    run github:LnL7/nix-darwin/nix-darwin-26.05#darwin-rebuild -- \
    switch --flake {flake}
fi
rc=$?
if [ "$rc" -ne 0 ]; then
  echo "darwin-rebuild failed with status $rc" >&2
  echo failed >"$status"
  exit "$rc"
fi
ts=/run/current-system/sw/bin/tailscale
i=0
while [ "$i" -lt 90 ]; do
  if [ -x "$ts" ] && "$ts" status --json 2>/dev/null | /usr/bin/grep -Eq '"BackendState"[[:space:]]*:[[:space:]]*"Running"'; then
    echo ok >"$status"
    echo "tailscale daemon is running"
    /bin/rm -f "$plist"
    exit 0
  fi
  i=$((i + 1))
  /bin/sleep 2
done
echo "tailscale daemon did not report Running" >&2
echo failed >"$status"
exit 1
"#,
        status = crate::ssh::shell_word(MAC_RESUME_STATUS),
        plist = crate::ssh::shell_word(MAC_RESUME_PLIST),
        flake = flake,
    )
}

pub(crate) fn mac_resume_plist_content() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>/bin/sh</string>
    <string>{script}</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>/var/log/anix-tailscale-resume.log</string>
  <key>StandardErrorPath</key><string>/var/log/anix-tailscale-resume.log</string>
</dict>
</plist>
"#,
        label = MAC_RESUME_LABEL,
        script = MAC_RESUME_SCRIPT,
    )
}

fn mac_install_resume_local(ui: &Ui, flake: &str) -> Result<()> {
    let dir = env::temp_dir().join(format!("anix-resume-{}", crate::ssh::suffix()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let script = dir.join("tailscale-resume.sh");
    let plist = dir.join("tailscale-resume.plist");
    fs::write(&script, mac_resume_script_content(flake))?;
    fs::write(&plist, mac_resume_plist_content())?;
    let script_s = script.display().to_string();
    let plist_s = plist.display().to_string();
    let result = (|| -> Result<()> {
        for args in [
            vec!["/usr/bin/install", "-d", "-m", "755", "/var/db/anix"],
            vec!["/usr/bin/install", "-m", "755", script_s.as_str(), MAC_RESUME_SCRIPT],
            vec![
                "/usr/bin/install", "-m", "644", "-o", "root", "-g", "wheel",
                plist_s.as_str(), MAC_RESUME_PLIST,
            ],
            vec!["/bin/rm", "-f", MAC_RESUME_STATUS],
        ] {
            let ran = ui.run("sudo", &args)?;
            if !ran.ok() {
                bail!("could not install the Tailscale resume daemon");
            }
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&dir);
    result
}

/// Rename the app node out of the way, deactivate its system extension, and
/// remove the bundle. The running extension finishes detaching at reboot.
fn mac_teardown_app_local(ui: &Ui) -> Result<()> {
    let env = [("TAILSCALE_BE_CLI", "1")];
    if Path::new(MAC_APP).is_file() {
        if let Ok(output) = ui.capture_env(MAC_APP, &["status", "--json"], &env) {
            if let Ok(status) = serde_json::from_str::<Value>(output.stdout.trim()) {
                let summary = summarize(&status);
                if summary.backend_state.as_deref() == Some("Running")
                    && !host_named(&summary, "amac-app")
                {
                    let renamed =
                        ui.run_env(MAC_APP, &["set", "--hostname=amac-app"], &env)?;
                    if !renamed.ok() {
                        bail!(
                            "could not rename the Tailscale.app node to amac-app; leaving the app in place"
                        );
                    }
                    ui.info("renamed the Tailscale.app node to amac-app");
                }
            }
        }
        let _ = ui.run_env(MAC_APP, &["configure", "mac-vpn", "uninstall"], &env);
        let _ = ui.run_env(MAC_APP, &["configure", "sysext", "deactivate"], &env);
    }
    let removed = ui.run("sudo", &["/bin/rm", "-rf", MAC_APP_DIR])?;
    if !removed.ok() {
        bail!("could not remove {MAC_APP_DIR}");
    }
    let _ = ui.run("sudo", &["/usr/bin/pkgutil", "--forget", "com.tailscale.ipn.macsys"]);
    let _ = ui.run("sudo", &["/bin/rm", "-f", "/usr/local/bin/tailscale"]);
    // Killing the app drops the tailnet connection, so it comes last.
    let _ = ui.run("pkill", &["-x", "Tailscale"]);
    let _ = ui.run("pkill", &["-f", "io.tailscale.ipn.macsys"]);
    Ok(())
}

/// Automate the app -> daemon backend transition on the Mac itself: verify
/// auto-login (required for a remote reboot), install the one-shot resume
/// daemon, schedule the reboot, then remove and deactivate Tailscale.app.
/// Returns true when a reboot was scheduled and the caller must stop.
pub(crate) fn mac_switch_to_daemon(ui: &Ui, root: &Path) -> Result<bool> {
    if !mac_app_installed() {
        return Ok(false);
    }
    let flags = HostFlags::load(root)?;
    if !flags.uses_tailscale_daemon() {
        return Ok(false);
    }
    if ui.dry_run {
        ui.would("rename the Tailscale.app node to amac-app, remove Tailscale.app, verify auto-login, rebuild and reboot");
        return Ok(true);
    }
    let nix = Nix::new(ui, root, "amac");
    let secrets = Secrets::new(&nix);
    if !secrets.tailscale_key_present() {
        bail!(
            "tailscale-authkey is missing; store one with `anix tailscale key` before switching to the daemon backend"
        );
    }
    let user = crate::config::current_user();
    let password = secrets
        .get("mac-login-password")
        .unwrap_or_default()
        .trim_end_matches('\n')
        .to_string();
    if password.is_empty() {
        bail!("mac-login-password is empty; cannot verify auto-login before rebooting");
    }
    crate::mac::ensure_autologin_local(ui, &user, &password)?;
    let flake = format!("path:{}#{}", root.display(), mac_flake_attr()?);
    mac_install_resume_local(ui, &flake)?;
    let scheduled = ui.run(
        "sudo",
        &[
            "/sbin/shutdown",
            "-r",
            "+1",
            "anix: switching Tailscale to the daemon backend",
        ],
    )?;
    if !scheduled.ok() {
        bail!("could not schedule the reboot; Tailscale.app was left in place");
    }
    if let Err(error) = mac_teardown_app_local(ui) {
        let _ = ui.run("sudo", &["/sbin/shutdown", "-c"]);
        return Err(error).context("removing Tailscale.app failed; reboot cancelled");
    }
    ui.ok("Tailscale.app removed; the Mac reboots in about a minute and the daemon switch resumes on boot");
    Ok(true)
}

fn checkout() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?;
    config::checkout_root(&cwd)
}

fn require_checkout() -> Result<PathBuf> {
    checkout().context("no anix checkout; run anix install first")
}

fn status_json_error(code: u8, error: &str) -> Result<()> {
    let payload = json!({
        "configured": false,
        "healthy": false,
        "backend_state": Value::Null,
        "host": Value::Null,
        "magic_dns_suffix": Value::Null,
        "rex": Value::Null,
        "windows": Value::Null,
        "exit_code": code,
        "error": error,
    });
    println!("{}", serde_json::to_string_pretty(&payload)?);
    Ok(())
}

fn status(ui: &Ui) -> Result<u8> {
    let Some(root) = checkout() else {
        if ui.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "configured": false,
                    "healthy": false,
                    "exit_code": 3,
                    "error": "no anix checkout",
                }))?
            );
        } else {
            ui.fail("no anix checkout; cannot read local/host.toml");
            ui.hint("run anix install first");
        }
        return Ok(3);
    };
    let flags = match HostFlags::load(&root) {
        Ok(flags) => flags,
        Err(error) => {
            if ui.json {
                status_json_error(3, &format!("{error:#}"))?;
            } else {
                ui.fail(&format!("{error:#}"));
            }
            return Ok(3);
        }
    };

    if !flags.tailscale {
        if ui.json {
            let payload = json!({
                "configured": false,
                "healthy": false,
                "exit_code": 0,
                "backend_state": Value::Null,
                "host": Value::Null,
                "magic_dns_suffix": Value::Null,
                "rex": Value::Null,
                "windows": Value::Null,
            });
            println!("{}", serde_json::to_string_pretty(&payload)?);
        } else {
            ui.result("host Tailscale: disabled in local/host.toml");
            if flags.rex {
                ui.hint("Rex is enabled and keeps its own tsnet node.");
            }
        }
        return Ok(0);
    }

    let bin = match bin() {
        Ok(bin) => bin,
        Err(error) => {
            if ui.json {
                status_json_error(3, &format!("{error:#}"))?;
            } else {
                ui.fail(&format!("{error:#}"));
            }
            return Ok(3);
        }
    };
    let output = match ui.capture(&bin, &["status", "--json"]) {
        Ok(output) => output,
        Err(error) => {
            if ui.json {
                status_json_error(1, &format!("{error:#}"))?;
            } else {
                ui.fail(&format!("{error:#}"));
            }
            return Ok(1);
        }
    };
    let text = output.stdout.trim();
    if text.is_empty() {
        if ui.json {
            status_json_error(
                1,
                &format!("tailscale status failed: {}", output.stderr.trim()),
            )?;
        } else {
            ui.fail(&format!(
                "tailscale status failed: {}",
                output.stderr.trim()
            ));
        }
        return Ok(1);
    }
    let status: Value = match serde_json::from_str(text) {
        Ok(status) => status,
        Err(error) => {
            if ui.json {
                status_json_error(1, &format!("could not parse tailscale status: {error}"))?;
            } else {
                ui.fail(&format!("could not parse tailscale status: {error}"));
            }
            return Ok(1);
        }
    };
    let summary = summarize(&status);
    let host_name = probe::host();
    let rex_node = format!("rex-{host_name}");
    let rex = summary.magic_dns_suffix.as_ref().map(|suffix| {
        format!(
            "https://{}",
            crate::rex::rex_peer_dns(&status, suffix, &rex_node)
        )
    });
    let running = summary.backend_state.as_deref() == Some("Running");
    let identity_ok = host_named(&summary, host_name);
    let magic_ok = summary.magic_dns_suffix.is_some();
    let needs_login = matches!(
        summary.backend_state.as_deref(),
        Some("NeedsLogin") | Some("NeedsMachineAuth")
    );
    let code = if !running {
        if needs_login {
            3
        } else {
            1
        }
    } else if identity_ok && magic_ok {
        0
    } else {
        3
    };

    if ui.json {
        let payload = json!({
            "configured": true,
            "healthy": running && identity_ok && magic_ok,
            "exit_code": code,
            "backend_state": summary.backend_state.clone(),
            "host": {
                "hostname": summary.hostname.clone(),
                "dns_name": summary.dns_name.clone(),
                "identity_ok": identity_ok,
            },
            "magic_dns_suffix": summary.magic_dns_suffix.clone(),
            "magic_dns_ok": magic_ok,
            "rex": {
                "url": rex.clone(),
                "verified": false,
            },
            "windows": summary.windows.as_ref().map(|node| json!({
                "hostname": node.hostname,
                "dns_name": node.dns_name,
                "online": node.online,
            })),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        let base = match (&summary.hostname, &summary.dns_name) {
            (Some(name), Some(dns)) => format!("{name} ({dns})"),
            (Some(name), None) => name.clone(),
            (None, Some(dns)) => dns.clone(),
            (None, None) => "unknown".to_string(),
        };
        let host = if running && !identity_ok {
            format!("{base} (expected {host_name})")
        } else {
            base
        };
        let status = if running && identity_ok && magic_ok {
            "ok"
        } else if running {
            "action needed"
        } else if needs_login {
            "action needed: log in"
        } else {
            "down"
        };
        let magic = summary
            .magic_dns_suffix
            .clone()
            .unwrap_or_else(|| "not reported".to_string());
        let rex_url = rex
            .clone()
            .unwrap_or_else(|| "unavailable until MagicDNS is reported".to_string());
        let windows = summary
            .windows
            .as_ref()
            .map(|node| {
                format!(
                    "{} ({})",
                    node.hostname,
                    if node.online { "online" } else { "offline" }
                )
            })
            .unwrap_or_else(|| "apc not announced".to_string());
        ui.key_values(&[
            ("Host Tailscale", status.to_string()),
            ("Host node", host),
            (
                "State",
                summary
                    .backend_state
                    .clone()
                    .unwrap_or_else(|| "not reported".to_string()),
            ),
            ("MagicDNS", magic),
            ("Rex", rex_url),
            ("Windows", windows),
        ]);
        if running && !identity_ok {
            ui.hint("rename the host node in the tailnet admin console, then rerun anix tailscale enable");
        } else if needs_login {
            ui.hint("run `anix tailscale enable` to log in the host node");
        }
        if !magic_ok {
            ui.hint("enable MagicDNS in the tailnet admin console");
        }
    }

    Ok(code)
}

fn enable(ui: &Ui) -> Result<u8> {
    let root = require_checkout()?;
    let host_name = probe::host();
    let nix = Nix::new(ui, &root, host_name);
    let secrets = Secrets::new(&nix);

    if probe::is_wsl() {
        if let Some(code) = wsl_gate(ui, "`anix tailscale enable`")? {
            if !(ui.dry_run && code == 0) {
                return Ok(code);
            }
        }
    }

    // sops-nix declares `tailscale-authkey` as soon as the flag is written, so
    // a secrets file that exists without the key would fail the switch before
    // the post-switch prompt. Check first. An already-running node does not
    // need the key unless the file exists and the next switch would declare
    // the missing secret.
    let already_up = status_json(ui).ok().is_some_and(|status| {
        status
            .get("BackendState")
            .and_then(Value::as_str)
            .is_some_and(|state| state == "Running")
            && host_identity_ok(&status)
    });
    if !already_up || (secrets.file().exists() && !secrets.tailscale_key_present()) {
        secrets.ensure_tailscale_key()?;
    }

    let mut flags = HostFlags::load(&root)?;
    flags.tailscale = true;
    if ui.dry_run {
        ui.would(&format!(
            "write {}: tailscale = true, rex = {}",
            host::path(&root).display(),
            flags.rex
        ));
        ui.would(&format!(
            "switch {host_name} and enroll the host node with the sops key"
        ));
        return Ok(0);
    }
    flags.write(&root)?;
    ui.info(&format!("wrote {}", host::path(&root).display()));

    install::switch_anix(ui, &nix)?;

    // The switch starts tailscaled-autoconnect, which may already have used
    // the key. Give it a bounded window to reach Running before spending the
    // key again; a single-use key makes the second `up` fail.
    if wait_host_running(ui, host_name, 10) {
        ui.ok(&format!("host Tailscale is up as {host_name}"));
        return Ok(0);
    }

    // Only prompt once the node is known not to be running. An existing
    // checkout without sops must still report an already-enrolled host.
    secrets.ensure_tailscale_key()?;
    let key = secrets.tailscale_key()?;
    let bin = bin()?;
    let keyfile = KeyFile::new(&key)?;
    let auth = format!("--auth-key=file:{}", keyfile.path().display());
    let hostname = format!("--hostname={host_name}");
    let operator = format!("--operator={}", config::current_user());
    let ran = ui.run(
        &bin,
        &[
            "up",
            auth.as_str(),
            hostname.as_str(),
            "--accept-dns=true",
            "--accept-routes=false",
            operator.as_str(),
        ],
    )?;
    drop(keyfile);
    if !ran.ok() {
        // A single-use key may have enrolled the node just before `up`
        // returned nonzero. Do not report failure over a running, correctly
        // named node.
        if wait_host_running(ui, host_name, 2) {
            ui.ok(&format!("host Tailscale is up as {host_name}"));
            return Ok(0);
        }
        ui.fail("tailscale up failed");
        ui.hint("check the key, then rerun `anix tailscale enable`");
        return Ok(3);
    }
    let code = verify_host_identity(ui, host_name)?;
    Ok(code)
}

/// Rename the Windows node to `apc` before the Linux switch. The Linux node
/// cannot claim `anix` while Windows still owns it, and the switch may drop
/// the SSH session before any post-switch step runs, so the rename must be
/// already done. No-op outside WSL or with the flag off. The bool is true only
/// when the Windows action reported success, so the caller can skip a second
/// elevated action after the switch.
pub(crate) fn prepare_host_switch(ui: &Ui, root: &Path) -> Result<bool> {
    if ui.dry_run || !probe::is_wsl() {
        return Ok(false);
    }
    if !HostFlags::load(root)?.tailscale {
        return Ok(false);
    }
    ensure_windows_node(ui, root)
}

/// Install or rename the Windows host node `apc`. Warn-only: the Linux node
/// and Rex do not depend on it, and a Windows GUI login is a valid fallback.
/// The bool is true only when the Windows action reported success.
pub(crate) fn ensure_windows_node(ui: &Ui, root: &Path) -> Result<bool> {
    if ui.dry_run || !probe::is_wsl() {
        return Ok(false);
    }
    // The Windows backend needs the tray app to stay connected; the service
    // alone drops to NoState when the local client exits. Start it as the
    // user before the elevated action.
    if let Err(error) = crate::windows::start_tailscale_gui(ui) {
        ui.note(&format!("could not start the Tailscale app on apc: {error:#}"));
    }
    let nix = Nix::new(ui, root, probe::host());
    let secrets = Secrets::new(&nix);
    let keyfile = match secrets.tailscale_key() {
        Ok(key) => match KeyFile::new(&key) {
            Ok(keyfile) => Some(keyfile),
            Err(error) => {
                ui.warn(&format!(
                    "could not stage the Tailscale key for Windows: {error:#}"
                ));
                ui.hint("sign in through the Tailscale app on apc, then rerun");
                None
            }
        },
        Err(_) => None,
    };
    let windows_key = keyfile
        .as_ref()
        .and_then(|keyfile| windows::to_windows_path(keyfile.path()).ok());
    let pairs: Vec<(&str, &str)> = windows_key
        .as_deref()
        .map(|path| vec![("AuthKeyFile", path)])
        .unwrap_or_default();
    match crate::windows::action(ui, root, "Tailscale", &pairs) {
        Ok(true) => Ok(true),
        Ok(false) => {
            ui.warn("Windows Tailscale setup did not finish");
            ui.hint(
                "sign in on apc, or rename the machine in the Tailscale admin console, then rerun `anix tailscale enable`",
            );
            Ok(false)
        }
        Err(error) => {
            ui.warn(&format!("Windows Tailscale setup failed: {error:#}"));
            ui.hint(
                "sign in on apc, or rename the machine in the Tailscale admin console, then rerun `anix tailscale enable`",
            );
            Ok(false)
        }
    }
}

/// After a successful switch, make sure a Running host node owns the exact DNS
/// label `anix`. A collision suffix from an old Windows node needs one `set`
/// to clear; a transitional `Starting`/`NoState` node is polled briefly first,
/// and a node that never reaches Running is skipped because the next login
/// names it. Warn-only: the switch already applied, so nothing here can make
/// the command exit nonzero.
pub(crate) fn repair_host_name(ui: &Ui, root: &Path) {
    if ui.dry_run || !probe::is_wsl() {
        return;
    }
    let host_name = probe::host();
    let flags = match HostFlags::load(root) {
        Ok(flags) => flags,
        Err(error) => {
            ui.warn(&format!(
                "could not read {} after the switch: {error:#}",
                host::path(root).display()
            ));
            return;
        }
    };
    if !flags.tailscale {
        return;
    }
    let mut status = match status_json(ui) {
        Ok(status) => status,
        Err(error) => {
            ui.warn(&format!(
                "could not read the host Tailscale node after the switch: {error:#}"
            ));
            return;
        }
    };
    let mut action = host_name_repair(&status, host_name);
    // A switch can leave the daemon in `Starting`/`NoState` for a moment, but
    // an old collided `{host_name}-1` may already be registered. Poll the
    // transition for up to ~5s before deciding; a node still starting
    // afterwards is treated like any other not-running node.
    for _ in 0..4 {
        if action != HostNameRepair::Wait {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        match status_json(ui) {
            Ok(next) => {
                status = next;
                action = host_name_repair(&status, host_name);
            }
            Err(error) => {
                ui.warn(&format!(
                    "could not read the host Tailscale node after the switch: {error:#}"
                ));
                return;
            }
        }
    }
    match action {
        HostNameRepair::Named => return,
        HostNameRepair::Wait | HostNameRepair::Skipped => {
            let summary = summarize(&status);
            ui.hint(&format!(
                "host Tailscale is not running ({}); skipped the {host_name} name repair",
                summary.backend_state.as_deref().unwrap_or("unknown")
            ));
            return;
        }
        HostNameRepair::Rename => {}
    }
    let bin = match bin() {
        Ok(bin) => bin,
        Err(error) => {
            ui.warn(&format!(
                "could not rename the host Tailscale node: {error:#}"
            ));
            return;
        }
    };
    let before = host_label(&summarize(&status));
    let hostname = format!("--hostname={host_name}");
    let ran = match ui.run(
        &bin,
        &[
            "set",
            hostname.as_str(),
            "--accept-dns=true",
            "--accept-routes=false",
        ],
    ) {
        Ok(ran) => ran,
        Err(error) => {
            ui.warn(&format!(
                "could not run tailscale set to rename {before} to {host_name}: {error:#}"
            ));
            return;
        }
    };
    if !ran.ok() {
        ui.warn(&format!(
            "tailscale set failed while renaming {before} to {host_name}"
        ));
    }
    for attempt in 0..5 {
        if let Ok(status) = status_json(ui) {
            // A daemon that drops during the poll must not be reported up just
            // because its HostName still says `{host_name}`. Success stays
            // silent so a rebuild only reports Tailscale when it needs
            // attention.
            if running_as(&summarize(&status), host_name) {
                return;
            }
        }
        if attempt < 4 {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    let observed = status_json(ui)
        .map(|status| host_label(&summarize(&status)))
        .unwrap_or(before);
    ui.warn(&format!(
        "host Tailscale is still {observed}, not {host_name}"
    ));
    ui.hint("rename the node in the tailnet admin console, then rerun anix tailscale enable");
}

fn running_as(summary: &Summary, wanted: &str) -> bool {
    summary.backend_state.as_deref() == Some("Running") && host_named(summary, wanted)
}

/// Wait for the switch's autoconnect to finish without spending the key again.
fn wait_host_running(ui: &Ui, host: &str, attempts: u32) -> bool {
    for attempt in 0..attempts {
        if let Ok(status) = status_json(ui) {
            if running_as(&summarize(&status), host) {
                return true;
            }
        }
        if attempt + 1 < attempts {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    false
}

/// `tailscale up` returns before the control plane has necessarily applied the
/// new name. Poll briefly, then refuse to report success on a different or
/// still-starting node.
fn verify_host_identity(ui: &Ui, host: &str) -> Result<u8> {
    let mut last: Option<Summary> = None;
    for attempt in 0..5 {
        if let Ok(status) = status_json(ui) {
            let summary = summarize(&status);
            if running_as(&summary, host) {
                ui.ok(&format!("host Tailscale is up as {host}"));
                return Ok(0);
            }
            last = Some(summary);
        }
        if attempt < 4 {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    match last {
        Some(summary) => {
            ui.fail(&format!(
                "Tailscale ended on {}, not {host}",
                host_label(&summary)
            ));
            ui.hint(&format!(
                "delete or rename the old {host} node in the tailnet admin console, then rerun anix tailscale enable"
            ));
        }
        None => {
            ui.fail("Tailscale did not report its node identity after `tailscale up`");
            ui.hint("check `tailscale status`, then rerun anix tailscale enable");
        }
    }
    Ok(3)
}

pub(crate) fn host_identity_ok(status: &Value) -> bool {
    host_identity_named(status, probe::host())
}

pub(crate) fn host_identity_named(status: &Value, host: &str) -> bool {
    host_named(&summarize(status), host)
}

pub(crate) fn host_identity_mac_ok(status: &Value) -> bool {
    host_named(&summarize(status), "amac")
}

/// Host nodes use their exact shared name. Only the Rex tsnet node accepts a
/// numeric collision suffix (`rex-amac-1`), because two Macs may run Rex while
/// only one is expected to own the host node.
fn host_named(summary: &Summary, wanted: &str) -> bool {
    // The tailnet name is the DNS label. On a collision Tailscale can keep
    // `HostName = "amac"` while assigning `DNSName = "amac-1..."`; trusting
    // HostName would hide exactly the collision this check exists for.
    if let Some(label) = summary.dns_name.as_deref().and_then(first_label) {
        return label.eq_ignore_ascii_case(wanted);
    }
    summary
        .hostname
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
}

fn host_label(summary: &Summary) -> String {
    match (&summary.hostname, &summary.dns_name) {
        (Some(name), Some(dns)) => format!("{name} ({dns})"),
        (Some(name), None) => name.clone(),
        (None, Some(dns)) => dns.clone(),
        (None, None) => "an unknown node".to_string(),
    }
}

/// What the post-switch name repair should do with one status. Pure, for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostNameRepair {
    /// Running, but the DNS label is not exactly the host name.
    Rename,
    /// Running under the wanted name; nothing to do.
    Named,
    /// Transitional backend state (`Starting`/`NoState`); poll before deciding.
    Wait,
    /// Not Running and not transitional; the next login owns the name.
    Skipped,
}

fn host_name_repair(status: &Value, host: &str) -> HostNameRepair {
    let summary = summarize(status);
    match summary.backend_state.as_deref() {
        Some("Running") => {
            if host_named(&summary, host) {
                HostNameRepair::Named
            } else {
                HostNameRepair::Rename
            }
        }
        Some("Starting") | Some("NoState") => HostNameRepair::Wait,
        _ => HostNameRepair::Skipped,
    }
}

fn disable(ui: &Ui) -> Result<u8> {
    let root = require_checkout()?;
    let mut flags = HostFlags::load(&root)?;
    flags.tailscale = false;

    if env::var_os("SSH_CONNECTION").is_some() {
        ui.warn("this looks like an SSH session; if you connected over the tailnet, disabling can lock you out");
    }
    if env::consts::OS == "macos" {
        ui.warn("this Mac's SSH and NFS routes use the amac node; keep a local session or disconnect first");
    } else {
        ui.warn(&format!(
            "the Mac NFS mount and host SSH use the {} node; unmount or switch routes first",
            probe::host()
        ));
    }
    ui.hint("Rex is unchanged and stays reachable through its own tsnet node.");

    if ui.dry_run {
        ui.would(&format!(
            "write {}: tailscale = false, rex = {}",
            host::path(&root).display(),
            flags.rex
        ));
        return Ok(0);
    }
    flags.write(&root)?;
    ui.info(&format!("wrote {}", host::path(&root).display()));
    ui.hint("services are not stopped; run the next switch to apply the change.");
    Ok(0)
}

fn key(ui: &Ui) -> Result<u8> {
    let root = require_checkout()?;
    let nix = Nix::new(ui, &root, probe::host());
    let secrets = Secrets::new(&nix);
    if ui.dry_run {
        ui.would("prompt for a Tailscale auth key and store it as tailscale-authkey");
        return Ok(0);
    }
    let flags = HostFlags::load(&root)?;
    // Check the WSL networking gate before consuming the key. The gate needs
    // only host.toml, and a checkpoint run would otherwise spend a single-use
    // key and then prompt for another one on the rerun.
    if probe::is_wsl() && flags.tailscale {
        if let Some(code) = wsl_gate(ui, "`anix tailscale key`")? {
            return Ok(code);
        }
    }
    secrets.set_tailscale_key()?;
    if flags.tailscale || flags.rex {
        // A key stored after a no-key `--yes` install is not wired into the
        // running system until a switch. Apply it now so the documented
        // recovery actually enrolls the nodes; the switch also renames the
        // Windows node and repairs the host name.
        ui.info("applying tailscale-authkey with a host switch");
        install::switch_anix(ui, &nix)?;
        ui.ok("stored tailscale-authkey and applied the switch");
    } else {
        ui.ok("stored tailscale-authkey; host Tailscale and Rex are off");
    }
    Ok(0)
}

/// The host Tailscale binary, for existence checks and the Linux/WSL path.
/// macOS callers that run it must use `mac_status_json`/`mac_bin`, which carry
/// the app CLI's environment.
pub(crate) fn bin() -> Result<String> {
    if env::consts::OS == "macos" {
        return Ok(mac_bin()?.program);
    }
    if crate::nix::on_path("tailscale") {
        Ok("tailscale".to_string())
    } else {
        bail!(
            "tailscale is not on PATH; enable host Tailscale with `anix tailscale enable` and rerun the switch"
        )
    }
}

/// Read the host node's JSON once. Shared with `anix rex` and `anix doctor` so
/// every caller sees the same state.
pub(crate) fn status_json(ui: &Ui) -> Result<Value> {
    if env::consts::OS == "macos" {
        return mac_status_json(ui);
    }
    let bin = bin()?;
    let output = ui.capture(&bin, &["status", "--json"])?;
    let text = output.stdout.trim();
    if text.is_empty() {
        bail!("tailscale status failed: {}", output.stderr.trim());
    }
    serde_json::from_str(text).context("could not parse tailscale status")
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Summary {
    backend_state: Option<String>,
    magic_dns_suffix: Option<String>,
    hostname: Option<String>,
    dns_name: Option<String>,
    windows: Option<WindowsNode>,
}

#[derive(Debug, PartialEq, Eq)]
struct WindowsNode {
    hostname: String,
    dns_name: Option<String>,
    online: bool,
}

fn summarize(status: &Value) -> Summary {
    let backend_state = string(status, "BackendState");
    // The plan only trusts MagicDNS while the backend is running. A stale
    // suffix from a stopped or logged-out daemon must not become a Rex URL.
    let magic_dns_suffix = if backend_state.as_deref() == Some("Running") {
        string(status, "MagicDNSSuffix")
            .map(|suffix| suffix.trim_end_matches('.').to_string())
            .filter(|suffix| !suffix.is_empty())
    } else {
        None
    };
    let own = status.get("Self");
    let hostname = own.and_then(|node| string(node, "HostName"));
    let dns_name = own.and_then(|node| string(node, "DNSName"));
    let windows = status
        .get("Peer")
        .and_then(Value::as_object)
        .and_then(|peers| peers.values().find_map(windows_node));
    Summary {
        backend_state,
        magic_dns_suffix,
        hostname,
        dns_name,
        windows,
    }
}

fn windows_node(node: &Value) -> Option<WindowsNode> {
    let hostname = string(node, "HostName");
    let dns_name = string(node, "DNSName");
    // The DNS label is the identity that gains a collision suffix. Accept the
    // HostName only when no DNS name exists; otherwise `apc-1` must not pass
    // as `apc`.
    let named = match dns_name.as_deref().and_then(first_label) {
        Some(label) => label.eq_ignore_ascii_case("apc"),
        None => hostname
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case("apc")),
    };
    if !named {
        return None;
    }
    Some(WindowsNode {
        hostname: hostname.unwrap_or_else(|| "apc".to_string()),
        dns_name,
        online: node.get("Online").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|text| !text.is_empty())
}

fn first_label(dns_name: &str) -> Option<&str> {
    let name = dns_name.trim_end_matches('.');
    name.split('.').next().filter(|label| !label.is_empty())
}

#[cfg(test)]
fn rex_url(summary: &Summary) -> Option<String> {
    rex_url_named(summary, "rex-anix")
}

#[cfg(test)]
fn rex_url_named(summary: &Summary, host: &str) -> Option<String> {
    summary
        .magic_dns_suffix
        .as_ref()
        .map(|suffix| format!("https://{host}.{suffix}"))
}

/// The current temp key's paths, for the signal handler. `unlink` and `rmdir`
/// are async-signal-safe, so Ctrl-C, a terminal close, and SIGTERM do not
/// strand the key.
static KEY_DIR: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());
static KEY_FILE: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());
static KEY_HOOK: AtomicBool = AtomicBool::new(false);

extern "C" fn cleanup_key(signal: c_int) {
    unsafe {
        let file = KEY_FILE.load(Ordering::SeqCst);
        if !file.is_null() {
            libc::unlink(file);
        }
        let dir = KEY_DIR.load(Ordering::SeqCst);
        if !dir.is_null() {
            libc::rmdir(dir);
        }
        libc::_exit(128 + signal);
    }
}

fn install_key_cleanup() {
    if KEY_HOOK.swap(true, Ordering::SeqCst) {
        return;
    }
    unsafe {
        libc::signal(libc::SIGINT, cleanup_key as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, cleanup_key as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, cleanup_key as *const () as libc::sighandler_t);
    }
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .with_context(|| format!("path contains a NUL: {}", path.display()))
}

/// A random suffix for temp names. `/dev/urandom` keeps the name
/// unguessable; time and pid are only a fallback.
fn random_suffix() -> String {
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        let mut bytes = [0u8; 16];
        if file.read_exact(&mut bytes).is_ok() {
            return bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

fn replace_path(slot: &AtomicPtr<c_char>, path: &Path) -> Result<*mut c_char> {
    let ptr = c_path(path)?.into_raw();
    let old = slot.swap(ptr, Ordering::SeqCst);
    if !old.is_null() {
        unsafe {
            drop(CString::from_raw(old));
        }
    }
    Ok(ptr)
}

/// A Tailscale auth key in a private temp directory. The key content never
/// reaches argv; Drop removes it, and SIGINT/SIGTERM remove it before exiting.
struct KeyFile {
    dir: PathBuf,
    file: PathBuf,
    dir_ptr: *mut c_char,
    file_ptr: *mut c_char,
}

impl KeyFile {
    fn new(key: &str) -> Result<Self> {
        let dir = {
            let mut created = None;
            for _ in 0..8 {
                let candidate = env::temp_dir()
                    .join(format!("anix-tailscale-{}", random_suffix()));
                match fs::DirBuilder::new().mode(0o700).create(&candidate) {
                    Ok(()) => {
                        created = Some(candidate);
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("could not create {}", candidate.display())
                        });
                    }
                }
            }
            created.context("could not create a private Tailscale key directory")?
        };
        let file = dir.join("authkey");
        // Publish both paths before the key is written, so a signal in the
        // window can still remove the file and directory.
        let dir_ptr = replace_path(&KEY_DIR, &dir)?;
        let file_ptr = replace_path(&KEY_FILE, &file)?;
        let value = Self {
            dir,
            file,
            dir_ptr,
            file_ptr,
        };
        install_key_cleanup();
        let mut handle = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&value.file)
            .with_context(|| format!("could not create {}", value.file.display()))?;
        handle.write_all(format!("{}\n", key.trim()).as_bytes())?;
        handle.sync_all()?;
        Ok(value)
    }

    fn path(&self) -> &Path {
        &self.file
    }
}

fn clear_path(slot: &AtomicPtr<c_char>, ptr: *mut c_char) {
    if slot.load(Ordering::SeqCst) != ptr {
        return;
    }
    slot.store(ptr::null_mut(), Ordering::SeqCst);
    unsafe {
        drop(CString::from_raw(ptr));
    }
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
        let _ = fs::remove_dir(&self.dir);
        clear_path(&KEY_DIR, self.dir_ptr);
        clear_path(&KEY_FILE, self.file_ptr);
    }
}

/// Inspect `.wslconfig` before the switch. Returns `Some(code)` when the
/// caller must stop: the file needs a change and the user has to run
/// `wsl --shutdown`, or a dry run only reported it.
pub(crate) fn wsl_gate(ui: &Ui, rerun: &str) -> Result<Option<u8>> {
    if let Err(error) = windows::ensure_windows_tools(ui) {
        if ui.dry_run {
            ui.would("check Windows tools and %USERPROFILE%\\.wslconfig");
            return Ok(Some(0));
        }
        ui.fail(&format!("cannot check .wslconfig: {error:#}"));
        ui.hint("set [wsl2] networkingMode=nat and dnsTunneling=true manually, then run wsl --shutdown");
        return Ok(Some(3));
    }
    let profile = windows::powershell(ui, "$env:USERPROFILE")?;
    let unix = windows::to_unix_path(&profile)?;
    let path = resolve_config_link(&PathBuf::from(unix).join(".wslconfig"));
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
    };
    let (merged, changed) = merge_wslconfig(&text);
    if !changed {
        return Ok(None);
    }

    ui.step("WSL networking");
    // A dry run reports a plan, so it belongs on stderr; a real run keeps this
    // line on stdout as before.
    let notice = format!(
        "{} needs NAT networking and DNS tunneling for Tailscale:",
        path.display()
    );
    if ui.dry_run {
        ui.detail(&notice);
    } else {
        ui.info(&notice);
    }
    if text.lines().any(|line| {
        key_value(line).is_some_and(|(key, value)| {
            key.eq_ignore_ascii_case("networkingMode")
                && value_token(value).eq_ignore_ascii_case("mirrored")
        })
    }) {
        ui.hint("mirrored networking is replaced with nat so Tailscale can reach the host");
    }
    for line in diff_lines(&text, &merged).lines() {
        ui.hint(line);
    }
    if ui.dry_run {
        ui.hint("dry run: .wslconfig not written");
        return Ok(Some(0));
    }
    if !ui.assume_yes {
        if !std::io::stdin().is_terminal() {
            ui.hint("not a terminal; .wslconfig was not changed");
            ui.hint("rerun with --yes, or edit .wslconfig, then run `wsl --shutdown` from Windows");
            return Ok(Some(3));
        }
        if !ui.ask("Write this change to .wslconfig now?", true)? {
            ui.hint("no change written; edit .wslconfig, then run `wsl --shutdown` from Windows");
            return Ok(Some(3));
        }
    }
    if path.exists() {
        let backup = backup_path(&path);
        fs::copy(&path, &backup)
            .with_context(|| format!("could not back up {}", path.display()))?;
        ui.info(&format!("backup: {}", backup.display()));
    }
    write_atomic(&path, &merged)?;
    ui.ok(&format!("wrote {}", path.display()));
    ui.hint(&format!(
        "run `wsl --shutdown` from Windows, start the distro again, then rerun {rerun}"
    ));
    Ok(Some(3))
}

/// Follow a dotfile-managed `.wslconfig` symlink so the read, backup, and
/// rename all touch the target instead of replacing the link with a file.
fn resolve_config_link(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..8 {
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(_) => return current,
        };
        if !metadata.file_type().is_symlink() {
            return current;
        }
        let target = match fs::read_link(&current) {
            Ok(target) => target,
            Err(_) => return current,
        };
        current = if target.is_absolute() {
            target
        } else {
            current
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(target)
        };
    }
    current
}

fn backup_path(path: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    path.with_file_name(format!(
        ".wslconfig.anix-backup-{}-{stamp}",
        std::process::id()
    ))
}

fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let dir = path.parent().context("the config file has no parent")?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp = dir.join(format!(
        ".wslconfig.anix-{}-{stamp}",
        std::process::id()
    ));
    let permissions = fs::metadata(path).ok().map(|metadata| metadata.permissions());
    let write = || -> Result<()> {
        let mut handle = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .with_context(|| format!("could not write {}", temp.display()))?;
        handle.write_all(contents.as_bytes())?;
        if let Some(permissions) = permissions {
            fs::set_permissions(&temp, permissions)?;
        }
        handle.sync_all()?;
        drop(handle);
        fs::rename(&temp, path)?;
        if let Ok(directory) = fs::File::open(dir) {
            let _ = directory.sync_all();
        }
        Ok(())
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temp);
        return Err(error).with_context(|| format!("could not write {}", path.display()));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    text: String,
    ending: String,
}

/// Merge the two keys Tailscale needs into `.wslconfig`, preserving every
/// other key, comment, the BOM, and each line's own ending. Pure, for tests.
fn merge_wslconfig(text: &str) -> (String, bool) {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines = split_lines(text);
    let mut changed = false;

    // WSL's parser uses the last duplicate section, so edit that one.
    let header = lines
        .iter()
        .rposition(|line| section_name(&line.text).as_deref() == Some("wsl2"));
    let header = match header {
        Some(index) => index,
        None => {
            push_line(&mut lines, "[wsl2]", newline);
            changed = true;
            lines.len() - 1
        }
    };

    let mut networking = None;
    for index in header + 1..section_end(&lines, header) {
        if let Some((key, _)) = key_value(&lines[index].text) {
            if key.eq_ignore_ascii_case("networkingMode") {
                networking = Some(index);
            }
        }
    }
    let networking = match networking {
        Some(index) => {
            if key_value(&lines[index].text)
                .is_some_and(|(_, value)| !value_token(value).eq_ignore_ascii_case("nat"))
            {
                lines[index].text = replace_value(&lines[index].text, "nat");
                changed = true;
            }
            index
        }
        None => {
            insert_after(&mut lines, header, "networkingMode=nat", newline);
            changed = true;
            header + 1
        }
    };

    let mut dns = None;
    // `dnsTunneling` may appear before `networkingMode`; scan the whole
    // [wsl2] section so a second key is never added. WSL uses the last
    // duplicate key, so edit the last occurrence.
    for index in header + 1..section_end(&lines, header) {
        if let Some((key, _)) = key_value(&lines[index].text) {
            if key.eq_ignore_ascii_case("dnsTunneling") {
                dns = Some(index);
            }
        }
    }
    if let Some(index) = dns {
        if key_value(&lines[index].text)
            .is_some_and(|(_, value)| !value_token(value).eq_ignore_ascii_case("true"))
        {
            lines[index].text = replace_value(&lines[index].text, "true");
            changed = true;
        }
    }
    if dns.is_none() {
        insert_after(&mut lines, networking, "dnsTunneling=true", newline);
        changed = true;
    }

    (join_lines(&lines), changed)
}

fn split_lines(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        if byte != b'\n' {
            continue;
        }
        let raw = &text[start..index];
        let (content, ending) = match raw.strip_suffix('\r') {
            Some(content) => (content, "\r\n"),
            None => (raw, "\n"),
        };
        lines.push(Line {
            text: content.to_string(),
            ending: ending.to_string(),
        });
        start = index + 1;
    }
    if start < text.len() {
        lines.push(Line {
            text: text[start..].to_string(),
            ending: String::new(),
        });
    }
    lines
}

fn join_lines(lines: &[Line]) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(&line.text);
        out.push_str(&line.ending);
    }
    out
}

fn push_line(lines: &mut Vec<Line>, text: &str, newline: &str) {
    if let Some(last) = lines.last_mut() {
        if last.ending.is_empty() {
            last.ending = newline.to_string();
        }
    }
    lines.push(Line {
        text: text.to_string(),
        ending: String::new(),
    });
}

fn insert_after(lines: &mut Vec<Line>, index: usize, text: &str, newline: &str) {
    let ending = lines[index].ending.clone();
    if ending.is_empty() {
        lines[index].ending = newline.to_string();
        lines.insert(
            index + 1,
            Line {
                text: text.to_string(),
                ending: String::new(),
            },
        );
    } else {
        lines.insert(
            index + 1,
            Line {
                text: text.to_string(),
                ending,
            },
        );
    }
}

fn section_end(lines: &[Line], header: usize) -> usize {
    lines
        .iter()
        .enumerate()
        .skip(header + 1)
        .find(|(_, line)| section_name(&line.text).is_some())
        .map(|(index, _)| index)
        .unwrap_or(lines.len())
}

fn section_name(text: &str) -> Option<String> {
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
    let end = trimmed.find(']')?;
    if !trimmed.starts_with('[') {
        return None;
    }
    let rest = trimmed[end + 1..].trim();
    if !rest.is_empty() && !rest.starts_with('#') && !rest.starts_with(';') {
        return None;
    }
    Some(trimmed[1..end].trim().to_ascii_lowercase())
}

fn key_value(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let trimmed = text.trim_start();
    if trimmed.starts_with('#') || trimmed.starts_with(';') {
        return None;
    }
    let (key, value) = text.split_once('=')?;
    Some((key.trim(), value.trim()))
}

/// The value before an inline `#`/`;` comment, so `nat # managed` compares as
/// `nat` and a second run does not rewrite an identical line.
fn value_token(value: &str) -> &str {
    let end = value
        .find(|character: char| character == '#' || character == ';')
        .unwrap_or(value.len());
    value[..end].trim()
}

fn replace_value(line: &str, value: &str) -> String {
    let (prefix, rest) = line.split_once('=').expect("a key line has '='");
    // Keep the original spacing around `=` and any inline comment after the
    // value. Only the value token changes.
    let after = rest.trim_start();
    let leading = &rest[..rest.len() - after.len()];
    let value_end = after
        .find(|character: char| character.is_whitespace() || character == '#' || character == ';')
        .unwrap_or(after.len());
    let tail = &after[value_end..];
    format!("{prefix}={leading}{value}{tail}")
}

/// A line diff for the prompt. The files are tiny, so an LCS table is fine.
fn diff_lines(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let (n, m) = (a.len(), b.len());
    let mut table = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i][j] = if a[i] == b[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    let mut out = String::from("--- .wslconfig\n+++ .wslconfig (proposed)\n");
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(' ');
            out.push_str(a[i]);
            out.push('\n');
            i += 1;
            j += 1;
        } else if table[i + 1][j] >= table[i][j + 1] {
            out.push('-');
            out.push_str(a[i]);
            out.push('\n');
            i += 1;
        } else {
            out.push('+');
            out.push_str(b[j]);
            out.push('\n');
            j += 1;
        }
    }
    while i < n {
        out.push('-');
        out.push_str(a[i]);
        out.push('\n');
        i += 1;
    }
    while j < m {
        out.push('+');
        out.push_str(b[j]);
        out.push('\n');
        j += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    #[test]
    fn a_symlinked_wslconfig_resolves_to_its_target() {
        let dir = env::temp_dir().join(format!(
            "anix-wslconfig-link-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir(&dir).unwrap();
        let target = dir.join("dotfiles-wslconfig");
        let link = dir.join(".wslconfig");
        fs::write(&target, "[wsl2]\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(resolve_config_link(&link), target);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sigterm_cleans_the_key_file() {
        if env::var_os("ANIX_KEY_CHILD").is_some() {
            let key = KeyFile::new("tskey-test").unwrap();
            println!("KEYDIR={}", key.dir.display());
            std::io::stdout().flush().unwrap();
            unsafe {
                libc::raise(libc::SIGTERM);
            }
            std::thread::sleep(Duration::from_secs(30));
            return;
        }

        let exe = env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args([
                "--exact",
                "tailscale::tests::sigterm_cleans_the_key_file",
                "--nocapture",
            ])
            .env("ANIX_KEY_CHILD", "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut dir = String::new();
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if let Some(path) = line.strip_prefix("KEYDIR=") {
                dir = path.to_string();
                break;
            }
        }
        assert!(!dir.is_empty(), "child did not create a key file");
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert!(!Path::new(&dir).exists(), "{} survived SIGTERM", dir);
    }

    #[test]
    fn an_empty_file_gets_a_wsl2_section() {
        let (text, changed) = merge_wslconfig("");
        assert!(changed);
        assert_eq!(text, "[wsl2]\nnetworkingMode=nat\ndnsTunneling=true");
    }

    #[test]
    fn a_mirrored_file_changes_only_the_two_keys() {
        let old = "[wsl2]\n# keep this\nnetworkingMode=mirrored\ndnsTunneling=false\nvmIdleTimeout=60000\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert!(text.contains("# keep this"), "{text}");
        assert!(text.contains("vmIdleTimeout=60000"), "{text}");
        assert!(text.contains("networkingMode=nat"), "{text}");
        assert!(text.contains("dnsTunneling=true"), "{text}");
        assert!(!text.contains("mirrored"));
    }

    #[test]
    fn nat_and_dns_true_need_no_change() {
        let old = "[wsl2]\nnetworkingMode=nat\ndnsTunneling=true\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(!changed);
        assert_eq!(text, old);
    }

    #[test]
    fn nat_and_dns_true_with_inline_comments_need_no_change() {
        let old = "[wsl2]\nnetworkingMode=nat # managed\ndnsTunneling=true ; managed\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(!changed, "{text}");
        assert_eq!(text, old);
    }

    #[test]
    fn a_comment_without_space_still_survives() {
        let old = "[wsl2]\nnetworkingMode=mirrored#keep\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert!(text.contains("networkingMode=nat#keep"), "{text}");
    }

    #[test]
    fn a_section_header_with_a_comment_is_the_same_section() {
        let old = "[wsl2] # my settings\nnetworkingMode=nat\ndnsTunneling=true\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(!changed, "{text}");
        assert_eq!(text.matches("[wsl2]").count(), 1, "{text}");
    }

    #[test]
    fn the_last_duplicate_section_is_edited() {
        let old = "[wsl2]\nnetworkingMode=nat\ndnsTunneling=true\n[wsl2]\nnetworkingMode=mirrored\ndnsTunneling=false\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert!(text.ends_with("[wsl2]\nnetworkingMode=nat\ndnsTunneling=true\n"), "{text}");
    }

    #[test]
    fn duplicate_keys_edit_the_last_occurrence() {
        let old = "[wsl2]\nnetworkingMode=nat\ndnsTunneling=true\nnetworkingMode=bridged # last\n dnsTunneling = false\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert!(text.contains("networkingMode=bridged") == false, "{text}");
        assert!(text.contains("networkingMode=nat"), "{text}");
        assert!(text.contains(" dnsTunneling = true"), "{text}");
        assert!(!text.contains("dnsTunneling = false"), "{text}");
    }

    #[test]
    fn missing_dns_tunneling_is_added() {
        let old = "[wsl2]\nnetworkingMode=nat\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert_eq!(text, "[wsl2]\nnetworkingMode=nat\ndnsTunneling=true\n");
    }

    #[test]
    fn dns_tunneling_before_networking_is_not_duplicated() {
        let old = "[wsl2]\ndnsTunneling=true\nnetworkingMode=nat\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(!changed, "{text}");
        assert_eq!(text, old);
        assert_eq!(text.matches("dnsTunneling").count(), 1, "{text}");
    }

    #[test]
    fn dns_tunneling_before_networking_is_fixed_in_place() {
        let old = "[wsl2]\ndnsTunneling=false\nnetworkingMode=mirrored\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert!(text.contains("dnsTunneling=true\n"), "{text}");
        assert!(text.contains("networkingMode=nat\n"), "{text}");
        assert_eq!(text.matches("dnsTunneling").count(), 1, "{text}");
    }

    #[test]
    fn an_inline_comment_and_spacing_survive() {
        let old = "[wsl2]\nnetworkingMode = mirrored # keep this\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert!(text.contains("networkingMode = nat # keep this"), "{text}");
        assert!(text.contains("dnsTunneling=true"), "{text}");
    }

    #[test]
    fn a_crlf_file_stays_crlf() {
        let old = "[wsl2]\r\nnetworkingMode=mirrored\r\nother=1\r\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert!(text.contains("networkingMode=nat\r\n"), "{text:?}");
        assert!(text.contains("dnsTunneling=true\r\n"), "{text:?}");
        assert!(!text.contains("\n") || text.contains("\r\n"), "{text:?}");
        assert_eq!(text.matches("\r\n").count(), 4);
    }

    #[test]
    fn a_bom_and_comments_survive() {
        let old = "\u{feff}# top\r\n[wsl2]\r\n# comment\r\nnetworkingMode=mirrored\r\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert!(text.starts_with('\u{feff}'), "{text:?}");
        assert!(text.contains("# top"), "{text:?}");
        assert!(text.contains("# comment"), "{text:?}");
        assert!(text.contains("networkingMode=nat"), "{text:?}");
    }

    #[test]
    fn an_absent_section_is_appended() {
        let old = "[experimental]\nautoMemoryReclaim=gradual\n";
        let (text, changed) = merge_wslconfig(old);
        assert!(changed);
        assert!(text.starts_with(old), "{text:?}");
        assert!(text.contains("[wsl2]\nnetworkingMode=nat\ndnsTunneling=true"), "{text:?}");
    }

    #[test]
    fn the_diff_marks_both_sides() {
        let old = "[wsl2]\nnetworkingMode=mirrored\n";
        let (new, _) = merge_wslconfig(old);
        let diff = diff_lines(old, &new);
        assert!(diff.contains("-networkingMode=mirrored"), "{diff}");
        assert!(diff.contains("+networkingMode=nat"), "{diff}");
        assert!(diff.contains("+dnsTunneling=true"), "{diff}");
    }

    #[test]
    fn summarizes_a_running_tailnet() {
        let json: Value = serde_json::from_str(
            r#"{
                "BackendState": "Running",
                "MagicDNSSuffix": "tailnet.ts.net.",
                "Self": {"HostName": "anix", "DNSName": "anix.tailnet.ts.net."},
                "Peer": {
                    "node1": {"HostName": "apc", "DNSName": "apc.tailnet.ts.net.", "Online": true}
                }
            }"#,
        )
        .unwrap();
        let summary = summarize(&json);
        assert_eq!(summary.backend_state.as_deref(), Some("Running"));
        assert_eq!(summary.magic_dns_suffix.as_deref(), Some("tailnet.ts.net"));
        assert_eq!(summary.hostname.as_deref(), Some("anix"));
        assert_eq!(
            rex_url(&summary).as_deref(),
            Some("https://rex-anix.tailnet.ts.net")
        );
        let windows = summary.windows.unwrap();
        assert_eq!(windows.hostname, "apc");
        assert!(windows.online);
    }

    #[test]
    fn a_down_node_has_no_rex_url() {
        let json: Value =
            serde_json::from_str(r#"{"BackendState": "NeedsLogin", "Self": {"HostName": "anix"}}"#)
                .unwrap();
        let summary = summarize(&json);
        assert_eq!(summary.backend_state.as_deref(), Some("NeedsLogin"));
        assert!(rex_url(&summary).is_none());
        assert!(summary.windows.is_none());
    }

    #[test]
    fn a_dns_first_label_finds_apc() {
        assert_eq!(first_label("apc.tailnet.ts.net."), Some("apc"));
        assert_eq!(first_label("."), None);
    }

    #[test]
    fn host_identity_accepts_name_or_dns_first_label() {
        let by_name = Summary {
            hostname: Some("anix".to_string()),
            ..Summary::default()
        };
        assert!(host_named(&by_name, "anix"));
        let by_dns = Summary {
            dns_name: Some("anix.tailnet.ts.net.".to_string()),
            ..Summary::default()
        };
        assert!(host_named(&by_dns, "anix"));
        let wrong = Summary {
            hostname: Some("anix-1".to_string()),
            dns_name: Some("anix-1.tailnet.ts.net.".to_string()),
            ..Summary::default()
        };
        assert!(!host_named(&wrong, "anix"));
    }

    #[test]
    fn a_running_collided_node_is_renamed() {
        let json: Value = serde_json::from_str(
            r#"{"BackendState": "Running", "Self": {"HostName": "anix", "DNSName": "anix-1.tailnet.ts.net."}}"#,
        )
        .unwrap();
        assert_eq!(host_name_repair(&json, "anix"), HostNameRepair::Rename);
    }

    #[test]
    fn a_running_node_named_anix_needs_no_repair() {
        let json: Value = serde_json::from_str(
            r#"{"BackendState": "Running", "Self": {"HostName": "anix", "DNSName": "anix.tailnet.ts.net."}}"#,
        )
        .unwrap();
        assert_eq!(host_name_repair(&json, "anix"), HostNameRepair::Named);
    }

    #[test]
    fn the_wsl_host_owns_the_awsl_label() {
        let json = json!({
            "BackendState": "Running",
            "Self": {"HostName": "awsl", "DNSName": "awsl.tailnet.ts.net."}
        });
        assert_eq!(host_name_repair(&json, "awsl"), HostNameRepair::Named);
        assert_eq!(host_name_repair(&json, "anix"), HostNameRepair::Rename);
    }

    #[test]
    fn a_node_that_is_not_running_skips_the_repair() {
        let json: Value =
            serde_json::from_str(r#"{"BackendState": "NeedsLogin", "Self": {"HostName": "anix"}}"#)
                .unwrap();
        assert_eq!(host_name_repair(&json, "anix"), HostNameRepair::Skipped);
    }

    #[test]
    fn a_transitional_node_waits_before_the_repair() {
        for state in ["Starting", "NoState"] {
            let json = json!({"BackendState": state, "Self": {"HostName": "anix"}});
            assert_eq!(
                host_name_repair(&json, "anix"),
                HostNameRepair::Wait,
                "{state} must be polled, not skipped"
            );
        }
    }

    #[test]
    fn the_key_file_is_private_and_removed() {
        let keyfile = KeyFile::new("tskey-secret").unwrap();
        let path = keyfile.path().to_path_buf();
        assert!(path.exists());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "tskey-secret\n");
        let dir = keyfile.dir.clone();
        drop(keyfile);
        assert!(!path.exists());
        assert!(!dir.exists());
    }

    #[test]
    fn mac_candidates_prefer_the_selected_backend() {
        let app = mac_candidates_for(true);
        assert_eq!(app[0], (MAC_APP, true));
        assert_eq!(app[1], (MAC_SYSTEM, false));
        let daemon = mac_candidates_for(false);
        assert_eq!(daemon[0], (MAC_SYSTEM, false));
        assert_eq!(daemon[1], (MAC_APP, true));
    }

    #[test]
    fn the_daemon_resume_daemon_switches_and_cleans_up() {
        let script = mac_resume_script_content("path:/Users/winona/.config/anix#amac-intel");
        assert!(script.contains("darwin-rebuild"), "{script}");
        assert!(
            script.contains("switch --flake 'path:/Users/winona/.config/anix#amac-intel'"),
            "{script}"
        );
        assert!(script.contains("rm -f \"$plist\""), "{script}");
        assert!(script.contains("BackendState"), "{script}");
        let plist = mac_resume_plist_content();
        assert!(plist.contains(MAC_RESUME_LABEL), "{plist}");
        assert!(plist.contains(MAC_RESUME_SCRIPT), "{plist}");
        assert!(plist.contains("<key>RunAtLoad</key><true/>"), "{plist}");
    }

    #[test]
    fn mac_binary_precedence_is_system_then_app_then_homebrew() {
        assert_eq!(
            select_mac_candidate(&[true, true, true]),
            Some(0),
            "the daemon CLI wins"
        );
        assert_eq!(select_mac_candidate(&[false, true, true]), Some(1));
        assert_eq!(select_mac_candidate(&[false, false, true]), Some(2));
        assert_eq!(select_mac_candidate(&[false, false, false]), None);
        assert!(MAC_SYSTEM.ends_with("/run/current-system/sw/bin/tailscale"));
        assert!(MAC_APP.ends_with("/Tailscale.app/Contents/MacOS/Tailscale"));
        assert!(MAC_HOMEBREW_ARM.starts_with("/opt/homebrew/"));
        assert!(MAC_HOMEBREW_INTEL.starts_with("/usr/local/"));
    }

    #[test]
    fn up_help_must_accept_a_file_key() {
        let good = "  --auth-key string  path to a file with an auth key; use file:PATH";
        assert!(up_help_ok(good));
        assert!(up_help_ok("  --authkey string  use file:/tmp/key"));
        // pflag prints the flag but not the `=file:` syntax.
        assert!(!up_help_ok("  --auth-key string  auth key"));
        assert!(!up_help_ok("  --hostname string  hostname"));
        assert!(set_help_ok("  --hostname string  set the hostname"));
        assert!(!set_help_ok("  --accept-dns"));
    }

    #[test]
    fn host_identity_is_exact_on_both_platforms() {
        let exact = Summary {
            hostname: Some("amac".to_string()),
            dns_name: Some("amac.tailnet.ts.net.".to_string()),
            ..Summary::default()
        };
        assert!(host_named(&exact, "amac"));
        let suffixed = Summary {
            hostname: Some("amac-1".to_string()),
            dns_name: Some("amac-1.tailnet.ts.net.".to_string()),
            ..Summary::default()
        };
        assert!(!host_named(&suffixed, "amac"));
        let wrong = Summary {
            hostname: Some("anix".to_string()),
            ..Summary::default()
        };
        assert!(!host_named(&wrong, "amac"));
        // Linux keeps the strict `anix` check: `anix-1` is not `anix`.
        let linux_suffixed = Summary {
            hostname: Some("anix-1".to_string()),
            ..Summary::default()
        };
        assert!(!host_named(&linux_suffixed, "anix"));
    }
}
