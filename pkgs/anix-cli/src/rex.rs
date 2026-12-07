use std::env;
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::{Args as ClapArgs, Subcommand};
use serde_json::{json, Value};

use crate::config;
use crate::host::{self, HostFlags};
use crate::install;
use crate::nix::Nix;
use crate::proc::{self, Output};
use crate::secrets::Secrets;
use crate::tailscale;
use crate::ui::{Ran, Ui};

pub(crate) const SOCKET: &str = "/run/rex/server.sock";
pub(crate) const SERVICE: &str = "rex.service";
pub(crate) const DEFAULT_CONFIG: &str = "/etc/rex/init.lua";
pub(crate) const SETTINGS_PATH: &str = "Rex → Settings → Server → Tailscale";
pub(crate) const ENROL_REL: &str = "local/rex-enrol.json";
const REX_ENV: [(&str, &str); 1] = [("REX_AUTOSTART", "0")];
/// The system service writes its machine-local state under `/run/rex`; the
/// CLI must point at the same directory or `hosts` reports an unreachable
/// local half even when `REX_HOME` reaches the shared socket.
const REX_RUNTIME_DIR: &str = "/run/rex";
const HOME_ENV: [(&str, &str); 3] = [
    ("REX_AUTOSTART", "0"),
    ("REX_HOME", SOCKET),
    ("REX_RUNTIME_DIR", REX_RUNTIME_DIR),
];

#[derive(Debug, ClapArgs)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Report Rex and the builtin tsnet state.
    Status,
    /// Print the builtin endpoint and GUI Add Remote Host values.
    Endpoint,
    /// Start the Rex server.
    Start,
    /// Stop the Rex server.
    Stop,
    /// Restart the Rex server.
    Restart,
    /// Read the Rex server log.
    Logs(LogsArgs),
    /// Print the Rex CLI host list, or check it.
    Hosts(HostsArgs),
    /// Check or reload the Rex server config.
    Config(ConfigArgs),
    /// Check Rex, tsnet, groups, and host Tailscale.
    Doctor,
    /// Verify builtin tsnet and report the next step.
    Repair(RepairArgs),
    /// Enable Rex in local/host.toml and switch.
    Enable,
    /// Disable Rex, remove the enrolment record, and remove the macOS agent plists.
    Disable,
}

#[derive(Debug, ClapArgs)]
pub struct LogsArgs {
    /// Follow the journal as it grows.
    #[arg(long)]
    pub follow: bool,
}

#[derive(Debug, ClapArgs)]
pub struct HostsArgs {
    #[command(subcommand)]
    pub command: Option<HostsCommand>,
}

#[derive(Debug, Subcommand)]
pub enum HostsCommand {
    /// Check reachability through the host Tailscale node.
    Check,
}

#[derive(Debug, ClapArgs)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub command: ConfigCommand,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Check a Rex Lua config file.
    Check(ConfigCheckArgs),
    /// Reload the running server's config over the local socket.
    Reload,
}

#[derive(Debug, ClapArgs)]
pub struct ConfigCheckArgs {
    /// Config file to check. Defaults to /etc/rex/init.lua on Linux and ~/.config/rex/init.lua on macOS.
    pub path: Option<String>,
}

#[derive(Debug, ClapArgs)]
pub struct RepairArgs {
    /// Run a runtime `rex server tailscale on`; it is not persisted.
    #[arg(long)]
    pub temporary: bool,

    /// macOS only: open Rex and record a login session.
    #[arg(long, conflicts_with = "retry")]
    pub login: bool,

    /// macOS only: make one retry attempt.
    #[arg(long)]
    pub retry: bool,
}

/// The always-present universal helper inside the app bundle. Intel has no Nix
/// CLI, and `Versions/Current` only appears after the app downloads its server.
pub(crate) const APP_HELPER: &str =
    "/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex";

pub fn run(ui: &Ui, args: &Args) -> Result<u8> {
    if crate::install::current_uid() == 0 {
        if matches!(&args.command, Command::Status) && ui.json {
            status_error_json(1, "run as your user, not root")?;
        } else {
            ui.fail("run as your user, not root");
            ui.hint("sudo writes local/host.toml and the LaunchAgents as root");
        }
        return Ok(1);
    }
    if let Command::Repair(repair) = &args.command {
        if repair.login || repair.retry {
            if env::consts::OS != "macos" {
                ui.fail("usage: `--login` and `--retry` are macOS-only; run one of them on the Mac");
                return Ok(2);
            }
        }
    }
    match env::consts::OS {
        "macos" => return crate::rex_mac::run(ui, args),
        "linux" => {}
        other => {
            ui.fail(&format!("anix rex does not support {other}"));
            return Ok(3);
        }
    }

    match &args.command {
        Command::Status => status(ui),
        Command::Endpoint => endpoint(ui),
        Command::Start => service(ui, "start", false),
        Command::Stop => service(ui, "stop", true),
        Command::Restart => service(ui, "restart", true),
        Command::Logs(options) => logs(ui, options),
        Command::Hosts(options) => hosts(ui, options),
        Command::Config(options) => config(ui, options),
        Command::Doctor => doctor(ui),
        Command::Repair(options) => repair(ui, options),
        Command::Enable => enable(ui),
        Command::Disable => disable(ui),
    }
}

fn checkout() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?;
    config::checkout_root(&cwd)
}

fn require_checkout() -> Result<PathBuf> {
    checkout().context("no anix checkout; run anix install first")
}

fn flags() -> Result<Option<HostFlags>> {
    match checkout() {
        Some(root) => HostFlags::load(&root).map(Some),
        None => Ok(None),
    }
}

pub(crate) fn app_helper() -> PathBuf {
    PathBuf::from(APP_HELPER)
}

/// Rex binary precedence: `ANIX_REX_BIN` when it names a file, `rex` on PATH,
/// then the app bundle helper that only exists on macOS. An explicit
/// `ANIX_REX_BIN` that does not name a file is a hard error, never skipped.
/// Pure, so a test can pin the order without touching the process environment.
pub(crate) fn resolve_rex(
    env_bin: Option<&Path>,
    path_has_rex: bool,
    helper: &Path,
) -> Result<Option<PathBuf>> {
    if let Some(path) = env_bin {
        if path.is_file() {
            return Ok(Some(path.to_path_buf()));
        }
        bail!(
            "ANIX_REX_BIN={} is not a file; run the host switch or `anix rex enable`",
            path.display()
        );
    }
    if path_has_rex {
        return Ok(Some(PathBuf::from("rex")));
    }
    // Present only on macOS in practice; keeping the check platform-free makes
    // the precedence testable everywhere.
    if helper.is_file() {
        return Ok(Some(helper.to_path_buf()));
    }
    Ok(None)
}

pub(crate) fn bin() -> Result<String> {
    let env_bin = env::var_os("ANIX_REX_BIN").map(PathBuf::from);
    let helper = app_helper();
    match resolve_rex(env_bin.as_deref(), crate::nix::on_path("rex"), &helper)? {
        Some(path) => Ok(path.display().to_string()),
        None => bail!(
            "rex is not on PATH and {} is missing; run the host switch or `anix rex enable`",
            helper.display()
        ),
    }
}

