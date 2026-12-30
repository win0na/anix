//! macOS `anix rex`.
//!
//! The Mac runs the Rex GUI app and its in-process tsnet node. There is no
//! systemd unit and no host `tailscale serve`: every local method goes through
//! the app server's Unix listener, and the app preferences are the only
//! persistent switch. The login LaunchAgent is the sole default writer of
//! those preferences; activation never touches them.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{IsTerminal as _, Write as _};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config;
use crate::host::{self, HostFlags};
use crate::install;
use crate::nix::Nix;
use crate::proc::{self, Mode, Output};
use crate::rex::{self, Command as RexCommand, ENROL_REL};
use crate::secrets::Secrets;
use crate::tailscale;
use crate::ui::{Ran, Ui};

const APP: &str = "/Applications/Rex.app";
const PREF_DOMAIN: &str = "com.superlogical.rex";
const PREF_ENABLED: &str = "rex.server.tailnet-enabled";
const PREF_HOSTNAME: &str = "rex.server.tailnet-hostname";
const PREF_MEMBERS: &str = "rex.server.tailnet-allow-tailnet-members";
const HOSTNAME: &str = "rex-amac";
const MIN_VERSION: u32 = 2275;
const LOCK_REL: &str = "local/rex-enrol.lock";
const ENROL_VERSION: u32 = 1;
const LOGIN_LABEL: &str = "anix-rex-login";
const RETRY_LABEL: &str = "anix-rex-retry";
const TTT_LABEL: &str = "anix-rex-ttt";
const FLOAT_OMO_LABEL: &str = "anix-rex-float-omo";
const AGENTS: [&str; 4] = [LOGIN_LABEL, RETRY_LABEL, TTT_LABEL, FLOAT_OMO_LABEL];
const REX_ENV: [(&str, &str); 1] = [("REX_AUTOSTART", "0")];
const PREDICATE: &str = "process == \"Rex\" OR process == \"Rex Server\"";
// The enrolment child has a 90 s timeout and status polling can add 40 s.
// A record older than this cannot be a live attempt.
const IN_PROGRESS_STALE: i64 = 180;

pub(crate) fn run(ui: &Ui, args: &crate::rex::Args) -> Result<u8> {
    match &args.command {
        RexCommand::Status => status(ui),
        RexCommand::Endpoint => endpoint(ui),
        RexCommand::Start => start(ui),
        RexCommand::Stop => stop(ui, true),
        RexCommand::Restart => restart(ui),
        RexCommand::Logs(options) => logs(ui, options),
        RexCommand::Hosts(options) => match options.command {
            Some(crate::rex::HostsCommand::Check) => hosts_check(ui),
            None => hosts_list(ui),
        },
        RexCommand::Config(options) => match &options.command {
            crate::rex::ConfigCommand::Check(args) => config_check(ui, args),
            crate::rex::ConfigCommand::Reload => config_reload(ui),
        },
        RexCommand::Ide(options) => ide(ui, options),
        RexCommand::Doctor => doctor(ui),
        RexCommand::Repair(options) => repair(ui, options),
        RexCommand::Enable => enable(ui),
        RexCommand::Disable => disable(ui),
    }
}

fn ide(ui: &Ui, options: &crate::rex::IdeArgs) -> Result<u8> {
    let tail = match rex::ide_tail(options, ui.json) {
        Ok(tail) => tail,
        Err(error) => {
            if ui.json {
                crate::print_json_error(&format!("{error:#}"));
            } else {
                ui.fail(&format!("{error:#}"));
            }
            return Ok(2);
        }
    };
    let rex = MacRex::new(ui)?;
    let refs: Vec<&str> = tail.iter().map(String::as_str).collect();
    if ui.dry_run {
        let args = rex.args(&refs);
        if ui.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&rex::ide_dry_run_document(&rex.program, &args))?
            );
        } else {
            ui.would(&format!("run {}", ui.command(&rex.program, &args)));
        }
        return Ok(0);
    }
    let output = rex.capture(&refs)?;
    Ok(rex::ide_finish(&output, ui.json))
}

// ---------------------------------------------------------------------------
// Rex process plumbing
// ---------------------------------------------------------------------------

struct MacRex<'a> {
    ui: &'a Ui,
    program: String,
}

impl<'a> MacRex<'a> {
    fn new(ui: &'a Ui) -> Result<Self> {
        Ok(Self {
            ui,
            program: rex::bin()?,
        })
    }

    fn args(&self, tail: &[&str]) -> Vec<String> {
        let mut args = vec!["--autostart=false".to_string()];
        args.extend(tail.iter().map(|arg| arg.to_string()));
        args
    }

    fn capture(&self, tail: &[&str]) -> Result<Output> {
        capture_cleared(&self.program, &self.args(tail))
    }

    fn capture_target(&self, target: &str, tail: &[&str]) -> Result<Output> {
        let mut args = vec![
            "-S".to_string(),
            target.to_string(),
            "--autostart=false".to_string(),
        ];
        args.extend(tail.iter().map(|arg| arg.to_string()));
        capture_cleared(&self.program, &args)
    }

    fn run_target(&self, target: &str, tail: &[&str]) -> Result<Ran> {
        let mut args = vec![
            "-S".to_string(),
            target.to_string(),
            "--autostart=false".to_string(),
        ];
        args.extend(tail.iter().map(|arg| arg.to_string()));
        self.ui.run_env(&self.program, &args, &REX_ENV)
    }
}

/// Run Rex with the environment that would make the client autostart a second,
/// personal server cleared. The app server is the only one this module touches.
fn capture_cleared(program: &str, args: &[String]) -> Result<Output> {
    let output = ProcessCommand::new(program)
        .args(args)
        .env_remove("REX_SERVER")
        .env_remove("REX_HOME")
        .env_remove("REX_RUNTIME_DIR")
        .env("REX_AUTOSTART", "0")
        .output()
        .with_context(|| format!("could not run {program}"))?;
    Ok(Output {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn capture_with_home(program: &str, home: &str, tail: &[&str]) -> Result<Output> {
    let mut args = vec!["--autostart=false".to_string()];
    args.extend(tail.iter().map(|arg| arg.to_string()));
    let output = ProcessCommand::new(program)
        .args(&args)
        .env_remove("REX_SERVER")
        .env_remove("REX_RUNTIME_DIR")
        .env("REX_AUTOSTART", "0")
        .env("REX_HOME", home)
        .output()
        .with_context(|| format!("could not run {program}"))?;
    Ok(Output {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// The local Unix/named-pipe listener, never `.primary` and never TCP. A TCP-only
/// primary answers 403 for the local-only methods, so callers turn this into an
/// action instead of guessing a path.
pub(crate) fn local_socket(status: &Value) -> Result<String> {
    if let Some(kind) = status
        .get("you")
        .and_then(|you| you.get("kind"))
        .and_then(Value::as_str)
    {
        if kind != "peer" {
            bail!("the caller is `{kind}`, not a local peer; local methods answer 403");
        }
    }
    let listeners = status
        .get("listeners")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for listener in listeners {
        let transport = listener.get("transport").and_then(Value::as_str);
        let endpoint = listener.get("endpoint").and_then(Value::as_str);
        if let (Some(endpoint), transport) = (endpoint, transport) {
            if transport == Some("unix")
                || endpoint.starts_with("unix:")
                || endpoint.starts_with("npipe:")
            {
                if !endpoint.is_empty() {
                    return Ok(endpoint.to_string());
                }
            }
        }
    }
    bail!("the Rex app must expose a local Unix socket; a TCP-only primary cannot run local methods")
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn run_ok(program: &str, args: &[&str]) -> bool {
    proc::run(program, args, Mode::Capture)
        .map(|output| output.success())
        .unwrap_or(false)
}

fn app_running() -> bool {
    proc::probe("pgrep", &["-x", "Rex"]).is_some()
}

fn open_app(ui: &Ui) -> Result<bool> {
    let ran = ui.run("open", &["-a", "Rex"])?;
    Ok(ran.ok())
}

fn wait_for_status(ui: &Ui, attempts: u32) -> Option<Value> {
    for attempt in 0..attempts {
        if let Ok(raw) = local_status(ui) {
            return Some(raw);
        }
        if attempt + 1 < attempts {
            sleep(Duration::from_secs(2));
        }
    }
    None
}

/// The app's own server status. Does not check the bundle: used after the
/// bundle check, and by `start`/`logs` which only need reachability.
fn local_status(ui: &Ui) -> Result<Value> {
    let rex = MacRex::new(ui)?;
    let output = rex.capture(&["server", "status", "--json"])?;
    rex::parse_json(&output)
}

fn local_status_with_socket(ui: &Ui) -> Result<(Value, Option<String>)> {
    let raw = local_status(ui)?;
    let socket = local_socket(&raw).ok();
    Ok((raw, socket))
}

/// A status that first validates the app bundle and its `CFBundleVersion`.
fn app_status(ui: &Ui) -> Result<Value> {
    checked_app_version()?;
    local_status(ui)
}

/// The pinned build is the minimum the CLI will call healthy. An older app can
/// still run, but its tsnet/status payload is not trusted until it updates.
fn checked_app_version() -> Result<u32> {
    let version = app_version()?;
    if version < MIN_VERSION {
        bail!(
            "Rex.app is version {version}, older than {MIN_VERSION}; open Rex and update it with Sparkle"
        );
    }
    Ok(version)
}

fn plist_path() -> PathBuf {
    Path::new(APP).join("Contents/Info.plist")
}

pub(crate) fn parse_bundle_version(text: &str) -> Option<u32> {
    // CFBundleVersion is period- or dash-separated. The build is not always
    // the last run (`2275.1` and `1.0.0-2275` both occur), so compare the
    // largest numeric component. A date-based version such as
    // `20261204.2275` would otherwise look newer than every build; values at
    // or above one million are dates, not build numbers.
    let parts: Vec<u32> = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<u32>().ok())
        .collect();
    let build = parts
        .iter()
        .filter(|part| **part < 1_000_000)
        .max()
        .copied();
    // A date can sit before or after the build (`20261204.2275` and
    // `2275.20261204.1` both occur), so take the largest build-sized
    // component wherever it appears. Once a date is present, a small suffix
    // is a version prefix, not a build: `1.0.0-20261204` has none.
    match build {
        Some(build) if !(parts.iter().any(|part| *part >= 1_000_000) && build < 1_000) => {
            Some(build)
        }
        _ => None,
    }
}

fn app_version() -> Result<u32> {
    let plist = plist_path();
    if !Path::new(APP).is_dir() {
        bail!("Rex.app is not installed; install it with `anix rex enable` or the host switch");
    }
    if !plist.is_file() {
        bail!(
            "{} is missing; reinstall Rex with `anix rex enable`",
            plist.display()
        );
    }
    let plist_text = plist.display().to_string();
    let text = proc::probe(
        "/usr/libexec/PlistBuddy",
        &["-c", "Print :CFBundleVersion", &plist_text],
    )
    .or_else(|| proc::probe("defaults", &["read", &plist_text, "CFBundleVersion"]))
    .context("could not read Rex.app CFBundleVersion")?;
    match parse_bundle_version(&text) {
        Some(version) => Ok(version),
        None if !text.chars().any(|c| c.is_ascii_digit()) => {
            bail!("Rex.app CFBundleVersion is not a number: {text:?}")
        }
        None => bail!("Rex.app CFBundleVersion has no build number below 1000000: {text:?}"),
    }
}

// ---------------------------------------------------------------------------
// Status, endpoint, hosts
// ---------------------------------------------------------------------------

pub(crate) fn status_code(ts: &rex::Tsnet) -> u8 {
    if rex::healthy_mac(ts) {
        0
    } else if rex::needs_action(ts)
        || ts.state.as_deref() == Some("disabled")
        || (ts.state.as_deref() == Some("running") && ts.allow_members != Some(false))
    {
        3
    } else {
        1
    }
}

fn print_tsnet(ui: &Ui, ts: &rex::Tsnet) {
    ui.info(&format!(
        "tsnet: {}",
        ts.state.as_deref().unwrap_or("not reported")
    ));
    ui.info(&format!(
        "HTTPS: {} {}",
        ts.https_state.as_deref().unwrap_or("not reported"),
        ts.https_url.as_deref().unwrap_or("")
    ));
    ui.info(&format!(
        "MagicDNS: {}",
        ts.dns_name.as_deref().unwrap_or("not reported")
    ));
    ui.info(&format!(
        "allow tailnet members: {}",
        match ts.allow_members {
            Some(true) => "true",
            Some(false) => "false",
            None => "not reported",
        }
    ));
    if let Some(auth) = &ts.auth_url {
        ui.info(&format!("auth URL: {auth}"));
    }
}

fn action_hint(ui: &Ui, ts: &rex::Tsnet) {
    if let Some(state) = &ts.state {
        ui.result(&format!("Rex tsnet state: {state}"));
    }
    if let Some(auth) = &ts.auth_url {
        ui.result(&format!("auth URL: {auth}"));
    }
    ui.hint(&format!("open {}", rex::SETTINGS_PATH));
}

fn flags(_ui: &Ui) -> Result<Option<HostFlags>> {
    match config::checkout_root(&env::current_dir().unwrap_or_else(|_| PathBuf::from("."))) {
        Some(root) => HostFlags::load(&root).map(Some),
        None => Ok(None),
    }
}

/// One health probe for the general `anix doctor` on macOS.
pub(crate) fn healthy_now(ui: &Ui) -> Result<bool> {
    let Some(flags) = flags(ui)? else {
        bail!("cannot read local/host.toml");
    };
    if !flags.rex {
        return Ok(true);
    }
    checked_app_version()?;
    let raw = local_status(ui)?;
    let ts = rex::tsnet(&raw);
    Ok(rex::healthy_mac(&ts) && identity_ok(ts.dns_name.as_deref(), HOSTNAME))
}

fn status(ui: &Ui) -> Result<u8> {
    let flags = match flags(ui) {
        Ok(Some(flags)) => flags,
        Err(error) => {
            if ui.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "configured": false,
                        "healthy": false,
                        "exit_code": 1,
                        "status": Value::Null,
                        "error": format!("{error:#}"),
                    }))?
                );
            } else {
                ui.fail(&format!("{error:#}"));
                ui.hint("fix local/host.toml, then rerun");
            }
            return Ok(1);
        }
        Ok(None) => {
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
        }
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

    if let Err(error) = checked_app_version() {
        if ui.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "configured": true,
                    "healthy": false,
                    "exit_code": 3,
                    "status": Value::Null,
                    "error": format!("{error:#}"),
                }))?
            );
        } else {
            ui.fail(&format!("{error:#}"));
            ui.hint("install Rex with `anix rex enable` or the host switch");
        }
        return Ok(3);
    }
    let raw = match local_status(ui) {
        Ok(raw) => raw,
        Err(error) => {
            if ui.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "configured": true,
                        "healthy": false,
                        "exit_code": 1,
                        "status": Value::Null,
                        "error": format!("{error:#}"),
                    }))?
                );
            } else {
                ui.fail(&format!("Rex is not reachable: {error:#}"));
                ui.hint("start it with `anix rex start`, or open Rex");
            }
            return Ok(1);
        }
    };
    let ts = rex::tsnet(&raw);
    let mut code = status_code(&ts);
    let identity = identity_ok(ts.dns_name.as_deref(), HOSTNAME);
    if code == 0 && !identity {
        code = 3;
    }

    if ui.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "configured": true,
                "healthy": rex::healthy_mac(&ts) && identity,
                "identity_ok": identity,
                "exit_code": code,
                "status": rex::redact_status_json(raw),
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
            .map(rex::redact_key_tokens)
            .filter(|error| !error.trim().is_empty())
        {
            rows.push(("tsnet error", error));
        }
        if let Some(auth) = &ts.auth_url {
            rows.push(("auth URL", auth.clone()));
        }
        ui.key_values(&rows);
        if rex::healthy_mac(&ts) && !identity {
            ui.warn(&format!(
                "tsnet node is {}, not {HOSTNAME}",
                ts.dns_name.as_deref().unwrap_or("unknown")
            ));
            ui.hint("rename it in Rex → Settings → Server → Tailscale, or accept the -1 suffix");
        }
        if rex::needs_action(&ts) {
            if ts.auth_url.is_some() {
                ui.hint("open the auth URL, then rerun `anix rex status`");
            }
            ui.hint(&format!("open {}", rex::SETTINGS_PATH));
        }
        if ts.state.as_deref() == Some("disabled") {
            ui.hint("tsnet is off; run `anix rex repair --login` to enroll");
        }
        if code == 1 {
            ui.hint("start it with `anix rex start`, or open Rex");
        }
    }
    Ok(code)
}

/// Accept the shared name, including the tailnet's numeric collision suffix
/// (`-1`, then `-2`) used when two Macs try to claim the same Rex node name.
pub(crate) fn identity_ok(dns_name: Option<&str>, wanted: &str) -> bool {
    let Some(label) = dns_name
        .map(|name| name.trim_end_matches('.'))
        .and_then(|name| name.split('.').next())
        .filter(|label| !label.is_empty())
    else {
        return false;
    };
    if label.eq_ignore_ascii_case(wanted) {
        return true;
    }
    let label = label.to_ascii_lowercase();
    let wanted = wanted.to_ascii_lowercase();
    label
        .strip_prefix(&wanted)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|suffix| !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()))
}

/// Host nodes use their exact shared name; only Rex nodes accept a collision
/// suffix.
fn host_exact(name: Option<&str>, wanted: &str) -> bool {
    name
        .map(|name| name.trim_end_matches('.'))
        .and_then(|name| name.split('.').next())
        .is_some_and(|label| label.eq_ignore_ascii_case(wanted))
}

/// The tailnet identity is the DNS label when one exists; `HostName` alone
/// can stay exact while the DNS name gains a collision suffix.
fn host_identity(hostname: Option<&str>, dns_name: Option<&str>, wanted: &str) -> bool {
    // Tailscale emits `"DNSName": ""` while MagicDNS is off or not yet
    // assigned. An empty string is not a name; fall back to HostName.
    match dns_name.filter(|dns| !dns.trim().is_empty()) {
        Some(dns) => host_exact(Some(dns), wanted),
        None => host_exact(hostname, wanted),
    }
}

fn endpoint(ui: &Ui) -> Result<u8> {
    match flags(ui)? {
        Some(flags) if !flags.rex => {
            ui.fail("Rex: disabled in local/host.toml");
            ui.hint("run `anix rex enable` or the host install to enable it");
            return Ok(3);
        }
        Some(_) => {}
        None => {
            ui.hint("no anix checkout; run anix install first");
            return Ok(3);
        }
    }
    if let Err(error) = checked_app_version() {
        ui.fail(&format!("{error:#}"));
        return Ok(3);
    }
    let raw = match local_status(ui) {
        Ok(raw) => raw,
        Err(_) => return host_fallback(ui),
    };
    let ts = rex::tsnet(&raw);
    // A node waiting for login or with tsnet off needs that action first; an
    // older app may omit the members field entirely, so only enforce it on the
    // path that can report success.
    if rex::needs_action(&ts) {
        action_hint(ui, &ts);
        return Ok(3);
    }
    if ts.state.as_deref() == Some("disabled") {
        action_hint(ui, &ts);
        return Ok(3);
    }
    if let (Some(url), Some("available")) = (ts.https_url.as_deref(), ts.https_state.as_deref()) {
        if ts.allow_members != Some(false) {
            ui.fail("Rex tsnet does not report tailnet members off; the endpoint is not verified");
            ui.hint(&format!(
                "open {} and turn off Allow tailnet members",
                rex::SETTINGS_PATH
            ));
            return Ok(3);
        }
        ui.result(&format!("Rex endpoint: {url}"));
        ui.info("Rex → Add Remote Host: use the URL above");
        return Ok(0);
    }
    if let Some(dns) = &ts.dns_name {
        ui.result(&format!(
            "Rex endpoint (unverified): https://{}",
            dns.trim_end_matches('.')
        ));
        ui.hint("HTTPS is not available yet; this name comes from tailscale.dns_name");
        return Ok(3);
    }
    if let Some(state) = &ts.state {
        ui.fail(&format!("Rex tsnet state: {state}"));
        action_hint(ui, &ts);
        return Ok(3);
    }
    host_fallback(ui)
}