struct Rex<'a> {
    ui: &'a Ui,
    program: String,
}

impl<'a> Rex<'a> {
    fn new(ui: &'a Ui) -> Result<Self> {
        Ok(Self {
            ui,
            program: bin()?,
        })
    }

    fn args(&self, tail: &[&str]) -> Vec<String> {
        let mut args = vec![
            "-S".to_string(),
            SOCKET.to_string(),
            "--autostart=false".to_string(),
        ];
        args.extend(tail.iter().map(|arg| arg.to_string()));
        args
    }

    fn capture(&self, tail: &[&str]) -> Result<Output> {
        let args = self.args(tail);
        self.ui.capture_env(&self.program, &args, &REX_ENV)
    }

    fn run(&self, tail: &[&str]) -> Result<Ran> {
        let args = self.args(tail);
        self.ui.run_env(&self.program, &args, &REX_ENV)
    }

    fn capture_target(&self, target: &str, tail: &[&str]) -> Result<Output> {
        let mut args = vec![
            "-S".to_string(),
            target.to_string(),
            "--autostart=false".to_string(),
        ];
        args.extend(tail.iter().map(|arg| arg.to_string()));
        self.ui.capture_env(&self.program, &args, &REX_ENV)
    }

    fn home_args(&self, tail: &[&str]) -> Vec<String> {
        let mut args = vec!["--autostart=false".to_string()];
        args.extend(tail.iter().map(|arg| arg.to_string()));
        args
    }

    fn home_capture(&self, tail: &[&str]) -> Result<Output> {
        let args = self.home_args(tail);
        self.ui.capture_env(&self.program, &args, &HOME_ENV)
    }

    /// A temporary `server tailscale on` must attach to the system server. It
    /// must never autostart a detached server on the shared socket when
    /// `rex.service` is down.
    fn run_temporary(&self, tail: &[&str]) -> Result<Ran> {
        let mut args = vec![
            "-S".to_string(),
            SOCKET.to_string(),
            "--autostart=false".to_string(),
        ];
        args.extend(tail.iter().map(|arg| arg.to_string()));
        self.ui.run_env(&self.program, &args, &REX_ENV)
    }
}

pub(crate) fn server_status_json(ui: &Ui) -> Result<Value> {
    let rex = Rex::new(ui)?;
    let output = rex.capture(&["server", "status", "--json"])?;
    parse_json(&output)
}

pub(crate) fn parse_json(output: &Output) -> Result<Value> {
    let text = output.stdout.trim();
    if text.is_empty() {
        bail!(
            "Rex did not return JSON: {}",
            if output.stderr.trim().is_empty() {
                "no output"
            } else {
                output.stderr.trim()
            }
        );
    }
    serde_json::from_str(text).context("could not parse Rex JSON")
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Tsnet {
    pub state: Option<String>,
    pub https_state: Option<String>,
    pub dns_name: Option<String>,
    pub https_url: Option<String>,
    pub allow_members: Option<bool>,
    pub auth_url: Option<String>,
    pub error: Option<String>,
}

pub(crate) fn tsnet(status: &Value) -> Tsnet {
    let tail = status.get("tailscale");
    let https = tail.and_then(|value| value.get("https"));
    Tsnet {
        state: string(tail, "state"),
        https_state: string(https, "state"),
        dns_name: string(tail, "dns_name"),
        https_url: string(https, "url"),
        allow_members: tail
            .and_then(|value| value.get("allow_tailnet_members"))
            .and_then(Value::as_bool),
        auth_url: string(tail, "auth_url"),
        error: string(tail, "error"),
    }
}

fn string(value: Option<&Value>, key: &str) -> Option<String> {
    value
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|text| !text.is_empty())
}

/// Linux/preview health. `allow_tailnet_members` may be absent from older
/// preview status payloads, so it is not required here; the Mac app always
/// reports it, and `healthy_mac` enforces it there.
pub(crate) fn healthy(ts: &Tsnet) -> bool {
    ts.state.as_deref() == Some("running")
        && ts.https_state.as_deref() == Some("available")
        && ts.dns_name.is_some()
        && ts.https_url.is_some()
        // A missing field is an older preview, not a failure; an explicit
        // true is still exposed and unhealthy.
        && ts.allow_members != Some(true)
}

/// macOS: the app's nested status includes the members flag, and leaving it
/// true exposes the endpoint to the whole tailnet. Missing is not healthy.
pub(crate) fn healthy_mac(ts: &Tsnet) -> bool {
    healthy(ts) && ts.allow_members == Some(false)
}

/// The DNS label must be the preferred Rex node or that name with a numeric
/// collision suffix. Shared by status and doctor so they agree.
pub(crate) fn identity_ok(ts: &Tsnet, preferred: &str) -> bool {
    ts.dns_name
        .as_deref()
        .and_then(|name| name.split('.').next())
        .and_then(|label| rex_name_rank(label, preferred))
        .is_some()
}

pub(crate) fn needs_action(ts: &Tsnet) -> bool {
    matches!(
        ts.state.as_deref(),
        Some("needs_login") | Some("needs_machine_approval")
    ) || ts.allow_members == Some(true)
}

fn status_error_json(code: u8, error: &str) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "configured": false,
            "healthy": false,
            "exit_code": code,
            "status": Value::Null,
            "error": error,
        }))?
    );
    Ok(())
}

fn status(ui: &Ui) -> Result<u8> {
    let flags = match checkout().as_deref().map(HostFlags::load).transpose() {
        Ok(flags) => flags,
        Err(error) => {
            if ui.json {
                status_error_json(3, &format!("{error:#}"))?;
            } else {
                ui.fail(&format!("{error:#}"));
            }
            return Ok(3);
        }
    };
    let Some(flags) = flags else {
        if ui.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "configured": false,
                    "healthy": false,
                    "exit_code": 3,
                    "status": Value::Null,
                    "error": "no anix checkout",
                }))?
            );
        } else {
            ui.hint("no anix checkout; run anix install first");
        }
        return Ok(3);
    };
    if !flags.rex {
        if ui.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "configured": false,
                    "healthy": false,
                    "exit_code": 0,
                    "status": Value::Null,
                }))?
            );
        } else {
            ui.result("Rex: disabled in local/host.toml");
        }
        return Ok(0);
    }

    let rex = match Rex::new(ui) {
        Ok(rex) => rex,
        Err(error) => {
            if ui.json {
                status_error_json(3, &format!("{error:#}"))?;
            } else {
                ui.fail(&format!("{error:#}"));
            }
            return Ok(3);
        }
    };
    let output = match rex.capture(&["server", "status", "--json"]) {
        Ok(output) => output,
        Err(error) => {
            if ui.json {
                status_error_json(1, &format!("{error:#}"))?;
            } else {
                ui.fail(&format!("{error:#}"));
            }
            return Ok(1);
        }
    };
    let raw = match parse_json(&output) {
        Ok(raw) => raw,
        Err(error) => {
            return status_unreachable(ui, &format!("{error:#}"));
        }
    };
    let ts = tsnet(&raw);
    let identity_ok = identity_ok(&ts, "anix-rex");
    let code = if healthy(&ts) && identity_ok {
        0
    } else if needs_action(&ts)
        || ts.state.as_deref() == Some("disabled")
        || (healthy(&ts) && !identity_ok)
    {
        3
    } else {
        1
    };

    if ui.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "configured": true,
                "healthy": healthy(&ts) && identity_ok,
                "exit_code": code,
                "status": redact_status_json(raw),
            }))?
        );
    } else {
        let state = match code {
            0 => "healthy",
            3 => "action needed",
            _ => "enabled but not healthy",
        };
        let https = match (
            ts.https_state.as_deref().unwrap_or("not reported"),
            ts.https_url.as_deref().unwrap_or(""),
        ) {
            ("not reported", "") => "not reported".to_string(),
            (state, "") => state.to_string(),
            (state, url) => format!("{state} {url}"),
        };
        let mut rows = vec![
            ("Rex", state.to_string()),
            (
                "tsnet",
                ts.state.as_deref().unwrap_or("not reported").to_string(),
            ),
            ("HTTPS", https),
            (
                "MagicDNS",
                ts.dns_name.as_deref().unwrap_or("not reported").to_string(),
            ),
            (
                "allow tailnet members",
                match ts.allow_members {
                    Some(true) => "true",
                    Some(false) => "false",
                    None => "not reported",
                }
                .to_string(),
            ),
        ];
        if let Some(error) = ts
            .error
            .as_deref()
            .map(redact_key_tokens)
            .filter(|error| !error.trim().is_empty())
        {
            rows.push(("tsnet error", error));
        }
        if let Some(auth) = &ts.auth_url {
            rows.push(("auth URL", auth.clone()));
        }
        ui.key_values(&rows);
        if needs_action(&ts) {
            ui.hint("open the auth URL, then rerun `anix rex status`");
        }
        if ts.state.as_deref() == Some("disabled") {
            ui.hint("the server is running without tsnet; run `anix rebuild` to apply Rex");
        }
        if healthy(&ts) && !identity_ok {
            ui.hint("the tsnet node is not anix-rex or anix-rex-<n>; rerun the host switch");
        }
        if code == 1 {
            ui.hint("start it with `anix rex start`, or run the host switch");
        }
    }
    Ok(code)
}

fn status_unreachable(ui: &Ui, message: &str) -> Result<u8> {
    if message.to_ascii_lowercase().contains("permission denied") {
        if ui.json {
            status_error_json(3, "cannot read /run/rex/server.sock: permission denied")?;
        } else {
            ui.fail("cannot read /run/rex/server.sock: permission denied");
            ui.hint("add your user to the rex group, then log out and back in");
        }
        return Ok(3);
    }
    if ui.json {
        status_error_json(1, &format!("Rex is not reachable: {message}"))?;
    } else {
        ui.fail(&format!("Rex is not reachable: {message}"));
        ui.hint("start it with `anix rex start`, or run the host switch");
    }
    Ok(1)
}