/// A down app server is not automatically an action: the host node may still
/// let the user reach the app on another machine. Never print a bare name.
fn host_fallback(ui: &Ui) -> Result<u8> {
    let status = match tailscale::status_json(ui) {
        Ok(status) => status,
        Err(error) => {
            ui.fail(&format!(
                "Rex is down and the host node is unavailable: {error:#}"
            ));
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
    let name = crate::rex::rex_peer_dns(&status, suffix, HOSTNAME);
    ui.result(&format!(
        "Rex app server is down; Rex-node fallback (unverified): https://{name}"
    ));
    ui.hint("open Rex, then verify with `anix rex endpoint`");
    Ok(3)
}

/// `REX_HOME` is the CLI's host-list target, never a server target. Validate an
/// explicit value with `hosts --json` and require `home.reached`.
fn home_endpoint(ui: &Ui) -> Result<String> {
    let program = rex::bin()?;
    if let Some(value) = env::var_os("REX_HOME") {
        let value = value.to_string_lossy().to_string();
        if value.is_empty() {
            bail!("REX_HOME is empty");
        }
        let output = capture_with_home(&program, &value, &["hosts", "--json"])?;
        let raw = rex::parse_json(&output).with_context(|| {
            format!("REX_HOME={value} did not return a host list; unset it or fix the endpoint")
        })?;
        if raw
            .get("home")
            .and_then(|home| home.get("reached"))
            .and_then(Value::as_bool)
            != Some(true)
        {
            bail!(
                "REX_HOME={value} is not reachable; start the host tailnet, or unset REX_HOME"
            );
        }
        return Ok(value);
    }
    let raw = app_status(ui)?;
    local_socket(&raw)
}

fn hosts_list(ui: &Ui) -> Result<u8> {
    let home = match home_endpoint(ui) {
        Ok(home) => home,
        Err(error) => {
            ui.fail(&format!("Rex is not reachable: {error:#}"));
            ui.hint("start it with `anix rex start`, or open Rex");
            return Ok(3);
        }
    };
    let program = rex::bin()?;
    let output = capture_with_home(&program, &home, &["hosts", "--json"])?;
    let raw = match rex::parse_json(&output) {
        Ok(raw) => raw,
        Err(error) => {
            ui.fail(&format!("Rex returned no host list: {error:#}"));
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
        return Ok(3);
    }
    let entries = rex::entries(&raw);
    if entries.is_empty() {
        ui.result("no hosts in the Rex CLI list");
    } else {
        let rows: Vec<Vec<String>> = entries
            .into_iter()
            .map(|entry| {
                vec![
                    rex::entry_name(entry).unwrap_or_else(|| "unknown".to_string()),
                    rex::entry_endpoint(entry).unwrap_or_else(|| "no endpoint".to_string()),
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
        Ok(status) if rex::backend_running(&status) => Some(status),
        Ok(status) => {
            let state = status
                .get("BackendState")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            ui.fail(&format!(
                "host Tailscale is {state}; there is no local Rex route"
            ));
            print_unverified(ui);
            return Ok(3);
        }
        Err(error) => {
            ui.fail(&format!("host Tailscale is unavailable: {error:#}"));
            print_unverified(ui);
            return Ok(3);
        }
    };
    let home = match home_endpoint(ui) {
        Ok(home) => home,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            print_unverified(ui);
            return Ok(3);
        }
    };
    let program = rex::bin()?;
    let output = capture_with_home(&program, &home, &["hosts", "check", "--json"])?;
    let raw = match rex::parse_json(&output) {
        Ok(raw) => raw,
        Err(error) => {
            let text = format!("{error:#}");
            if text.to_ascii_lowercase().contains("permission denied") {
                ui.fail("cannot read the Rex local socket: permission denied");
                return Ok(3);
            }
            ui.fail(&format!("Rex is down or returned no host check: {text}"));
            return Ok(1);
        }
    };
    if rex::entries(&raw).is_empty() {
        let Some(route) = route.as_ref() else {
            ui.fail("no hosts and host Tailscale reports no MagicDNS suffix");
            return Ok(3);
        };
        return probe_builtin(ui, &program, route);
    }
    Ok(rex::check_entries(ui, &raw))
}

fn probe_builtin(ui: &Ui, program: &str, route: &Value) -> Result<u8> {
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
    let name = crate::rex::rex_peer_dns(route, suffix, HOSTNAME);
    let url = format!("https://{name}");
    ui.result(&format!("no hosts; probing {url}"));
    let args = vec![
        "-S".to_string(),
        url,
        "--autostart=false".to_string(),
        "whoami".to_string(),
    ];
    let output = capture_cleared(program, &args)?;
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
    if let Ok(raw) = local_status(ui) {
        let ts = rex::tsnet(&raw);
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
    if printed {
        ui.hint("app/server reachable, CLI cannot route over the host node");
    } else {
        ui.result("no verified or unverified Rex endpoint is available from this route");
    }
    ui.hint("the CLI cannot route over the host node until it is running");
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

fn wait_for_quit(attempts: u32) -> bool {
    for attempt in 0..attempts {
        if !app_running() {
            return true;
        }
        if attempt + 1 < attempts {
            sleep(Duration::from_millis(500));
        }
    }
    !app_running()
}

/// Quit the GUI. The app owns the server, so quitting is the stop. Falls back
/// to `pkill` when AppleScript cannot reach the app.
fn quit_app(ui: &Ui) -> Result<bool> {
    if ui.dry_run {
        ui.would("quit Rex");
        return Ok(true);
    }
    if !app_running() {
        return Ok(true);
    }
    let _ = ui.run("osascript", &["-e", "quit app \"Rex\""]);
    if wait_for_quit(20) {
        return Ok(true);
    }
    let _ = ui.run("pkill", &["-x", "Rex"]);
    Ok(wait_for_quit(20))
}

fn start(ui: &Ui) -> Result<u8> {
    if ui.dry_run {
        ui.would("open Rex and wait for its app server");
        return Ok(0);
    }
    if local_status(ui).is_ok() {
        ui.ok("Rex app server is already reachable");
        return Ok(0);
    }
    if app_running() {
        ui.info("Rex is running but its app server is stopped; restarting it");
        if !quit_app(ui)? {
            ui.fail("Rex is running but did not quit");
            return Ok(1);
        }
    }
    if !open_app(ui)? {
        ui.fail("could not open Rex.app");
        return Ok(1);
    }
    match wait_for_status(ui, 30) {
        Some(_) => {
            ui.ok("Rex opened and its server is reachable");
            Ok(0)
        }
        None => {
            ui.warn("Rex opened, but its server is not reachable yet");
            ui.hint("give it a moment, then run `anix rex status`");
            Ok(3)
        }
    }
}

fn stop(ui: &Ui, confirm: bool) -> Result<u8> {
    if ui.dry_run {
        ui.would("quit Rex; the app owns the server");
        return Ok(0);
    }
    if !app_running() {
        ui.info("Rex is not running; nothing to stop");
        return Ok(0);
    }
    if confirm && !ui.assume_yes {
        if !std::io::stdin().is_terminal() {
            ui.warn("not a terminal; pass --yes to quit Rex");
            return Ok(3);
        }
        if !ui.ask("Quit Rex? Running Rex sessions end.", false)? {
            return Ok(0);
        }
    }
    if !quit_app(ui)? {
        ui.fail("Rex did not quit");
        return Ok(1);
    }
    ui.ok("Rex quit; its app server is stopped");
    ui.hint("`anix rex start` opens it again");
    Ok(0)
}

fn restart(ui: &Ui) -> Result<u8> {
    if ui.dry_run {
        ui.would("quit Rex, wait for exit, then open it again");
        return Ok(0);
    }
    if !app_running() {
        return start(ui);
    }
    if !ui.assume_yes {
        if !std::io::stdin().is_terminal() {
            ui.warn("not a terminal; pass --yes to restart Rex");
            return Ok(3);
        }
        if !ui.ask("Restart Rex? Running Rex sessions end.", false)? {
            return Ok(0);
        }
    }
    if !quit_app(ui)? {
        ui.fail("Rex did not quit");
        return Ok(1);
    }
    start(ui)
}

fn logs(ui: &Ui, options: &crate::rex::LogsArgs) -> Result<u8> {
    if let Ok((_, socket)) = local_status_with_socket(ui) {
        if let Some(socket) = socket {
            if !options.follow {
                let rex = MacRex::new(ui)?;
                // The app starts its own server, so `server logs` often has
                // nothing to show. Do not let an empty success hide the
                // unified-log fallback below.
                let output = rex.capture_target(&socket, &["server", "logs"])?;
                if output.status.success() && !output.stdout.trim().is_empty() {
                    print!("{}", output.stdout);
                    return Ok(0);
                }
            }
        }
    }
    ui.info("Rex app log directory: ~/Library/Logs/Rex");
    ui.info(
        "Rex app support: ~/Library/Application Support/com.superlogical.rex",
    );
    if options.follow {
        let ran = ui.run("log", &["stream", "--level", "debug", "--predicate", PREDICATE])?;
        return Ok(if ran.ok() { 0 } else { 1 });
    }
    let ran = ui.run(
        "log",
        &["show", "--last", "1h", "--predicate", PREDICATE],
    )?;
    Ok(if ran.ok() { 0 } else { 1 })
}

fn config_check(ui: &Ui, args: &crate::rex::ConfigCheckArgs) -> Result<u8> {
    let program = rex::bin()?;
    let default_path = env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config/rex/init.lua");
    let path = args
        .path
        .clone()
        .unwrap_or_else(|| default_path.display().to_string());
    let ran = ui.run_env(
        &program,
        &["--autostart=false", "config", "check", path.as_str()],
        &REX_ENV,
    )?;
    Ok(if ran.ok() { 0 } else { 1 })
}

fn config_reload(ui: &Ui) -> Result<u8> {
    let raw = match app_status(ui) {
        Ok(raw) => raw,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    let socket = match local_socket(&raw) {
        Ok(socket) => socket,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    let rex = MacRex::new(ui)?;
    let output = rex.capture_target(&socket, &["config", "reload"])?;
    if output.status.success() {
        ui.ok("Rex config reloaded");
        return Ok(0);
    }
    let text = output.stderr.trim();
    ui.fail(&format!("Rex config reload failed: {text}"));
    if text.to_ascii_lowercase().contains("403")
        || text.to_ascii_lowercase().contains("forbidden")
        || text.to_ascii_lowercase().contains("permission")
    {
        ui.hint("local-only methods need the app's Unix listener, not a TCP target");
        return Ok(3);
    }
    Ok(1)
}

// ---------------------------------------------------------------------------
// Doctor
// ---------------------------------------------------------------------------

fn doctor(ui: &Ui) -> Result<u8> {
    let flags = match flags(ui)? {
        Some(flags) => flags,
        None => {
            ui.hint("no anix checkout; run anix install first");
            return Ok(3);
        }
    };
    if !flags.rex {
        ui.result("Rex: disabled in local/host.toml; nothing to check");
        return Ok(0);
    }
    let root = match checkout_root() {
        Some(root) => root,
        None => {
            ui.fail("no anix checkout; cannot read local/host.toml");
            return Ok(3);
        }
    };

    let mut hard = false;
    let mut actions = false;
    let mut tsnet_healthy = false;

    match app_version() {
        Ok(version) => {
            if version < MIN_VERSION {
                ui.result(&format!(
                    "Rex.app: version {version}, older than {MIN_VERSION}"
                ));
                ui.hint("open Rex and update it with Sparkle");
                actions = true;
            } else {
                ui.result(&format!("Rex.app: version {version}"));
            }
        }
        Err(error) => {
            ui.result(&format!("Rex.app: {error:#}"));
            ui.hint("install Rex with `anix rex enable` or the host switch");
            hard = true;
        }
    }

    match local_status(ui) {
        Ok(raw) => {
            let ts = rex::tsnet(&raw);
            if rex::healthy_mac(&ts) {
                tsnet_healthy = true;
                ui.result("Rex app server: reachable, tsnet healthy");
            } else if rex::needs_action(&ts) {
                ui.result("Rex tsnet: action needed");
                action_hint(ui, &ts);
                actions = true;
            } else {
                ui.result(&format!(
                    "Rex tsnet: {}",
                    ts.state.as_deref().unwrap_or("not reported")
                ));
                ui.hint(&format!("open {}", rex::SETTINGS_PATH));
                actions = true;
            }
            let identity = identity_ok(ts.dns_name.as_deref(), HOSTNAME);
            if identity {
                ui.result(&format!("Rex tsnet identity: {HOSTNAME}"));
            } else {
                ui.result(&format!(
                    "Rex tsnet identity: {}",
                    ts.dns_name.as_deref().unwrap_or("not reported")
                ));
                ui.hint("expect rex-amac (a -1 suffix is accepted)");
                actions = true;
            }
            if ts.https_state.as_deref() == Some("available") && ts.https_url.is_some() {
                ui.result(&format!(
                    "Rex HTTPS: {}",
                    ts.https_url.as_deref().unwrap_or("")
                ));
            } else {
                ui.result("Rex HTTPS: not available");
                ui.hint("enable HTTPS in the tailnet admin console and MagicDNS");
                actions = true;
            }
            if ts.allow_members == Some(false) {
                ui.result("Rex allow tailnet members: false");
            } else if ts.allow_members == Some(true) {
                ui.result("Rex allow tailnet members is true");
                ui.hint(&format!(
                    "turn off Allow tailnet members in {}",
                    rex::SETTINGS_PATH
                ));
                actions = true;
            } else {
                ui.result("Rex allow tailnet members: not reported");
                ui.hint(&format!("check {}", rex::SETTINGS_PATH));
                actions = true;
            }
        }
        Err(error) => {
            ui.result(&format!("Rex app server: not reachable: {error:#}"));
            ui.hint("`anix rex start` opens Rex");
            hard = true;
        }
    }

    for label in AGENTS {
        let (loaded, installed) = launchagent_status(label);
        if loaded {
            ui.result(&format!("LaunchAgent: {label}"));
        } else if installed {
            ui.result(&format!("LaunchAgent: {label} is installed but not loaded"));
            ui.hint("log out and back in, or run the host switch");
            actions = true;
        } else {
            ui.result(&format!("LaunchAgent: {label} is not installed"));
            ui.hint("run `anix rex enable` or the host switch to install all four agents");
            actions = true;
        }
    }

    if let Some(mismatch) = prefs_mismatch() {
        ui.result(&format!("Rex preferences: {mismatch}"));
        ui.hint("run `anix rex repair --login` in a GUI session to rewrite them");
        actions = true;
    }

    if flags.tailscale {
        host_tailscale_checks(ui, &mut actions);
    } else {
        ui.result("host Tailscale: off in local/host.toml");
        ui.hint("SSH and the NFS mount need the host node; run `anix tailscale enable`");
    }

    if tsnet_healthy {
        ui.result("tailscale-authkey: not needed while tsnet is healthy");
    } else {
        let nix = Nix::new(ui, &root, "amac");
        let secrets = Secrets::new(&nix);
        if secrets.tailscale_key().is_err() {
            ui.result("tailscale-authkey: not readable from sops");
            ui.hint("restore the age key from Apple Passwords, or log in through Rex → Settings → Server → Tailscale");
            actions = true;
        } else {
            ui.result("tailscale-authkey: readable");
        }
    }

    Ok(if hard {
        1
    } else if actions {
        3
    } else {
        0
    })
}

fn agent_plist(label: &str) -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from).map(|home| {
        home.join("Library/LaunchAgents")
            .join(format!("{label}.plist"))
    })
}

fn launchagent_status(label: &str) -> (bool, bool) {
    let loaded = gui_uid().is_some_and(|uid| {
        run_ok("launchctl", &["print", &format!("gui/{uid}/{label}")])
    });
    let installed = agent_plist(label).is_some_and(|path| path.is_file());
    (loaded, installed)
}

fn host_tailscale_checks(ui: &Ui, actions: &mut bool) {
    let status = match tailscale::status_json(ui) {
        Ok(status) => status,
        Err(error) => {
            ui.result(&format!("host Tailscale: unavailable: {error:#}"));
            ui.hint("run `anix tailscale enable`");
            *actions = true;
            return;
        }
    };
    let state = status
        .get("BackendState")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if state != "Running" {
        ui.result(&format!("host Tailscale: {state}"));
        ui.hint("run `anix tailscale enable`");
        *actions = true;
        return;
    }
    ui.result("host Tailscale: running");
    let self_node = status.get("Self");
    let hostname = self_node
        .and_then(|node| node.get("HostName"))
        .and_then(Value::as_str);
    let dns = self_node
        .and_then(|node| node.get("DNSName"))
        .and_then(Value::as_str);
    let identity = host_identity(hostname, dns, "amac");
    if identity {
        ui.result(&format!(
            "host node: {} ({})",
            hostname.unwrap_or("amac"),
            dns.unwrap_or("no DNS name")
        ));
    } else {
        let label = dns
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .and_then(|name| name.trim_end_matches('.').split('.').next())
            .or(hostname)
            .unwrap_or("unknown");
        ui.result(&format!(
            "host node: {label} (HostName {}); expected amac",
            hostname.unwrap_or("unknown")
        ));
        *actions = true;
    }
    match status.get("MagicDNSSuffix").and_then(Value::as_str) {
        Some(suffix) if !suffix.trim_matches('.').is_empty() => {
            ui.result(&format!("host MagicDNS: {}", suffix.trim_end_matches('.')))
        }
        _ => {
            ui.result("host MagicDNS: not reported");
            *actions = true;
        }
    }
    let expiry = self_node
        .and_then(|node| node.get("KeyExpiry"))
        .and_then(Value::as_str);
    match expiry_state(expiry, &utc_now()) {
        Expiry::Expired => {
            ui.result("host node key: expired");
            ui.hint("re-auth the host node in the tailnet admin console");
            *actions = true;
        }
        Expiry::Today => {
            ui.result("host node key: expires today");
            ui.hint("re-auth the host node in the tailnet admin console");
            *actions = true;
        }
        Expiry::Ok => ui.result("host node key: not expired"),
        Expiry::Unknown => ui.result("host node key expiry: not locally available"),
        Expiry::Invalid => {
            ui.result("host node key expiry: not a valid timestamp");
            *actions = true;
        }
    }
    if has_peer(&status, "apc") {
        ui.result("Windows node: apc");
    } else {
        // A missing Windows node is a warning, matching Linux doctor: the
        // Linux and Mac hosts do not depend on apc.
        ui.result("Windows node: apc not announced");
    }
}

fn has_peer(status: &Value, wanted: &str) -> bool {
    status
        .get("Peer")
        .and_then(Value::as_object)
        .is_some_and(|peers| {
            peers.values().any(|node| {
                host_identity(
                    node.get("HostName").and_then(Value::as_str),
                    node.get("DNSName").and_then(Value::as_str),
                    wanted,
                )
            })
        })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Expiry {
    Expired,
    Today,
    Ok,
    Unknown,
    Invalid,
}

/// `KeyExpiry` is RFC 3339 UTC. Compare parsed instants so a fractional
/// second or a numeric offset cannot sort before an earlier-looking string.
pub(crate) fn expiry_state(expiry: Option<&str>, now: &str) -> Expiry {
    let Some(expiry) = expiry.map(str::trim).filter(|text| !text.is_empty()) else {
        return Expiry::Unknown;
    };
    if expiry.starts_with("0001-01-01") {
        return Expiry::Ok;
    }
    let Some(expiry_seconds) = crate::probe::parse_rfc3339(expiry) else {
        return Expiry::Invalid;
    };
    let Some(now_seconds) = crate::probe::parse_rfc3339(now) else {
        return Expiry::Unknown;
    };
    // A key expiring later in the same second is today, not expired.
    if expiry_seconds < now_seconds {
        return Expiry::Expired;
    }
    if expiry_seconds.div_euclid(86_400) == now_seconds.div_euclid(86_400) {
        Expiry::Today
    } else {
        Expiry::Ok
    }
}

fn utc_now() -> String {
    proc::probe("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"]).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Preferences and LaunchAgents
// ---------------------------------------------------------------------------

fn pref(key: &str) -> Option<String> {
    proc::probe("defaults", &["read", PREF_DOMAIN, key])
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn truthy(value: &str) -> bool {
    matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

/// A readable but wrong preference is an action. All three absent is the
/// first-run state: the login LaunchAgent writes them, so nothing is wrong yet.
pub(crate) fn prefs_mismatch_values(
    enabled: Option<&str>,
    hostname: Option<&str>,
    members: Option<&str>,
) -> Option<String> {
    let mut wrong = Vec::new();
    if enabled.is_some_and(|value| !truthy(value)) {
        wrong.push(format!("{PREF_ENABLED} is not true"));
    }
    if enabled.is_some_and(truthy) && hostname.is_none() {
        wrong.push(format!("{PREF_HOSTNAME} is not set"));
    }
    // Member policy only matters while tsnet is enabled. A user who turned
    // tsnet off deliberately should not see a member mismatch.
    if enabled.is_some_and(truthy) && members.is_none() {
        wrong.push(format!("{PREF_MEMBERS} is not set"));
    }
    if hostname.is_some_and(|value| !identity_ok(Some(value), HOSTNAME)) {
        wrong.push(format!("{PREF_HOSTNAME} is not {HOSTNAME}"));
    }
    if members.is_some_and(truthy) {
        wrong.push(format!("{PREF_MEMBERS} is not false"));
    }
    if wrong.is_empty() {
        None
    } else {
        Some(wrong.join("; "))
    }
}

fn prefs_mismatch() -> Option<String> {
    prefs_mismatch_values(
        pref(PREF_ENABLED).as_deref(),
        pref(PREF_HOSTNAME).as_deref(),
        pref(PREF_MEMBERS).as_deref(),
    )
}

/// `tailnet-enabled` is the only preference that changes the app's startup
/// mode. If it is absent (or any visible pref is wrong), the retry agent must
/// keep trying to write it even while tsnet is otherwise healthy.
fn prefs_incomplete() -> bool {
    pref(PREF_ENABLED).is_none()
        || pref(PREF_HOSTNAME).is_none()
        || pref(PREF_MEMBERS).is_none()
        || prefs_mismatch().is_some()
}

fn gui_uid() -> Option<String> {
    proc::probe("id", &["-u"]).filter(|uid| !uid.is_empty())
}

fn gui_session() -> Option<String> {
    let uid = gui_uid()?;
    // This is the user's own GUI domain. `launchctl asuser` is a root-only
    // operation; the login/retry agents already run as the user.
    run_ok("launchctl", &["print", &format!("gui/{uid}")]).then_some(uid)
}

/// Before key enrolment, only the name and member policy may be written.
/// `tailnet-enabled=true` changes the app into a mode that can create
/// `needs_login`, so it must never happen before the key call.
fn apply_pre_enrol_prefs(ui: &Ui) -> Result<u8> {
    apply_prefs_values(ui, false)
}

/// After the tsnet node is healthy (key enrolment or a GUI login), write the
/// full persistent preference set.
fn apply_prefs(ui: &Ui) -> Result<u8> {
    apply_prefs_values(ui, true)
}

fn apply_prefs_values(ui: &Ui, include_enabled: bool) -> Result<u8> {
    let Some(uid) = gui_session() else {
        ui.hint("no GUI session; Rex preferences were not written");
        ui.hint("run `anix rex repair --login` from the Mac's own GUI session");
        return Ok(3);
    };
    // Write the name and policy first; `tailnet-enabled` is last so a partial
    // failure cannot leave the app enabled with the wrong hostname.
    let mut wanted = vec![
        (PREF_HOSTNAME, HOSTNAME, None),
        (PREF_MEMBERS, "false", Some("-bool")),
    ];
    if include_enabled {
        wanted.push((PREF_ENABLED, "true", Some("-bool")));
    }
    for (key, value, kind) in &wanted {
        // Keep an effective collision name (`rex-amac-1`) instead of rewriting
        // it to `rex-amac` on every login. `pref_value_matches` accepts both.
        if *key == PREF_HOSTNAME
            && pref(key).is_some_and(|actual| identity_ok(Some(&actual), HOSTNAME))
        {
            continue;
        }
        if !defaults_write(&uid, key, value, *kind) {
            ui.hint(&format!(
                "could not write {PREF_DOMAIN} {key} through the GUI session"
            ));
            ui.hint("run `anix rex repair --login` from the Mac's own GUI session");
            return Ok(3);
        }
    }
    let mut wrong = Vec::new();
    for (key, value, kind) in &wanted {
        match defaults_read(&uid, key) {
            Some(actual) if pref_value_matches(key, value, *kind, &actual) => {}
            Some(actual) => wrong.push(format!("{key} is {actual}, expected {value}")),
            None => {
                ui.hint(&format!(
                    "could not determine the effective defaults domain for {key}"
                ));
                return Ok(3);
            }
        }
    }
    if !wrong.is_empty() {
        ui.warn(&format!("Rex preferences did not verify: {}", wrong.join("; ")));
        ui.hint("run `anix rex repair --login` from the Mac's own GUI session");
        return Ok(3);
    }
    ui.ok(&format!("Rex preferences: {HOSTNAME}, tailnet members off"));
    Ok(0)
}

fn pref_value_matches(key: &str, expected: &str, kind: Option<&str>, actual: &str) -> bool {
    // The app may store the effective collision name (`rex-amac-1`).
    if key == PREF_HOSTNAME {
        return identity_ok(Some(actual), expected);
    }
    match kind {
        Some(_) => truthy(actual) == (expected == "true"),
        None => actual == expected,
    }
}

fn defaults_write(uid: &str, key: &str, value: &str, kind: Option<&str>) -> bool {
    defaults_write_with(Path::new("/usr/bin/defaults"), uid, key, value, kind)
}

fn defaults_write_with(
    bin: &Path,
    uid: &str,
    key: &str,
    value: &str,
    kind: Option<&str>,
) -> bool {
    // `launchctl asuser` is a root-only operation and cannot write another
    // user's preferences reliably; the login and retry agents already run as
    // the target user, so direct execution is the supported path.
    if gui_uid().as_deref() != Some(uid) {
        return false;
    }
    let mut args = vec![
        "write".to_string(),
        PREF_DOMAIN.to_string(),
        key.to_string(),
    ];
    if let Some(kind) = kind {
        args.push(kind.to_string());
    }
    args.push(value.to_string());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_ok(&bin.display().to_string(), &refs)
}

fn defaults_read(uid: &str, key: &str) -> Option<String> {
    defaults_read_with(Path::new("/usr/bin/defaults"), uid, key)
}

fn defaults_read_with(bin: &Path, uid: &str, key: &str) -> Option<String> {
    if gui_uid().as_deref() != Some(uid) {
        return None;
    }
    proc::probe(&bin.display().to_string(), &["read", PREF_DOMAIN, key])
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn bootout(uid: &str, label: &str) -> bool {
    proc::run(
        "launchctl",
        &["bootout", &format!("gui/{uid}/{label}")],
        Mode::Capture,
    )
    .map(|output| output.success())
    .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Enrolment state machine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Enrol {
    pub version: u32,
    pub hostname: String,
    pub key_sha256: Option<String>,
    pub at: Option<i64>,
    pub session_started: Option<i64>,
    pub attempts: u32,
    pub last_attempt: Option<i64>,
    pub last_healthy: Option<i64>,
    pub retry_due: bool,
    pub in_progress: bool,
}

impl Enrol {
    fn normalize(&mut self) {
        if self.version == 0 {
            self.version = ENROL_VERSION;
        }
        if self.hostname.is_empty() {
            self.hostname = HOSTNAME.to_string();
        }
    }

    /// An attempt older than a day is not a live budget: clear it and schedule
    /// a fresh three-attempt budget.
    pub fn expire(&mut self, now: i64) {
        if let Some(last) = self.last_attempt {
            if now.saturating_sub(last) > 24 * 60 * 60 {
                self.attempts = 0;
                self.last_attempt = None;
                self.retry_due = true;
            }
        }
    }

    /// A pending failure is a failed attempt newer than the last healthy point.
    pub fn pending(&self) -> bool {
        self.attempts > 0 && self.last_attempt > self.last_healthy
    }

    pub fn actionable(&self) -> bool {
        self.attempts < 3 && (self.retry_due || self.pending())
    }

    pub fn mark_healthy(&mut self, now: i64) {
        self.attempts = 0;
        self.last_attempt = None;
        self.retry_due = false;
        self.in_progress = false;
        self.last_healthy = Some(now);
        self.normalize();
    }

    /// A successful login enrolment is not a health proof: clear the pending
    /// budget and retry flag, but never write `last_healthy`.
    pub fn mark_login_success(&mut self) {
        self.attempts = 0;
        self.last_attempt = None;
        self.retry_due = false;
        self.in_progress = false;
        self.normalize();
    }

    /// Write-ahead record: count the attempt before the child runs, so a crash
    /// cannot silently retry forever. Expiry runs first so a stale three-attempt
    /// record becomes attempt one, not four.
    pub fn write_ahead(&mut self, now: i64, key_sha256: &str, reset: bool) {
        self.normalize();
        self.expire(now);
        if reset {
            // An explicit `anix rex enable`/repair starts a fresh three-attempt
            // budget, so a failed recovery does not leave the retry agent dead
            // for another day.
            self.attempts = 0;
            self.last_attempt = None;
        }
        let key_changed = self
            .key_sha256
            .as_deref()
            .is_some_and(|previous| previous != key_sha256);
        let hostname_changed = self.hostname != HOSTNAME;
        if key_changed || hostname_changed {
            self.attempts = 0;
            self.last_attempt = None;
            self.last_healthy = None;
            self.retry_due = true;
        }
        self.attempts += 1;
        self.in_progress = true;
        self.last_attempt = Some(now);
        self.key_sha256 = Some(key_sha256.to_string());
        self.hostname = HOSTNAME.to_string();
        self.normalize();
    }

    pub fn finish_failure(&mut self) {
        self.in_progress = false;
        self.normalize();
    }

    pub fn record_login(&mut self, now: i64) {
        self.session_started = Some(now);
        self.at.get_or_insert(now);
        self.normalize();
    }
}

struct Lock {
    file: File,
}

impl Lock {
    fn acquire(root: &Path) -> Result<Self> {
        let path = root.join(LOCK_REL);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("could not open {}", path.display()))?;
        // A hung login/retry child must not block every future agent forever.
        // Try for a bounded minute, then report the lock holder's path.
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(Self { file });
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::WouldBlock {
                return Err(error).with_context(|| format!("could not lock {}", path.display()));
            }
            if Instant::now() >= deadline {
                bail!(
                    "timed out waiting for the Rex enrolment lock {}; another login or retry is still running",
                    path.display()
                );
            }
            sleep(Duration::from_millis(250));
        }
    }
}

impl Lock {
    fn read(&self, root: &Path) -> Result<Enrol> {
        read_enrol_locked(root)
    }

    fn write(&self, root: &Path, enrol: &Enrol) -> Result<()> {
        write_enrol_locked(root, enrol)
    }

    fn mutate<F>(&self, root: &Path, edit: F) -> Result<Enrol>
    where
        F: FnOnce(&mut Enrol),
    {
        let mut enrol = self.read(root)?;
        edit(&mut enrol);
        enrol.normalize();
        self.write(root, &enrol)?;
        Ok(enrol)
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn enrol_path(root: &Path) -> PathBuf {
    root.join(ENROL_REL)
}

fn read_enrol_locked(root: &Path) -> Result<Enrol> {
    let path = enrol_path(root);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Enrol::default()),
        Err(error) => return Err(error).with_context(|| format!("could not read {}", path.display())),
    };
    // A corrupt record is absent, not a hard failure: the next write replaces it.
    Ok(serde_json::from_str(&text).unwrap_or_default())
}

fn write_enrol_locked(root: &Path, enrol: &Enrol) -> Result<()> {
    let path = enrol_path(root);
    // `anix mac` can restore this file as a symlink to a dotfile. Replace the
    // final target, not the link, or the first agent write detaches it.
    let path = crate::host::write_target(&path)?;
    let parent = path.parent().context("the enrolment file has no parent")?;
    fs::create_dir_all(parent)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!(
        ".rex-enrol.{}.{}.tmp",
        std::process::id(),
        stamp
    ));
    let contents = serde_json::to_string_pretty(enrol)?;
    let write = || -> Result<()> {
        let mut handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .with_context(|| format!("could not write {}", temp.display()))?;
        handle.write_all(contents.as_bytes())?;
        handle.write_all(b"\n")?;
        handle.sync_all()?;
        drop(handle);
        fs::rename(&temp, &path)?;
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

/// Caller already holds the enrolment lock.
fn remove_enrol_locked(root: &Path) -> Result<()> {
    // A dotfile-managed record can be a symlink. Delete its target, not the
    // link, so the next write keeps writing through the same link.
    let path = crate::host::write_target(&enrol_path(root))?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("could not delete local/rex-enrol.json"),
    }
}

fn checkout_root() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?;
    config::checkout_root(&cwd)
}

fn require_checkout() -> Result<PathBuf> {
    checkout_root().context("no anix checkout; run anix install first")
}

fn sha256_hex(input: &[u8]) -> String {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut message = input.to_vec();
    let bit_len = (input.len() as u64) * 8;
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.chunks(64) {
        let mut w = [0u32; 64];
        for (index, word) in chunk.chunks(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    state.iter().map(|word| format!("{word:08x}")).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorClass {
    Auth,
    Https,
    Transient,
    Unknown,
}

pub(crate) fn classify_error(text: &str) -> ErrorClass {
    let text = text.to_ascii_lowercase();
    // Only errors that mean the key itself is rejected. A bare "authkey" or
    // "auth key" is usually a flag/path diagnostic, not proof of a bad key.
    if [
        "invalid key",
        "invalid auth",
        "key expired",
        "expired key",
        "not authorized",
        "unauthorized",
    ]
    .iter()
    .any(|needle| text.contains(needle))
    {
        return ErrorClass::Auth;
    }
    // HTTPS/certificate/DNS failures come before generic network errors: a
    // certificate failure is retried with the same key, not treated as a dial
    // problem. "connection refused" is deliberately absent: the local app
    // server being down is not a tsnet transient.
    if ["certificate", "cert", "tls", "https", "magicdns", "dns"]
        .iter()
        .any(|needle| text.contains(needle))
    {
        return ErrorClass::Https;
    }
    if text.contains("connection refused") {
        // Almost always the local app server socket, not a tsnet dial. Do not
        // spend an auth-key attempt on it.
        return ErrorClass::Unknown;
    }
    if ["no network", "dial", "timeout", "deadline exceeded"]
        .iter()
        .any(|needle| text.contains(needle))
    {
        return ErrorClass::Transient;
    }
    ErrorClass::Unknown
}

fn redact_secret(text: &str, secret: &str) -> String {
    let secret = secret.trim();
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[redacted]")
    }
}

fn settings_key_hint(ui: &Ui, ts: &rex::Tsnet) {
    action_hint(ui, ts);
    ui.hint("if the device already started, disable Serve over Tailscale in Rex, quit and reopen Rex, then retry");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attempt {
    Login,
    Retry,
    Repair,
}

/// Enroll once. Only runs while tsnet is `disabled`; a key cannot fix
/// `needs_login` or `needs_machine_approval`. The caller holds the enrolment
/// lock across the pending decision, app open, and this call.
fn attempt_enrol(
    ui: &Ui,
    root: &Path,
    lock: &Lock,
    ts: &rex::Tsnet,
    mode: Attempt,
) -> Result<u8> {
    match ts.state.as_deref() {
        Some("disabled") => {}
        Some("needs_login" | "needs_machine_approval") => {
            settings_key_hint(ui, ts);
            return Ok(3);
        }
        Some(state) => {
            ui.info(&format!("tsnet is {state}; no key enrollment needed"));
            return Ok(0);
        }
        None => {
            ui.fail("Rex did not report its tsnet state; update Rex or open its Settings");
            return Ok(3);
        }
    }
    let raw = match local_status(ui) {
        Ok(raw) => raw,
        Err(error) => {
            ui.info(&format!("Rex app server is not reachable: {error:#}"));
            return Ok(0);
        }
    };
    let socket = match local_socket(&raw) {
        Ok(socket) => socket,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    let nix = Nix::new(ui, root, "amac");
    let secrets = Secrets::new(&nix);
    let key = match secrets.tailscale_key() {
        Ok(key) => key,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            ui.hint("restore the age key from Apple Passwords, or log in through Rex → Settings → Server → Tailscale");
            return Ok(3);
        }
    };
    let hash = sha256_hex(key.trim().as_bytes());
    let mut state = lock.read(root)?;
    state.expire(now());

    let error_text = ts.error.clone().unwrap_or_default();
    let class = classify_error(&error_text);
    if class == ErrorClass::Auth && state.key_sha256.as_deref() == Some(hash.as_str()) {
        let safe_error = redact_secret(&error_text, &key);
        ui.warn(&format!("Rex rejected this auth key: {safe_error}"));
        ui.hint("create a new tailscale-authkey on anix (`anix tailscale key`), then retry");
        ui.hint("or log in through Rex → Settings → Server → Tailscale");
        return Ok(3);
    }
    if class == ErrorClass::Unknown
        && !error_text.trim().is_empty()
        && (state.retry_due || state.pending())
    {
        let safe_error = redact_secret(&error_text, &key);
        ui.warn(&format!("Rex tsnet error: {}", if safe_error.is_empty() {
            "unknown".into()
        } else {
            safe_error
        }));
        ui.hint("this error is not transient; fix it before retrying");
        return Ok(3);
    }

    if !mode_allows(state.actionable(), mode) {
        ui.info("nothing pending; no enrolment attempt");
        return Ok(0);
    }

    // Write-ahead under the caller's lock, then act. `write_ahead` expires a
    // stale budget first, so three old attempts become this first attempt.
    let after = lock.mutate(root, |enrol| {
        enrol.write_ahead(now(), &hash, mode == Attempt::Repair);
        if mode != Attempt::Login {
            enrol.retry_due = false;
        }
    })?;
    let retry_left = after.attempts < 3;
    let program = match rex::bin() {
        Ok(program) => program,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            lock.mutate(root, |enrol| enrol.finish_failure())?;
            return Ok(3);
        }
    };
    let args = vec![
        "-S".to_string(),
        socket,
        "--autostart=false".to_string(),
        "server".to_string(),
        "tailscale".to_string(),
        "on".to_string(),
        "--hostname".to_string(),
        HOSTNAME.to_string(),
        "--auth-key-file".to_string(),
        "-".to_string(),
    ];
    let input = format!("{}\n", key.trim());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = match proc::run_capture_stdin_timeout(
        &program,
        &refs,
        &REX_ENV,
        input.as_bytes(),
        Duration::from_secs(90),
    ) {
        Ok(output) => output,
        Err(error) => {
            lock.mutate(root, |enrol| enrol.finish_failure())?;
            ui.fail(&format!("Rex enrolment did not finish: {error:#}"));
            ui.hint("quit and reopen Rex, then run `anix rex repair`");
            return Ok(3);
        }
    };
    // Never echo the child's output blindly: it is normally safe, but the key
    // went in on stdin and must not come back through a log.
    let combined = format!(
        "{}\n{}",
        output.stdout.trim(),
        output.stderr.trim()
    );

    if let Some(raw) = wait_for_status(ui, 20) {
        let ts = rex::tsnet(&raw);
        if rex::healthy_mac(&ts) {
            match mode {
                Attempt::Login => {
                    // Clear the pending budget and retry flag, but never write
                    // `last_healthy`: a failed last session stays pending until
                    // a health check proves otherwise.
                    lock.mutate(root, |enrol| enrol.mark_login_success())?;
                    let pref_code = apply_prefs(ui)?;
                    if pref_code != 0 {
                        return Ok(pref_code);
                    }
                }
                Attempt::Retry => {
                    lock.mutate(root, |enrol| enrol.mark_healthy(now()))?;
                    let pref_code = apply_prefs(ui)?;
                    if pref_code != 0 {
                        return Ok(pref_code);
                    }
                }
                Attempt::Repair => {
                    lock.mutate(root, |enrol| enrol.mark_healthy(now()))?;
                    let pref_code = apply_prefs(ui)?;
                    if pref_code != 0 {
                        return Ok(pref_code);
                    }
                }
            }
            ui.ok("Rex tsnet enrolled and HTTPS is available");
            if let Some(url) = ts.https_url {
                ui.info(&format!("Rex endpoint: {url}"));
            }
            return Ok(0);
        }
        if rex::needs_action(&ts) {
            lock.mutate(root, |enrol| enrol.finish_failure())?;
            settings_key_hint(ui, &ts);
            return Ok(3);
        }
    }
    lock.mutate(root, |enrol| enrol.finish_failure())?;
    let safe_output = redact_secret(&combined, &key);
    ui.warn(&format!(
        "Rex enrolment did not become healthy: {}",
        if safe_output.is_empty() {
            "no output"
        } else {
            safe_output.trim()
        }
    ));
    let outcome_text = if combined.trim().is_empty() {
        error_text.as_str()
    } else {
        combined.as_str()
    };
    match classify_error(outcome_text) {
        ErrorClass::Auth => {
            ui.hint("the key is not accepted; create a new one on anix → `anix tailscale key`");
            Ok(3)
        }
        ErrorClass::Https => {
            ui.hint("the key was accepted; fix HTTPS/MagicDNS/certificate, then retry with the same key");
            retry_note(ui, retry_left);
            Ok(1)
        }
        ErrorClass::Transient => {
            ui.hint("transient failure");
            retry_note(ui, retry_left);
            Ok(1)
        }
        ErrorClass::Unknown => {
            ui.hint("this is not a transient error; fix it before retrying");
            Ok(3)
        }
    }
}

/// The retry job must not act when the app has never written its preferences
/// and a previous key fingerprint exists: the login job owns that first write.
fn setup_deferred(state: &Enrol) -> bool {
    pref(PREF_ENABLED).is_none() && state.session_started.is_none() && state.attempts == 0
}

/// The retry job acts only on `retry_due` or a pending failure; login and the
/// interactive repair always make exactly one attempt.
fn mode_allows(actionable: bool, mode: Attempt) -> bool {
    match mode {
        Attempt::Retry => actionable,
        _ => true,
    }
}

/// Never promise a background retry after the third failed attempt.
fn retry_note(ui: &Ui, retry_left: bool) {
    if retry_left {
        ui.hint("the retry LaunchAgent will try again");
    } else {
        ui.hint("retry budget exhausted (3 attempts); run `anix rex repair` after fixing");
    }
}

fn budget_left(root: &Path, lock: &Lock) -> bool {
    lock.read(root)
        .map(|state| state.attempts < 3)
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Repair
// ---------------------------------------------------------------------------

fn repair(ui: &Ui, options: &crate::rex::RepairArgs) -> Result<u8> {
    if ui.dry_run {
        let flags = match flags(ui)? {
            Some(flags) => flags,
            None => {
                ui.hint("no anix checkout; run anix install first");
                return Ok(3);
            }
        };
        if !flags.rex {
            ui.result("Rex: disabled in local/host.toml; nothing to repair");
            return Ok(0);
        }
        let root = require_checkout()?;
        ui.would(&format!(
            "check {} and apply the tailnet preferences only after a healthy node",
            host::path(&root).display()
        ));
        if options.temporary {
            ui.would("run a temporary `rex server tailscale on` if disabled");
        }
        if options.login {
            ui.would("record session_started and enroll once if disabled");
        }
        if options.retry {
            ui.would("act only on a pending failure or retry_due");
        }
        return Ok(0);
    }
    let root = require_checkout()?;
    let lock = Lock::acquire(&root)?;
    let flags = match HostFlags::load(&root) {
        Ok(flags) => flags,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    if !flags.rex {
        ui.result("Rex: disabled in local/host.toml; nothing to repair");
        return Ok(0);
    }
    if options.retry {
        return retry(ui, &root, &lock);
    }
    if options.login {
        return login(ui, &root, &lock);
    }
    default_repair(ui, &root, &lock, options.temporary)
}

fn login(ui: &Ui, root: &Path, lock: &Lock) -> Result<u8> {
    if !HostFlags::load(root)?.rex {
        ui.result("Rex: disabled in local/host.toml; not opening it");
        return Ok(0);
    }
    if let Err(error) = checked_app_version() {
        ui.fail(&format!("{error:#}"));
        return Ok(1);
    }
    if !app_running() {
        if !open_app(ui)? {
            ui.fail("could not open Rex.app");
            return Ok(1);
        }
        let _ = wait_for_status(ui, 15);
    }
    // Recorded even with no pending failure, and never `last_healthy`: a failed
    // last session must stay pending for the retry job.
    if let Err(error) = lock.mutate(root, |enrol| enrol.record_login(now())) {
        ui.fail(&format!("could not record the login session: {error:#}"));
        return Ok(1);
    }
    // The name and member policy may be written now. `tailnet-enabled` waits
    // until the key enrollment produces a healthy node. A mismatch here must
    // not stop the key call: the app is still `disabled`, which is the only
    // state where the key works.
    let pref_code = apply_pre_enrol_prefs(ui)?;

    let raw = match local_status(ui) {
        Ok(raw) => raw,
        Err(_) => {
            ui.ok("Rex opened; the login session is recorded");
            ui.hint("the server is not reachable yet; the retry LaunchAgent handles pending enrollment");
            return Ok(pref_code);
        }
    };
    let ts = rex::tsnet(&raw);
    if rex::healthy_mac(&ts) {
        lock.mutate(root, |enrol| enrol.mark_login_success())?;
        ui.ok("Rex is healthy; login session recorded");
        return apply_prefs(ui);
    }
    if rex::needs_action(&ts) {
        settings_key_hint(ui, &ts);
        return Ok(3);
    }
    if ts.state.as_deref() == Some("disabled") {
        let code = attempt_enrol(ui, root, lock, &ts, Attempt::Login)?;
        if code == 0 {
            // attempt_enrol applied the full preference set on success; the
            // pre-enrol result is stale and must not fail the login agent.
            ui.ok("login session recorded");
            return Ok(0);
        } else if code == 1 {
            ui.hint("the login session is recorded");
            retry_note(ui, budget_left(root, lock));
            return Ok(0);
        }
        return Ok(code);
    }
    ui.ok("Rex opened; the login session is recorded");
    Ok(0)
}

fn retry(ui: &Ui, root: &Path, lock: &Lock) -> Result<u8> {
    if !HostFlags::load(root)?.rex {
        ui.result("Rex: disabled in local/host.toml; not retrying");
        return Ok(0);
    }
    if let Err(error) = checked_app_version() {
        ui.fail(&format!("{error:#}"));
        ui.hint("open Rex and update it with Sparkle, or run the host switch");
        return Ok(3);
    }
    if !app_running() {
        ui.info("Rex is not running; `--retry` never opens it");
        return Ok(0);
    }
    let mut state = lock.read(root)?;
    if state.in_progress {
        let age = now() - state.last_attempt.unwrap_or(0);
        if age < IN_PROGRESS_STALE {
            ui.info("an enrollment attempt is already in progress");
            return Ok(0);
        }
        state = lock.mutate(root, |enrol| {
            enrol.in_progress = false;
            enrol.normalize();
        })?;
    }
    let raw = match local_status(ui) {
        Ok(raw) => raw,
        Err(_) => {
            ui.info("the Rex app server is not running; no retry");
            return Ok(0);
        }
    };
    let ts = rex::tsnet(&raw);
    if rex::healthy_mac(&ts) {
        if prefs_incomplete() {
            let code = apply_prefs(ui)?;
            if code != 0 {
                return Ok(code);
            }
        }
        lock.mutate(root, |enrol| enrol.mark_healthy(now()))?;
        ui.ok("Rex is healthy; pending state cleared");
        return Ok(0);
    }
    if rex::needs_action(&ts) {
        settings_key_hint(ui, &ts);
        return Ok(3);
    }
    let before = state.clone();
    state.expire(now());
    if state != before {
        state = lock.mutate(root, |enrol| enrol.expire(now()))?;
    }
    if state.attempts >= 3 {
        ui.info("retry budget exhausted (3 attempts); not opening Rex");
        return Ok(0);
    }
    if setup_deferred(&state) {
        ui.info("Rex preferences are absent; defers to the login LaunchAgent");
        return Ok(0);
    }
    if !state.actionable() {
        ui.info("no pending failure; no retry");
        return Ok(0);
    }
    if ts.state.as_deref() != Some("disabled") {
        ui.info(&format!(
            "tsnet is {}; no key enrollment needed",
            ts.state.as_deref().unwrap_or("unknown")
        ));
        return Ok(0);
    }
    attempt_enrol(ui, root, lock, &ts, Attempt::Retry)
}

fn default_repair(ui: &Ui, root: &Path, lock: &Lock, temporary: bool) -> Result<u8> {
    if !HostFlags::load(root)?.rex {
        ui.result("Rex: disabled in local/host.toml; not repairing");
        return Ok(0);
    }
    if let Err(error) = checked_app_version() {
        ui.fail(&format!("{error:#}"));
        ui.hint("install Rex with `anix rex enable` or the host switch");
        return Ok(3);
    }
    if local_status(ui).is_err() {
        // Recover an app that is running with its server stopped, or open a
        // closed app, then continue with the repair body.
        let _ = start(ui)?;
    }
    let raw = match local_status(ui) {
        Ok(raw) => raw,
        Err(error) => {
            ui.fail(&format!(
                "Rex app server is not ready after opening it: {error:#}"
            ));
            ui.hint("open Rex from the Applications folder, then retry");
            return Ok(3);
        }
    };
    let ts = rex::tsnet(&raw);
    if rex::healthy_mac(&ts) {
        lock.mutate(root, |enrol| enrol.mark_healthy(now()))?;
        ui.ok("Rex is healthy");
        if temporary {
            ui.hint("--temporary does not write the persistent preference");
            return Ok(0);
        }
        return apply_prefs(ui);
    }
    if rex::needs_action(&ts) {
        settings_key_hint(ui, &ts);
        return Ok(3);
    }
    if ts.state.as_deref() == Some("disabled") {
        if temporary {
            return temporary_repair(ui);
        }
        // Hostname/member policy only; enabled waits for a healthy node.
        apply_pre_enrol_prefs(ui)?;
        let code = attempt_enrol(ui, root, lock, &ts, Attempt::Repair)?;
        if code == 1 {
            ui.hint("interactive repair made one attempt");
            retry_note(ui, budget_left(root, lock));
            return Ok(3);
        }
        if code == 0 {
            // attempt_enrol applied the full preference set on success; the
            // pre-enrol result (no GUI, partial write) is stale.
            return Ok(0);
        }
        return Ok(code);
    }
    ui.warn(&format!(
        "Rex tsnet is {}; not ready",
        ts.state.as_deref().unwrap_or("not reported")
    ));
    ui.hint(&format!("check {}", rex::SETTINGS_PATH));
    Ok(3)
}

/// A runtime-only enrollment, never persisted. Used only with `--temporary`.
fn temporary_repair(ui: &Ui) -> Result<u8> {
    let raw = match local_status(ui) {
        Ok(raw) => raw,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    let socket = match local_socket(&raw) {
        Ok(socket) => socket,
        Err(error) => {
            ui.fail(&format!("{error:#}"));
            return Ok(3);
        }
    };
    ui.warn("--temporary runs `rex server tailscale on`; it is not persisted");
    let rex = MacRex::new(ui)?;
    let ran = rex.run_target(&socket, &["server", "tailscale", "on"])?;
    if !ran.ok() {
        ui.fail("temporary tsnet enable failed");
        return Ok(3);
    }
    ui.hint("verify with `anix rex status`; the persistent switch is the app preference");
    if let Some(raw) = wait_for_status(ui, 5) {
        let ts = rex::tsnet(&raw);
        print_tsnet(ui, &ts);
        if rex::needs_action(&ts) {
            action_hint(ui, &ts);
        }
    }
    Ok(0)
}

// ---------------------------------------------------------------------------
// Enable / disable
// ---------------------------------------------------------------------------

fn enable(ui: &Ui) -> Result<u8> {
    let root = require_checkout()?;
    let nix = Nix::new(ui, &root, "amac");
    let mut flags = HostFlags::load(&root)?;
    flags.rex = true;
    if ui.dry_run {
        ui.would(&format!(
            "write {}: tailscale = {}, rex = true",
            host::path(&root).display(),
            flags.tailscale
        ));
        ui.would("switch the host, open Rex, and repair tsnet");
        return Ok(0);
    }
    {
        let _lock = Lock::acquire(&root)?;
        flags.write(&root)?;
    }
    ui.info(&format!("wrote {}", host::path(&root).display()));
    if install::switch_mac(ui, &nix)? == install::SwitchOutcome::RebootScheduled {
        ui.ok("Rex is enabled in local/host.toml; the switch resumes after the reboot");
        return Ok(0);
    }
    ui.ok("Rex is enabled in local/host.toml and the switch applied");
    let secrets = Secrets::new(&nix);
    if secrets.tailscale_key().is_err() {
        ui.hint("no readable tailscale-authkey; log in through Rex → Settings → Server → Tailscale");
    }
    // Open the app and run the repair body after the switch. The repair body
    // also recovers a running app whose server was stopped. This is the only
    // path that may write `tailnet-enabled`, and only once tsnet is healthy.
    let lock = Lock::acquire(&root)?;
    if !HostFlags::load(&root)?.rex {
        ui.info("Rex was disabled while enabling; not opening it");
        return Ok(0);
    }
    default_repair(ui, &root, &lock, false)
}

fn disable(ui: &Ui) -> Result<u8> {
    let root = require_checkout()?;
    if ui.dry_run {
        let flags = HostFlags::load(&root)?;
        ui.would(&format!(
            "write {}: tailscale = {}, rex = false",
            host::path(&root).display(),
            flags.tailscale
        ));
        ui.would("delete local/rex-enrol.json and unload all four LaunchAgents");
        return Ok(0);
    }
    {
        let lock = Lock::acquire(&root)?;
        let mut flags = HostFlags::load(&root)?;
        flags.rex = false;
        flags.write(&root)?;
        // Delete under the same lock. Login/retry re-read `rex` after
        // acquiring and abort before writing, so nothing recreates this file.
        remove_enrol_locked(&root)?;
        drop(lock);
    }
    let mut unloaded = true;
    match gui_session() {
        Some(uid) => {
            for label in AGENTS {
                let loaded = run_ok("launchctl", &["print", &format!("gui/{uid}/{label}")]);
                if loaded {
                    unloaded &= bootout(&uid, label);
                }
            }
        }
        None => {
            // No GUI domain means the agents cannot be inspected or unloaded
            // here. Do not claim they are gone.
            unloaded = false;
            ui.warn("could not inspect the GUI session; the Rex LaunchAgents may still be loaded");
        }
    }
    // launchd reads ~/Library/LaunchAgents again at the next GUI login. A
    // bootout alone would let the agents come back and run on every login.
    for label in AGENTS {
        let Some(path) = agent_plist(label) else {
            continue;
        };
        if !path.exists() {
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) => {
                unloaded = false;
                ui.warn(&format!(
                    "could not remove the {label} LaunchAgent plist: {error}"
                ));
                ui.hint(&format!("delete {} by hand", path.display()));
            }
        }
    }
    ui.info(&format!("wrote {}", host::path(&root).display()));
    if unloaded {
        ui.ok("Rex is disabled; all four LaunchAgents are unloaded and removed, and the enrolment record is gone");
    } else {
        ui.warn("Rex is disabled, but a LaunchAgent did not unload or could not be removed");
        ui.hint("log out and back in, then delete the plist by hand if it returns");
    }
    ui.hint("the Mac app stays installed and keeps running until you quit it");
    Ok(if unloaded { 0 } else { 3 })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn tempdir() -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("rex-anix-mac-{}-{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mac_rex_args_disable_autostart_and_keep_the_tail() {
        let ui = Ui::new(false, true);
        let rex = MacRex {
            ui: &ui,
            program: "rex".to_string(),
        };
        assert_eq!(
            rex.args(&["do", "block_ide", "cwd=/tmp/proj"]),
            vec![
                "--autostart=false",
                "do",
                "block_ide",
                "cwd=/tmp/proj"
            ]
        );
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

        remove_enrol_locked(&dir).unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!target.exists());

        write_enrol_locked(&dir, &Enrol::default()).unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(target.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_precedence_prefers_a_real_file_then_path_then_helper() {
        let dir = tempdir();
        let env_bin = dir.join("env-rex");
        fs::write(&env_bin, "").unwrap();
        let helper = dir.join("Rex Server.rex");
        fs::write(&helper, "").unwrap();
        assert_eq!(
            rex::resolve_rex(Some(&env_bin), true, &helper).unwrap(),
            Some(env_bin.clone())
        );
        // An explicit env value that is not a file is a hard error, never
        // skipped in favour of PATH or the helper.
        let missing = dir.join("nope");
        assert!(rex::resolve_rex(Some(&missing), true, &helper).is_err());
        assert!(rex::resolve_rex(Some(&missing), false, &helper).is_err());
        assert_eq!(
            rex::resolve_rex(None, true, &helper).unwrap(),
            Some(PathBuf::from("rex"))
        );
        assert_eq!(
            rex::resolve_rex(None, false, &helper).unwrap(),
            Some(helper.clone())
        );
        assert_eq!(
            rex::resolve_rex(None, false, &dir.join("absent")).unwrap(),
            None
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn intel_helper_is_the_universal_bundle_path() {
        assert_eq!(
            rex::app_helper().display().to_string(),
            "/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex"
        );
        assert!(!rex::APP_HELPER.contains("Versions/Current"));
    }

    #[test]
    fn the_nested_status_shape_maps_to_exit_codes() {
        let healthy: Value = serde_json::from_str(
            r#"{"tailscale":{"state":"running","dns_name":"rex-amac.tailnet.ts.net.",
                "allow_tailnet_members":false,
                "https":{"state":"available","url":"https://rex-amac.tailnet.ts.net"}}}"#,
        )
        .unwrap();
        assert_eq!(status_code(&rex::tsnet(&healthy)), 0);
        let needs: Value = serde_json::from_str(
            r#"{"tailscale":{"state":"needs_login","auth_url":"https://login"}}"#,
        )
        .unwrap();
        assert_eq!(status_code(&rex::tsnet(&needs)), 3);
        let disabled: Value =
            serde_json::from_str(r#"{"tailscale":{"state":"disabled"}}"#).unwrap();
        assert_eq!(status_code(&rex::tsnet(&disabled)), 3);
        let starting: Value =
            serde_json::from_str(r#"{"tailscale":{"state":"starting"}}"#).unwrap();
        assert_eq!(status_code(&rex::tsnet(&starting)), 1);
        let missing_members: Value = serde_json::from_str(
            r#"{"tailscale":{"state":"running","dns_name":"rex-amac.tailnet.ts.net.",
                "https":{"state":"available","url":"https://rex-amac.tailnet.ts.net"}}}"#,
        )
        .unwrap();
        assert_eq!(status_code(&rex::tsnet(&missing_members)), 3);
        assert!(identity_ok(Some("rex-amac.tailnet.ts.net."), HOSTNAME));
        assert!(identity_ok(Some("rex-amac-1.tailnet.ts.net."), HOSTNAME));
        assert!(!identity_ok(Some("rex-anix.tailnet.ts.net."), HOSTNAME));
        assert!(!identity_ok(None, HOSTNAME));
    }

    #[test]
    fn a_local_unix_listener_is_required_for_local_methods() {
        let tcp: Value = serde_json::from_str(
            r#"{"you":{"kind":"peer"},"listeners":[{"transport":"tcp","endpoint":"127.0.0.1:1"}]}"#,
        )
        .unwrap();
        assert!(local_socket(&tcp).is_err());
        let both: Value = serde_json::from_str(
            r#"{"you":{"kind":"peer"},"listeners":[
                {"transport":"tcp","endpoint":"127.0.0.1:1"},
                {"transport":"unix","endpoint":"unix:///Users/x/Library/rex.sock"}]}"#,
        )
        .unwrap();
        assert_eq!(
            local_socket(&both).unwrap(),
            "unix:///Users/x/Library/rex.sock"
        );
        let remote: Value = serde_json::from_str(
            r#"{"you":{"kind":"tailscale"},"listeners":[{"transport":"unix","endpoint":"unix:///x"}]}"#,
        )
        .unwrap();
        assert!(local_socket(&remote).is_err());
    }

    #[test]
    fn enrolment_transitions_count_and_clear_budget() {
        let mut state = Enrol::default();
        assert!(!state.actionable());
        state.write_ahead(100, "abc", false);
        assert_eq!(state.attempts, 1);
        assert!(state.in_progress);
        assert_eq!(state.key_sha256.as_deref(), Some("abc"));
        assert!(state.actionable());
        state.finish_failure();
        assert!(!state.in_progress);
        assert!(state.pending());
        state.write_ahead(200, "abc", false);
        assert_eq!(state.attempts, 2);
        state.mark_healthy(300);
        assert_eq!(state.attempts, 0);
        assert!(!state.pending());
        assert!(!state.retry_due);
        assert_eq!(state.last_healthy, Some(300));
        assert!(!state.actionable());
    }

    #[test]
    fn a_stale_budget_expires_before_the_write_ahead_increment() {
        let mut state = Enrol {
            attempts: 3,
            last_attempt: Some(1_000),
            retry_due: false,
            ..Enrol::default()
        };
        state.write_ahead(1_000 + 24 * 60 * 60 + 1, "abc", false);
        assert_eq!(state.attempts, 1);
        assert_eq!(state.last_attempt, Some(1_000 + 24 * 60 * 60 + 1));
        assert!(state.in_progress);
    }

    #[test]
    fn an_explicit_repair_starts_a_fresh_budget() {
        let mut state = Enrol {
            attempts: 3,
            last_attempt: Some(30),
            last_healthy: Some(20),
            retry_due: false,
            ..Enrol::default()
        };
        state.write_ahead(100, "abc", true);
        assert_eq!(state.attempts, 1);
        assert_eq!(state.last_attempt, Some(100));
        assert_eq!(state.last_healthy, Some(20));
    }

    #[test]
    fn a_successful_login_clears_pending_without_writing_last_healthy() {
        let mut state = Enrol {
            attempts: 3,
            last_attempt: Some(30),
            last_healthy: Some(20),
            retry_due: true,
            in_progress: true,
            ..Enrol::default()
        };
        state.mark_login_success();
        assert_eq!(state.attempts, 0);
        assert_eq!(state.last_attempt, None);
        assert!(!state.retry_due);
        assert!(!state.in_progress);
        assert_eq!(state.last_healthy, Some(20));
        assert!(!state.pending());
    }

    #[test]
    fn a_new_key_resets_the_budget_and_keeps_the_login_timestamp() {
        let mut state = Enrol {
            version: 1,
            hostname: HOSTNAME.to_string(),
            key_sha256: Some("old".to_string()),
            at: Some(10),
            session_started: Some(20),
            attempts: 3,
            last_attempt: Some(30),
            last_healthy: Some(25),
            retry_due: false,
            in_progress: false,
        };
        state.write_ahead(40, "new", false);
        assert_eq!(state.attempts, 1);
        assert_eq!(state.last_attempt, Some(40));
        assert_eq!(state.last_healthy, None);
        assert_eq!(state.session_started, Some(20));
        assert_eq!(state.at, Some(10));
        assert_eq!(state.key_sha256.as_deref(), Some("new"));
        assert!(state.retry_due);
        assert!(state.in_progress);
    }

    #[test]
    fn a_day_old_attempt_becomes_one_synthetic_retry() {
        let mut state = Enrol {
            attempts: 3,
            last_attempt: Some(1_000),
            last_healthy: None,
            ..Enrol::default()
        };
        state.expire(1_000 + 24 * 60 * 60 + 1);
        assert_eq!(state.attempts, 0);
        assert_eq!(state.last_attempt, None);
        assert!(state.retry_due);
        assert!(state.actionable());
        // A fresh attempt is untouched.
        let mut fresh = Enrol {
            attempts: 1,
            last_attempt: Some(1_000),
            ..Enrol::default()
        };
        fresh.expire(1_000 + 60);
        assert_eq!(fresh.attempts, 1);
        assert!(!fresh.retry_due);
    }

    #[test]
    fn auth_and_https_errors_are_classified_apart() {
        assert_eq!(
            classify_error("invalid key: not authorized"),
            ErrorClass::Auth
        );
        assert_eq!(
            classify_error("key expired or revoked"),
            ErrorClass::Auth
        );
        assert_eq!(
            classify_error("HTTPS certificate is not ready: DNS name not found"),
            ErrorClass::Https
        );
        assert_eq!(
            classify_error("dial tcp: context deadline exceeded"),
            ErrorClass::Transient
        );
        assert_eq!(
            classify_error("no network connection"),
            ErrorClass::Transient
        );
        assert_eq!(classify_error("something odd"), ErrorClass::Unknown);
        // A generic flag/path diagnostic is not proof of a rejected key.
        assert_eq!(
            classify_error("authkey file is missing"),
            ErrorClass::Unknown
        );
        assert_eq!(classify_error("auth key was not provided"), ErrorClass::Unknown);
        // The local app server being down is not a tsnet transient.
        assert_eq!(
            classify_error("dial tcp 127.0.0.1:443: connect: connection refused"),
            ErrorClass::Unknown
        );
        // HTTPS wins over the same words appearing in a transient phrase.
        assert_eq!(
            classify_error("certificate: connection refused"),
            ErrorClass::Https
        );
        assert_eq!(
            classify_error("failed to fetch HTTPS certificate: DNS name not found"),
            ErrorClass::Https
        );
        assert_eq!(
            classify_error("invalid key: API key does not exist"),
            ErrorClass::Auth
        );
    }

    #[test]
    fn boolean_preferences_verify_true_and_false_forms() {
        assert!(pref_value_matches(PREF_MEMBERS, "true", Some("-bool"), "1"));
        assert!(pref_value_matches(PREF_MEMBERS, "true", Some("-bool"), "YES"));
        assert!(pref_value_matches(PREF_MEMBERS, "false", Some("-bool"), "0"));
        assert!(!pref_value_matches(PREF_MEMBERS, "false", Some("-bool"), "1"));
        assert!(pref_value_matches(PREF_HOSTNAME, HOSTNAME, None, HOSTNAME));
        assert!(!pref_value_matches(PREF_HOSTNAME, HOSTNAME, None, "other"));
    }

    #[test]
    fn the_preference_mismatch_rules_are_explicit() {
        assert_eq!(prefs_mismatch_values(None, None, None), None);
        // A deliberately disabled tsnet needs the enabled flag fixed, but the
        // member policy is irrelevant while it is off.
        assert_eq!(
            prefs_mismatch_values(Some("0"), None, None).as_deref(),
            Some("rex.server.tailnet-enabled is not true")
        );
        assert!(prefs_mismatch_values(Some("1"), Some("other"), None).is_some());
        assert!(prefs_mismatch_values(Some("1"), Some(HOSTNAME), Some("1")).is_some());
        assert_eq!(
            prefs_mismatch_values(Some("1"), Some(HOSTNAME), Some("0")),
            None
        );
        assert_eq!(
            prefs_mismatch_values(Some("1"), Some("rex-amac-1"), Some("0")),
            None
        );
    }

    #[test]
    fn an_empty_dns_name_falls_back_to_hostname() {
        assert!(host_identity(Some("amac"), Some(""), "amac"));
        assert!(host_identity(Some("amac"), None, "amac"));
        assert!(!host_identity(Some("amac"), Some("amac-1.tailnet.ts.net."), "amac"));
        assert!(identity_ok(Some("REX-AMAC-1"), "rex-amac"));
    }

    #[test]
    fn expiry_strings_compare_as_rfc3339() {
        assert_eq!(
            expiry_state(Some("2027-01-01T00:00:00Z"), "2026-12-04T00:00:00Z"),
            Expiry::Ok
        );
        assert_eq!(
            expiry_state(Some("2026-12-04T12:00:00Z"), "2026-12-04T00:00:00Z"),
            Expiry::Today
        );
        assert_eq!(
            expiry_state(Some("2026-12-04T02:00:00Z"), "2026-12-04T12:00:00Z"),
            Expiry::Expired
        );
        assert_eq!(
            expiry_state(Some("2025-01-01T00:00:00Z"), "2026-12-04T00:00:00Z"),
            Expiry::Expired
        );
        assert_eq!(expiry_state(Some("0001-01-01T00:00:00Z"), ""), Expiry::Ok);
        assert_eq!(expiry_state(None, "2026-12-04T00:00:00Z"), Expiry::Unknown);
        assert_eq!(expiry_state(Some("2027-01-01T00:00:00Z"), ""), Expiry::Unknown);
        assert_eq!(
            expiry_state(Some("not-a-date"), "2026-12-04T00:00:00Z"),
            Expiry::Invalid
        );
        // A fraction later in the same second must not sort before the whole
        // second and look expired.
        assert_eq!(
            expiry_state(
                Some("2026-12-04T12:00:00.5Z"),
                "2026-12-04T12:00:00Z"
            ),
            Expiry::Today
        );
        assert_eq!(
            expiry_state(
                Some("2026-12-04T14:00:00+02:00"),
                "2026-12-04T12:00:00Z"
            ),
            Expiry::Today
        );
    }

    #[test]
    fn sha256_matches_the_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn the_launchagent_labels_are_all_four_agents() {
        assert_eq!(
            AGENTS,
            [
                "anix-rex-login",
                "anix-rex-retry",
                "anix-rex-ttt",
                "anix-rex-float-omo"
            ]
        );
    }

    #[test]
    fn a_rejection_redacts_the_key() {
        assert_eq!(
            redact_secret("invalid key tskey-secret: no", "tskey-secret"),
            "invalid key [redacted]: no"
        );
        assert_eq!(redact_secret("nothing", ""), "nothing");
    }

    #[test]
    fn enabled_without_a_hostname_is_a_mismatch() {
        assert_eq!(
            prefs_mismatch_values(Some("true"), None, Some("false")).as_deref(),
            Some("rex.server.tailnet-hostname is not set")
        );
        assert_eq!(prefs_mismatch_values(None, None, None), None);
        assert_eq!(
            prefs_mismatch_values(Some("true"), Some(HOSTNAME), Some("false")),
            None
        );
        // Enabled and named but no member policy is not a complete set.
        assert_eq!(
            prefs_mismatch_values(Some("true"), Some(HOSTNAME), None).as_deref(),
            Some("rex.server.tailnet-allow-tailnet-members is not set")
        );
    }

    #[test]
    fn defaults_write_and_read_use_the_given_binary() {
        let dir = std::env::temp_dir().join(format!(
            "anix-defaults-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir(&dir).unwrap();
        let log = dir.join("calls");
        let bin = dir.join("defaults");
        fs::write(
            &bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = read ]; then printf 'true\\n'; fi\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();

        let uid = gui_uid().unwrap();
        assert!(defaults_write_with(
            &bin,
            &uid,
            PREF_ENABLED,
            "true",
            Some("-bool")
        ));
        assert_eq!(
            defaults_read_with(&bin, &uid, PREF_ENABLED).as_deref(),
            Some("true")
        );
        let calls = fs::read_to_string(&log).unwrap();
        assert!(calls.contains(&format!("write {PREF_DOMAIN} {PREF_ENABLED} -bool true")));
        assert!(calls.contains(&format!("read {PREF_DOMAIN} {PREF_ENABLED}")));

        let failing = dir.join("failing");
        fs::write(&failing, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&failing, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!defaults_write_with(
            &failing,
            &uid,
            PREF_HOSTNAME,
            HOSTNAME,
            None
        ));
        assert!(defaults_read_with(&failing, &uid, PREF_HOSTNAME).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundle_versions_must_be_integers() {
        assert_eq!(parse_bundle_version("2275"), Some(2275));
        assert_eq!(parse_bundle_version("2275.1"), Some(2275));
        assert_eq!(parse_bundle_version(" 2275\n"), Some(2275));
        assert_eq!(parse_bundle_version("abc"), None);
        assert_eq!(parse_bundle_version("1.0.0-2275"), Some(2275));
        assert_eq!(parse_bundle_version("1.0.0.2275"), Some(2275));
        assert_eq!(parse_bundle_version("20261204.2275"), Some(2275));
        assert_eq!(parse_bundle_version("2275.20261204"), Some(2275));
        assert_eq!(parse_bundle_version("2275.20261204.1"), Some(2275));
        assert_eq!(parse_bundle_version("2275.20261204.0"), Some(2275));
        assert_eq!(parse_bundle_version("1.0.0-20261204"), None);
        assert_eq!(parse_bundle_version("20261204"), None);
        assert_eq!(parse_bundle_version(""), None);
    }
}