fn endpoint(ui: &Ui) -> Result<u8> {
    let flags = match flags()? {
        Some(flags) => flags,
        None => {
            ui.hint("no anix checkout; run anix install first");
            return Ok(3);
        }
    };
    if !flags.rex {
        ui.fail("Rex: disabled in local/host.toml");
        ui.hint("run `anix rex enable` or the host install to enable it");
        return Ok(3);
    }
    let rex = match Rex::new(ui) {
        Ok(rex) => rex,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    let output = match rex.capture(&["server", "status", "--json"]) {
        Ok(output) => output,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    if let Ok(raw) = parse_json(&output) {
        let ts = tsnet(&raw);
        if ts.allow_members == Some(true) {
            ui.fail("Rex tsnet allows tailnet members; the endpoint is exposed");
            ui.hint("set `tailscale.allowTailnetMembers = false` in /etc/rex/init.lua, then run `anix rex config reload`");
            return Ok(3);
        }
        if let (Some(url), Some("available")) =
            (ts.https_url.as_deref(), ts.https_state.as_deref())
        {
            ui.result(&format!("Rex endpoint: {url}"));
            ui.info("Rex → Add Remote Host: use the URL above");
            return Ok(0);
        }
        if needs_action(&ts) {
            if let Some(state) = &ts.state {
                ui.fail(&format!("Rex tsnet state: {state}"));
            }
            if let Some(auth) = &ts.auth_url {
                ui.result(&format!("auth URL: {auth}"));
            }
            ui.hint("open the auth URL, then rerun `anix rex endpoint`");
            return Ok(3);
        }
        if let Some(dns) = &ts.dns_name {
            let url = format!("https://{}", dns.trim_end_matches('.'));
            ui.result(&format!("Rex endpoint (unverified): {url}"));
            ui.hint("HTTPS is not available yet; this name comes from tailscale.dns_name");
            return Ok(3);
        }
        if let Some(state) = &ts.state {
            ui.fail(&format!("Rex tsnet state: {state}"));
            if let Some(auth) = &ts.auth_url {
                ui.result(&format!("auth URL: {auth}"));
            }
            ui.hint("open the auth URL, then rerun `anix rex endpoint`");
            return Ok(3);
        }
    }

    host_fallback(ui)
}

/// The Rex node's DNS name from the host status, accepting the `-1` collision
/// suffix. Falls back to `<preferred>.<suffix>` when the peer is not listed.
pub(crate) fn rex_peer_dns(status: &Value, suffix: &str, preferred: &str) -> String {
    let peer = status
        .get("Peer")
        .and_then(Value::as_object)
        .and_then(|peers| {
            peers
                .values()
                .filter_map(|node| {
                    let hostname = node.get("HostName").and_then(Value::as_str);
                    let label = node
                        .get("DNSName")
                        .and_then(Value::as_str)
                        .map(|name| name.trim_end_matches('.'))
                        .and_then(|name| name.split('.').next());
                    // The DNS label is the identity that can collide
                    // (`HostName = amac-rex`, `DNSName = amac-rex-1`). Rank
                    // on it when present so a suffixed DNS name never ties
                    // the exact peer; fall back to HostName only without DNS.
                    let name = label
                        .filter(|name| !name.trim().is_empty())
                        .or(hostname.filter(|name| !name.trim().is_empty()))?;
                    let rank = rex_name_rank(name, preferred)?;
                    let online = node.get("Online").and_then(Value::as_bool).unwrap_or(false);
                    // Exact name first, then an online suffix, then an offline
                    // suffix; among suffixes, the smallest number.
                    let key = (if rank == 0 { 0 } else { 1 }, if online { 0 } else { 1 }, rank);
                    Some((node, key))
                })
                .min_by_key(|(_, key)| *key)
                .map(|(node, _)| node)
        });
    let Some(peer) = peer else {
        return format!("{preferred}.{suffix}");
    };
    if let Some(dns) = peer.get("DNSName").and_then(Value::as_str) {
        let dns = dns.trim_end_matches('.');
        if !dns.is_empty() {
            return dns.to_string();
        }
    }
    peer.get("HostName")
        .and_then(Value::as_str)
        .map(|hostname| format!("{hostname}.{suffix}"))
        .unwrap_or_else(|| format!("{preferred}.{suffix}"))
}

fn rex_name_rank(name: &str, preferred: &str) -> Option<u32> {
    if name.eq_ignore_ascii_case(preferred) {
        return Some(0);
    }
    let head = name.get(..preferred.len())?;
    if !head.eq_ignore_ascii_case(preferred) {
        return None;
    }
    name.get(preferred.len()..)
        .and_then(|rest| rest.strip_prefix('-'))
        .filter(|suffix| !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()))
        .and_then(|suffix| suffix.parse::<u32>().ok())
}

fn host_fallback(ui: &Ui) -> Result<u8> {
    let status = match tailscale::status_json(ui) {
        Ok(status) => status,
        Err(error) => {
            ui.fail(&format!("Rex is down and the host node is unavailable: {error:#}"));
            return Ok(3);
        }
    };
    let state = status
        .get("BackendState")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if state != "Running" {
        ui.fail(&format!("Rex is down; host Tailscale is {state}"));
        return Ok(3);
    }
    let suffix = status
        .get("MagicDNSSuffix")
        .and_then(Value::as_str)
        .map(|suffix| suffix.trim_end_matches('.'))
        .filter(|suffix| !suffix.is_empty());
    let Some(suffix) = suffix else {
        ui.fail("Rex is down; host Tailscale reports no MagicDNS suffix");
        return Ok(3);
    };
    let name = rex_peer_dns(&status, suffix, "anix-rex");
    let url = format!("https://{name}");
    ui.result(&format!("Rex service is down; Rex-node fallback (unverified): {url}"));
    ui.hint("start Rex with `anix rex start`, then verify with `anix rex endpoint`");
    Ok(3)
}

fn service(ui: &Ui, action: &str, confirm: bool) -> Result<u8> {
    if confirm && !ui.assume_yes && !std::io::stdin().is_terminal() {
        ui.hint("not changing rex.service without a terminal; pass --yes");
        return Ok(3);
    }
    if confirm
        && !ui.assume_yes
        && !ui.ask(
            &format!("{action} rex.service? Running Rex sessions end."),
            false,
        )?
    {
        return Ok(0);
    }
    let ran = ui.run("sudo", &["systemctl", action, SERVICE])?;
    if !ran.ok() {
        bail!("systemctl {action} {SERVICE} failed");
    }
    Ok(0)
}

fn logs(ui: &Ui, options: &LogsArgs) -> Result<u8> {
    let mut args = vec!["-u".to_string(), SERVICE.to_string()];
    if options.follow {
        args.push("-f".to_string());
    }
    let ran = ui.run("journalctl", &args)?;
    if !ran.ok() {
        ui.warn("journalctl failed; the systemd-journal group applies at the next login");
        return Ok(1);
    }
    Ok(0)
}

fn hosts(ui: &Ui, options: &HostsArgs) -> Result<u8> {
    match options.command {
        Some(HostsCommand::Check) => hosts_check(ui),
        None => hosts_list(ui),
    }
}

fn hosts_list(ui: &Ui) -> Result<u8> {
    let rex = match Rex::new(ui) {
        Ok(rex) => rex,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    let output = match rex.home_capture(&["hosts", "--json"]) {
        Ok(output) => output,
        Err(error) => {
            ui.fail(&format!("Rex is not reachable: {error:#}"));
            ui.hint("start it with `anix rex start`");
            return Ok(3);
        }
    };
    let raw = match parse_json(&output) {
        Ok(raw) => raw,
        Err(error) if !output.status.success() => {
            ui.fail(&format!("Rex is not reachable: {error:#}"));
            ui.hint("start it with `anix rex start`");
            return Ok(3);
        }
        Err(error) => {
            ui.fail(&format!("Rex returned an invalid host list: {error:#}"));
            return Ok(1);
        }
    };
    if raw
        .get("home")
        .and_then(|home| home.get("reached"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        ui.fail("the Rex server is not reachable; the host list may be incomplete");
        ui.hint("start it with `anix rex start`, or run the host switch");
        return Ok(3);
    }
    let entries = entries(&raw);
    if entries.is_empty() {
        ui.result("no hosts in the Rex CLI list");
    } else {
        let rows: Vec<Vec<String>> = entries
            .into_iter()
            .map(|entry| {
                vec![
                    entry_name(entry).unwrap_or_else(|| "unknown".to_string()),
                    entry_endpoint(entry).unwrap_or_else(|| "no endpoint".to_string()),
                ]
            })
            .collect();
        ui.table(&["host", "endpoint"], &rows);
    }
    ui.hint("this is the CLI list; the Rex GUI may differ");
    Ok(0)
}

fn hosts_check(ui: &Ui) -> Result<u8> {
    let route = match tailscale::status_json(ui) {
        Ok(status) if backend_running(&status) => Some(status),
        Ok(status) => {
            let state = status
                .get("BackendState")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            ui.fail(&format!("host Tailscale is {state}; there is no local Rex route"));
            print_unverified(ui);
            return Ok(3);
        }
        Err(error) => {
            ui.fail(&format!("host Tailscale is unavailable: {error:#}"));
            print_unverified(ui);
            return Ok(3);
        }
    };

    let rex = match Rex::new(ui) {
        Ok(rex) => rex,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            print_unverified(ui);
            return Ok(3);
        }
    };
    let output = rex.home_capture(&["hosts", "check", "--json"])?;
    let raw = match parse_json(&output) {
        Ok(raw) => raw,
        Err(error) => {
            let text = format!("{error:#}");
            if text.to_ascii_lowercase().contains("permission denied") {
                ui.fail("cannot read the rex socket: permission denied");
                ui.hint("add your user to the rex group, then log out and back in");
                return Ok(3);
            }
            ui.fail(&format!("Rex is down or returned no host check: {text}"));
            return Ok(1);
        }
    };
    let entries = entries(&raw);
    if entries.is_empty() {
        let Some(route) = route.as_ref() else {
            ui.fail("no hosts and host Tailscale reports no MagicDNS suffix");
            return Ok(3);
        };
        return probe_builtin(ui, &rex, route);
    }
    Ok(check_entries(ui, &raw))
}

/// Remove Tailscale key material from a status payload before it reaches
/// `--json`. The human path prints the same error, so this is a safety net for
/// logs and CI rather than the only redaction.
pub(crate) fn redact_status_json(mut raw: Value) -> Value {
    if let Some(tail) = raw.get_mut("tailscale").and_then(Value::as_object_mut) {
        if let Some(error) = tail.get("error").and_then(Value::as_str) {
            let safe = redact_key_tokens(error);
            tail.insert("error".to_string(), Value::String(safe));
        }
    }
    raw
}

pub(crate) fn redact_key_tokens(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(index) = rest.find("tskey-") {
        out.push_str(&rest[..index]);
        out.push_str("[redacted]");
        let tail = &rest[index + "tskey-".len()..];
        let end = tail
            .find(|character: char| character.is_whitespace())
            .unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// Map a parsed `rex hosts check --json` result to the documented exit codes.
/// Shared by the Linux and macOS paths.
pub(crate) fn check_entries(ui: &Ui, raw: &Value) -> u8 {
    let home = raw.get("home");
    let mut result = 0;
    let mut rows: Vec<Vec<String>> = Vec::new();
    for entry in entries(raw) {
        let name = entry_name(entry).unwrap_or_else(|| "unknown".to_string());
        let state = entry_status(entry).unwrap_or("unknown");
        let label = match state {
            "reachable" => "reachable".to_string(),
            "down" => {
                result = 1;
                "down".to_string()
            }
            "not reachable" => {
                if entry_local(entry)
                    || home.is_some_and(|home| entry_matches_home(entry, home))
                {
                    result = 1;
                    "not reachable (local host)".to_string()
                } else {
                    if result == 0 {
                        result = 3;
                    }
                    "not reachable from this route".to_string()
                }
            }
            other => {
                if result == 0 {
                    result = 3;
                }
                other.to_string()
            }
        };
        rows.push(vec![name, label]);
    }
    ui.table(&["host", "state"], &rows);
    result
}

fn probe_builtin(ui: &Ui, rex: &Rex, route: &Value) -> Result<u8> {
    let suffix = route
        .get("MagicDNSSuffix")
        .and_then(Value::as_str)
        .map(|suffix| suffix.trim_end_matches('.'))
        .filter(|suffix| !suffix.is_empty());
    let Some(suffix) = suffix else {
        ui.fail("no hosts and host Tailscale reports no MagicDNS suffix");
        return Ok(3);
    };
    if ui.dry_run {
        ui.would("probe the builtin Rex endpoint with `whoami`");
        return Ok(0);
    }
    let name = rex_peer_dns(route, suffix, "anix-rex");
    let url = format!("https://{name}");
    ui.result(&format!("no hosts; probing {url}"));
    let output = rex.capture_target(&url, &["whoami"])?;
    if output.status.success() {
        ui.result("builtin Rex answered whoami");
        Ok(0)
    } else {
        ui.result(&format!("Rex is down: {}", output.stderr.trim()));
        Ok(1)
    }
}

fn print_unverified(ui: &Ui) {
    let mut printed = false;
    if let Ok(rex) = Rex::new(ui) {
        if let Ok(output) = rex.capture(&["server", "status", "--json"]) {
            if let Ok(raw) = parse_json(&output) {
                let ts = tsnet(&raw);
                if let Some(url) = ts.https_url {
                    ui.result(&format!("unverified app/server endpoint: {url}"));
                    printed = true;
                } else if let Some(dns) = ts.dns_name {
                    ui.result(&format!(
                        "unverified app/server endpoint: https://{}",
                        dns.trim_end_matches('.')
                    ));
                    printed = true;
                }
            }
        }
    }
    if printed {
        ui.hint("app/server reachable, CLI cannot route over the host node");
    } else {
        ui.result("no verified or unverified Rex endpoint is available from this route");
    }
    ui.hint("the CLI cannot route over the host node until it is running");
}

pub(crate) fn backend_running(status: &Value) -> bool {
    status
        .get("BackendState")
        .and_then(Value::as_str)
        .is_some_and(|state| state == "Running")
}

pub(crate) fn entries(value: &Value) -> Vec<&Value> {
    if let Some(array) = value.get("hosts").and_then(Value::as_array) {
        return array.iter().collect();
    }
    value
        .as_array()
        .map(|array| array.iter().collect())
        .unwrap_or_default()
}

fn host_view(value: &Value) -> &Value {
    value
        .get("host")
        .filter(|host| host.is_object())
        .unwrap_or(value)
}

fn field(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|text| !text.is_empty())
    })
}

pub(crate) fn entry_name(value: &Value) -> Option<String> {
    field(host_view(value), &["label", "name", "hostname", "id"])
        .or_else(|| field(value, &["label", "name", "hostname", "id"]))
}

fn endpoint_text(value: &Value) -> Option<String> {
    field(value, &["endpoint", "url", "address"])
}

pub(crate) fn entry_endpoints(value: &Value) -> Vec<String> {
    let host = host_view(value);
    let mut endpoints = Vec::new();
    if let Some(list) = host.get("endpoints").and_then(Value::as_array) {
        endpoints.extend(
            list.iter()
                .filter_map(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
        );
    }
    if let Some(endpoint) = endpoint_text(host) {
        endpoints.push(endpoint);
    }
    if let Some(attempts) = value.get("attempts").and_then(Value::as_array) {
        endpoints.extend(attempts.iter().filter_map(endpoint_text));
    }
    if endpoints.is_empty() {
        if let Some(endpoint) = endpoint_text(value) {
            endpoints.push(endpoint);
        }
    }
    endpoints
}

pub(crate) fn entry_endpoint(value: &Value) -> Option<String> {
    entry_endpoints(value).into_iter().next()
}

fn status_text(value: &Value) -> Option<&str> {
    ["status", "state", "reachability"]
        .iter()
        .find_map(|key| value.get(key).and_then(Value::as_str))
}

fn normalize_status(raw: &str) -> &str {
    match raw {
        "unreachable_from_here" | "not_reachable_from_here" | "unreachable"
        | "not_reachable" | "not reachable" | "no_route" | "timeout" => "not reachable",
        _ => raw,
    }
}

pub(crate) fn entry_status(value: &Value) -> Option<&str> {
    let host = host_view(value);
    if let Some(raw) = status_text(host).or_else(|| status_text(value)) {
        return Some(normalize_status(raw));
    }
    if let Some(attempts) = value.get("attempts").and_then(Value::as_array) {
        for attempt in attempts.iter().rev() {
            if let Some(raw) = status_text(attempt) {
                return Some(normalize_status(raw));
            }
        }
    }
    for node in [host, value] {
        if let Some(reachable) = node.get("reachable").and_then(Value::as_bool) {
            return Some(if reachable {
                "reachable"
            } else {
                "not reachable"
            });
        }
    }
    None
}

pub(crate) fn local_endpoint(endpoint: &str) -> bool {
    endpoint.starts_with("unix:")
        || endpoint.contains("localhost")
        || endpoint.contains("127.0.0.1")
        || endpoint.contains("[::1]")
}

pub(crate) fn entry_local(value: &Value) -> bool {
    let host = host_view(value);
    for node in [value, host] {
        if ["this_machine", "local"]
            .iter()
            .any(|key| node.get(key).and_then(Value::as_bool) == Some(true))
        {
            return true;
        }
    }
    if entry_name(value).is_some_and(|name| name.eq_ignore_ascii_case("this machine")) {
        return true;
    }
    entry_endpoints(value)
        .iter()
        .any(|endpoint| local_endpoint(endpoint))
}

pub(crate) fn entry_matches_home(value: &Value, home: &Value) -> bool {
    let host = host_view(value);
    if let (Some(id), Some(home_id)) = (field(host, &["id"]), field(home, &["id"])) {
        if id == home_id {
            return true;
        }
    }
    match (field(host, &["label"]), field(home, &["label"])) {
        (Some(label), Some(home_label)) => label.eq_ignore_ascii_case(&home_label),
        _ => false,
    }
}

fn config(ui: &Ui, options: &ConfigArgs) -> Result<u8> {
    let rex = match Rex::new(ui) {
        Ok(rex) => rex,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    match &options.command {
        ConfigCommand::Check(args) => {
            let path = args.path.as_deref().unwrap_or(DEFAULT_CONFIG);
            let ran = rex.run(&["config", "check", path])?;
            Ok(if ran.ok() { 0 } else { 1 })
        }
        ConfigCommand::Reload => {
            let ran = rex.run(&["config", "reload"])?;
            Ok(if ran.ok() { 0 } else { 1 })
        }
    }
}

fn doctor(ui: &Ui) -> Result<u8> {
    let flags = match flags() {
        Ok(flags) => flags,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    let Some(flags) = flags else {
        ui.hint("no anix checkout; run anix install first");
        return Ok(3);
    };
    if !flags.rex {
        ui.result("Rex: disabled in local/host.toml; nothing to check");
        return Ok(0);
    }

    let mut failures = false;
    let mut actions = false;

    let mut have_binary = false;
    if let Err(error) = Rex::new(ui) {
        ui.result(&format!("{error:#}"));
        actions = true;
    } else {
        have_binary = true;
        ui.result("rex binary: found");
    }

    if Path::new(SOCKET).exists() {
        ui.result(&format!("socket: {SOCKET}"));
    } else {
        ui.result(&format!("socket: {SOCKET} is missing"));
        ui.hint("run `anix rex start`, or run the host switch");
        actions = true;
    }

    match proc::probe("systemctl", &["is-active", SERVICE]) {
        Some(state) if state == "active" => ui.result(&format!("service: {SERVICE} active")),
        Some(state) => {
            ui.result(&format!("service: {SERVICE} {state}"));
            ui.hint("run `anix rex start`, or run the host switch");
            actions = true;
        }
        None => {
            ui.result(&format!("service: {SERVICE} is not active"));
            actions = true;
        }
    }

    if let Some(groups) = proc::probe("id", &["-nG"]) {
        let groups: Vec<&str> = groups.split_whitespace().collect();
        for group in ["rex", "systemd-journal"] {
            if groups.contains(&group) {
                ui.result(&format!("group: {group}"));
            } else {
                ui.result(&format!("group: {group} is missing"));
                ui.hint(&format!(
                    "run `sudo usermod -aG {group} {}` and log out and back in",
                    config::current_user()
                ));
                actions = true;
            }
        }
    } else {
        ui.result("could not read the current user's groups");
        actions = true;
    }

    let raw = if have_binary {
        match server_status_json(ui) {
            Ok(raw) => Some(raw),
            Err(error) => {
                let text = format!("{error:#}");
                if text.to_ascii_lowercase().contains("permission denied") {
                    ui.result("rex socket: permission denied");
                    ui.hint("add your user to the rex group, then log out and back in");
                    actions = true;
                } else {
                    ui.result(&format!("Rex server status: {text}"));
                    ui.hint("run `anix rex start`, or run the host switch");
                    actions = true;
                }
                None
            }
        }
    } else {
        None
    };
    if let Some(raw) = &raw {
        let ts = tsnet(raw);
        if healthy(&ts) {
            if identity_ok(&ts, "anix-rex") {
                ui.result("builtin tsnet: healthy");
            } else {
                ui.result("builtin tsnet: unexpected DNS name");
                ui.result(&format!(
                    "expected anix-rex or anix-rex-<n>, got {}",
                    ts.dns_name.as_deref().unwrap_or("none")
                ));
                ui.hint("check /etc/rex/init.lua and the tailnet DNS name");
                actions = true;
            }
        } else if needs_action(&ts) {
            ui.result("builtin tsnet: action needed");
            if let Some(state) = &ts.state {
                ui.result(&format!("tsnet state: {state}"));
            }
            if let Some(error) = ts
                .error
                .as_deref()
                .map(redact_key_tokens)
                .filter(|error| !error.trim().is_empty())
            {
                ui.result(&format!("tsnet error: {error}"));
            }
            if let Some(auth) = &ts.auth_url {
                ui.result(&format!("auth URL: {auth}"));
            }
            ui.hint("open the auth URL, then rerun `anix rex doctor`");
            actions = true;
        } else {
            match ts.state.as_deref() {
                Some(state) => {
                    ui.result(&format!("builtin tsnet: {state}; not ready"));
                    ui.hint("check /etc/rex/init.lua and the tailnet admin console");
                    actions = true;
                }
                None => {
                    ui.result("builtin tsnet: state is not reported");
                    failures = true;
                }
            }
        }
        if ts.https_state.as_deref() != Some("available") || ts.dns_name.is_none() {
            ui.result("MagicDNS/HTTPS: not ready");
            ui.hint("check /etc/rex/init.lua and the tailnet admin console");
            actions = true;
        }
    }

    if !flags.tailscale {
        ui.result("host Tailscale: off, but Rex is configured");
        ui.hint("SSH and the Mac NFS mount may be unreachable over the tailnet");
        ui.hint("run `anix tailscale enable` to re-enable the host node");
    } else {
        match tailscale::status_json(ui) {
            Ok(status) if backend_running(&status) => {
                ui.result("host Tailscale: running");
                if status
                    .get("MagicDNSSuffix")
                    .and_then(Value::as_str)
                    .is_none_or(|suffix| suffix.is_empty())
                {
                    ui.result("host MagicDNS: not reported");
                    actions = true;
                }
            }
            Ok(status) => {
                let state = status
                    .get("BackendState")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                ui.result(&format!("host Tailscale: {state}"));
                ui.hint("run `anix tailscale enable`");
                actions = true;
            }
            Err(error) => {
                ui.result(&format!("host Tailscale: unavailable: {error:#}"));
                actions = true;
            }
        }
    }

    Ok(if failures {
        1
    } else if actions {
        3
    } else {
        0
    })
}

fn repair(ui: &Ui, options: &RepairArgs) -> Result<u8> {
    let flags = match flags() {
        Ok(flags) => flags,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    let Some(flags) = flags else {
        ui.hint("no anix checkout; run anix install first");
        return Ok(3);
    };
    if !flags.rex {
        ui.result("Rex: disabled in local/host.toml; nothing to repair");
        return Ok(0);
    }
    let rex = match Rex::new(ui) {
        Ok(rex) => rex,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };

    if ui.dry_run {
        ui.would("run `rex skill setup --agent opencode`");
        ui.would("check builtin tsnet and report the next step");
        if options.temporary {
            ui.would("try a temporary `rex server tailscale on` if the server is up");
        }
        return Ok(0);
    }

    // Keep Rex's built-in OpenCode resume rule installed. This is idempotent
    // and does not write any resume.trust setting.
    let skill_failed = match rex.capture(&["skill", "setup", "--agent", "opencode"]) {
        Ok(output) if output.status.success() => {
            ui.ok("OpenCode resume rule: installed");
            false
        }
        Ok(output) => {
            ui.warn(&format!(
                "rex skill setup failed: {}",
                if output.stderr.trim().is_empty() {
                    "no output"
                } else {
                    output.stderr.trim()
                }
            ));
            true
        }
        Err(error) => {
            ui.warn(&format!("rex skill setup failed: {error:#}"));
            true
        }
    };

    let output = rex.capture(&["server", "status", "--json"])?;
    let raw = match parse_json(&output) {
        Ok(raw) => raw,
        Err(error) => {
            if options.temporary {
                return temporary_repair(ui, &rex, skill_failed);
            }
            ui.fail(&format!("{error:#}"));
            ui.hint("run `anix rebuild` to apply Rex, or `anix rex start` to start it");
            return Ok(if skill_failed { 1 } else { 3 });
        }
    };
    let ts = tsnet(&raw);
    if healthy(&ts) {
        ui.ok("builtin tsnet is healthy");
        ui.hint("config changes apply with `anix rebuild`");
        return Ok(if skill_failed { 1 } else { 0 });
    }
    if needs_action(&ts) {
        if let Some(state) = &ts.state {
            ui.warn(&format!("builtin tsnet: {state}"));
        }
        if let Some(auth) = &ts.auth_url {
            ui.info(&format!("auth URL: {auth}"));
        }
        ui.hint("open the auth URL, then rerun `anix rex repair`");
        return Ok(3);
    }

    if options.temporary {
        return temporary_repair(ui, &rex, skill_failed);
    }

    ui.warn("builtin tsnet is not running");
    ui.hint("run `anix rebuild` to apply Rex, or `anix rex start` to start it");
    Ok(if skill_failed { 1 } else { 3 })
}

fn temporary_repair(ui: &Ui, rex: &Rex, skill_failed: bool) -> Result<u8> {
    ui.warn("--temporary runs `rex server tailscale on`; it is not persisted");
    let ran = rex.run_temporary(&["server", "tailscale", "on"])?;
    if !ran.ok() {
        ui.fail("temporary tsnet enable failed");
        return Ok(3);
    }
    ui.hint("verify with `anix rex status`; run `anix rebuild` to persist the config");
    Ok(if skill_failed { 1 } else { 0 })
}

fn needs_tailscale_key(already_healthy: bool, secrets_file: bool, key_present: bool) -> bool {
    !already_healthy || (secrets_file && !key_present)
}

fn enable(ui: &Ui) -> Result<u8> {
    let root = require_checkout()?;
    let nix = Nix::new(ui, &root, "anix");
    let secrets = Secrets::new(&nix);
    let mut flags = HostFlags::load(&root)?;
    if flags.tailscale && crate::probe::is_wsl() {
        if let Some(code) = tailscale::wsl_gate(ui, "`anix rex enable`")? {
            if !(ui.dry_run && code == 0) {
                return Ok(code);
            }
        }
    }
    // A running, correctly enrolled node does not need the key again. This
    // keeps `rex enable --yes` usable after a checkout is copied without
    // local/secrets while the service is still healthy.
    let already_healthy = server_status_json(ui)
        .ok()
        .map(|raw| healthy(&tsnet(&raw)))
        .unwrap_or(false);
    // sops-nix declares `tailscale-authkey` whenever Rex is enabled. An
    // already-healthy node can skip the key, but only when the existing
    // secrets file does not already promise a key it lacks.
    if needs_tailscale_key(
        already_healthy,
        secrets.file().exists(),
        secrets.tailscale_key_present(),
    ) {
        secrets.ensure_tailscale_key()?;
    }

    flags.rex = true;
    if ui.dry_run {
        ui.would(&format!(
            "write {}: tailscale = {}, rex = true",
            host::path(&root).display(),
            flags.tailscale
        ));
        ui.would("switch anix; Rex may restart and end running sessions");
        return Ok(0);
    }
    flags.write(&root)?;
    ui.info(&format!("wrote {}", host::path(&root).display()));
    install::switch_anix(ui, &nix)?;
    ui.ok("Rex is enabled in local/host.toml and the switch applied");
    ui.hint("Rex may restart on a switch; running sessions end");
    ui.hint("check the builtin tsnet with `anix rex status`");
    Ok(0)
}

fn disable(ui: &Ui) -> Result<u8> {
    let root = require_checkout()?;
    let mut flags = HostFlags::load(&root)?;
    flags.rex = false;
    if ui.dry_run {
        ui.would(&format!(
            "write {}: tailscale = {}, rex = false",
            host::path(&root).display(),
            flags.tailscale
        ));
        ui.would(&format!(
            "delete {} if present",
            root.join(ENROL_REL).display()
        ));
        return Ok(0);
    }
    flags.write(&root)?;
    if remove_enrol(&root)? {
        ui.info(&format!("deleted {}", root.join(ENROL_REL).display()));
    }
    ui.info(&format!("wrote {}", host::path(&root).display()));
    ui.hint("Rex is disabled in local/host.toml; the running server stops after the next switch");
    Ok(0)
}

/// Remove the enrolment record, following a dotfile symlink to its target so
/// disabling keeps the link for the next enable. Returns whether a file was
/// removed.
fn remove_enrol(root: &Path) -> Result<bool> {
    let enrol = root.join(ENROL_REL);
    let target = host::write_target(&enrol)?;
    match fs::remove_file(&target) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("could not delete {}", enrol.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir() -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "anix-rex-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn disabling_follows_a_symlinked_enrolment_record() {
        let dir = tempdir();
        let target = dir.join("dotfiles/rex-enrol.json");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "{\"version\":1}\n").unwrap();
        let link = dir.join(ENROL_REL);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(remove_enrol(&dir).unwrap());
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!target.exists());
        // The record is gone; disabling again is a no-op, not an error.
        assert!(!remove_enrol(&dir).unwrap());
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_the_nested_tsnet_shape() {
        let raw: Value = serde_json::from_str(
            r#"{
                "tailscale": {
                    "state": "running",
                    "dns_name": "anix-rex.tailnet.ts.net.",
                    "allow_tailnet_members": false,
                    "https": {"state": "available", "url": "https://anix-rex.tailnet.ts.net"}
                }
            }"#,
        )
        .unwrap();
        let ts = tsnet(&raw);
        assert!(healthy(&ts));
        assert_eq!(ts.dns_name.as_deref(), Some("anix-rex.tailnet.ts.net."));
    }

    #[test]
    fn an_omitted_members_flag_is_healthy_on_linux_but_strict_on_mac() {
        let raw: Value = serde_json::from_str(
            r#"{
                "tailscale": {
                    "state": "running",
                    "dns_name": "anix-rex.tailnet.ts.net.",
                    "https": {"state": "available", "url": "https://anix-rex.tailnet.ts.net"}
                }
            }"#,
        )
        .unwrap();
        let ts = tsnet(&raw);
        assert!(healthy(&ts));
        assert!(!healthy_mac(&ts));
        let allowed: Value = serde_json::from_str(
            r#"{"tailscale":{"state":"running","dns_name":"anix-rex.tailnet.ts.net.",
                "allow_tailnet_members":true,
                "https":{"state":"available","url":"https://anix-rex.tailnet.ts.net"}}}"#,
        )
        .unwrap();
        assert!(!healthy(&tsnet(&allowed)));
        let falsey: Value = serde_json::from_str(
            r#"{"tailscale":{"state":"running","dns_name":"amac-rex.tailnet.ts.net.",
                "allow_tailnet_members":false,
                "https":{"state":"available","url":"https://amac-rex.tailnet.ts.net"}}}"#,
        )
        .unwrap();
        assert!(healthy_mac(&tsnet(&falsey)));
    }

    #[test]
    fn needs_login_is_an_action() {
        let raw: Value =
            serde_json::from_str(r#"{"tailscale":{"state":"needs_login","auth_url":"https://login"}}"#)
                .unwrap();
        let ts = tsnet(&raw);
        assert!(!healthy(&ts));
        assert!(needs_action(&ts));
        assert_eq!(ts.auth_url.as_deref(), Some("https://login"));
    }

    #[test]
    fn a_true_allow_members_is_an_action() {
        let raw: Value = serde_json::from_str(
            r#"{"tailscale":{"state":"running","allow_tailnet_members":true,"https":{"state":"available"}}}"#,
        )
        .unwrap();
        assert!(needs_action(&tsnet(&raw)));
    }

    #[test]
    fn a_collided_rex_peer_name_is_used_for_the_fallback() {
        let status = json!({
            "Peer": {
                "n1": {"HostName": "anix-rex-1", "DNSName": "anix-rex-1.tailnet.ts.net."}
            }
        });
        assert_eq!(
            rex_peer_dns(&status, "tailnet.ts.net", "anix-rex"),
            "anix-rex-1.tailnet.ts.net"
        );
        assert_eq!(
            rex_peer_dns(&json!({"Peer": {}}), "tailnet.ts.net", "anix-rex"),
            "anix-rex.tailnet.ts.net"
        );
    }

    #[test]
    fn a_dns_collision_ranks_like_a_suffixed_name_even_when_hostname_is_exact() {
        let status = json!({
            "Peer": {
                "collided": {
                    "HostName": "anix-rex",
                    "DNSName": "anix-rex-1.tailnet.ts.net.",
                    "Online": true
                },
                "exact": {
                    "HostName": "anix-rex",
                    "DNSName": "anix-rex.tailnet.ts.net.",
                    "Online": true
                }
            }
        });
        assert_eq!(
            rex_peer_dns(&status, "tailnet.ts.net", "anix-rex"),
            "anix-rex.tailnet.ts.net"
        );
    }

    #[test]
    fn the_exact_rex_peer_beats_a_suffix() {
        let status = json!({
            "Peer": {
                "suffixed": {"HostName": "anix-rex-2", "DNSName": "anix-rex-2.tailnet.ts.net.", "Online": true},
                "exact": {"HostName": "anix-rex", "DNSName": "anix-rex.tailnet.ts.net.", "Online": false}
            }
        });
        assert_eq!(
            rex_peer_dns(&status, "tailnet.ts.net", "anix-rex"),
            "anix-rex.tailnet.ts.net"
        );
    }

    #[test]
    fn an_online_suffixed_rex_peer_beats_an_offline_one() {
        let status = json!({
            "Peer": {
                "offline": {"HostName": "anix-rex-2", "DNSName": "anix-rex-2.tailnet.ts.net.", "Online": false},
                "online": {"HostName": "anix-rex-1", "DNSName": "anix-rex-1.tailnet.ts.net.", "Online": true}
            }
        });
        assert_eq!(
            rex_peer_dns(&status, "tailnet.ts.net", "anix-rex"),
            "anix-rex-1.tailnet.ts.net"
        );
    }

    #[test]
    fn host_check_statuses_map_to_exit_codes() {
        assert_eq!(
            entry_status(&json!({"status": "reachable"})),
            Some("reachable")
        );
        assert_eq!(
            entry_status(&json!({"reachable": false})),
            Some("not reachable")
        );
        assert_eq!(entry_status(&json!({"status": "down"})), Some("down"));
        assert!(entry_local(&json!({"this_machine": true})));
        assert!(entry_local(&json!({"local": true})));
        assert!(entry_local(&json!({"endpoint": "unix:///run/rex/server.sock"})));
        assert!(entry_local(&json!({"endpoint": "https://127.0.0.1:443"})));
        assert!(!entry_local(&json!({"endpoint": "https://anix-rex.tailnet.ts.net"})));
        assert!(!entry_local(&json!({})));

        // The preview CLI nests the host and puts the reachable endpoint in
        // `endpoints`; capture that shape rather than the flat guess.
        let local = json!({
            "host": {
                "id": "h1",
                "label": "proj",
                "endpoints": ["unix:///run/rex/server.sock"],
                "added_from": "anix"
            },
            "from": "home",
            "held": true
        });
        assert_eq!(entry_name(&local).as_deref(), Some("proj"));
        assert_eq!(
            entry_endpoint(&local).as_deref(),
            Some("unix:///run/rex/server.sock")
        );
        assert!(entry_local(&local));
        assert!(entry_matches_home(
            &local,
            &json!({"id": "h1", "label": "proj"})
        ));
        let remote = json!({
            "host": {
                "id": "h2",
                "label": "remote",
                "endpoints": ["https://remote.tailnet.ts.net"]
            },
            "from": "peer",
            "attempts": [{
                "endpoint": "https://remote.tailnet.ts.net",
                "status": "unreachable_from_here"
            }]
        });
        assert_eq!(entry_status(&remote), Some("not reachable"));
        assert!(!entry_local(&remote));
        assert_eq!(entry_endpoint(&remote).as_deref(), Some("https://remote.tailnet.ts.net"));
    }

    #[test]
    fn reads_a_hosts_list_or_bare_array() {
        let wrapped = json!({"hosts": [{"name": "anix"}, {"name": "amac"}]});
        assert_eq!(entries(&wrapped).len(), 2);
        let bare = json!([{"name": "anix"}]);
        assert_eq!(entries(&bare).len(), 1);
        assert!(entries(&json!({})).is_empty());
    }

    #[test]
    fn server_args_use_the_fixed_socket_and_no_autostart() {
        let ui = Ui::new(false, true);
        let rex = Rex {
            ui: &ui,
            program: "rex".to_string(),
        };
        assert_eq!(
            rex.args(&["server", "status", "--json"]),
            vec![
                "-S",
                "/run/rex/server.sock",
                "--autostart=false",
                "server",
                "status",
                "--json"
            ]
        );
        assert_eq!(
            rex.home_args(&["hosts", "--json"]),
            vec!["--autostart=false", "hosts", "--json"]
        );
    }

    #[test]
    fn a_bad_anix_rex_bin_is_an_action() {
        let error = resolve_rex(
            Some(Path::new("/no/such/rex")),
            true,
            Path::new("/no/helper"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("ANIX_REX_BIN"));
    }

    #[test]
    fn a_healthy_node_still_needs_a_key_the_existing_file_promises() {
        assert!(!needs_tailscale_key(true, false, false));
        assert!(!needs_tailscale_key(true, true, true));
        assert!(needs_tailscale_key(true, true, false));
        assert!(needs_tailscale_key(false, false, false));
        assert!(needs_tailscale_key(false, true, true));
    }

    #[test]
    fn the_host_query_uses_the_service_runtime_dir() {
        assert_eq!(
            HOME_ENV,
            [
                ("REX_AUTOSTART", "0"),
                ("REX_HOME", "/run/rex/server.sock"),
                ("REX_RUNTIME_DIR", "/run/rex"),
            ]
        );
    }
}
