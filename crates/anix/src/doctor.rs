use std::fs;

use anyhow::Result;
use comfy_table::{Cell, Color, ContentArrangement, Table};
use serde::Serialize;

use crate::cli::{DoctorArgs, Host};
use crate::config::{self, Loaded};
use crate::host::HostFlags;
use crate::json::Failure;
use crate::nix::Nix;
use crate::probe::{self, Facts};
use crate::rex;
use crate::secrets::{self, Secrets};
use crate::tailscale;
use crate::ui::{preset, Ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Ok,
    Warn,
    Fail,
    /// The machine is fine, but a human has to do something outside the CLI.
    Action,
}

#[derive(Debug, Serialize)]
struct Check {
    id: &'static str,
    status: Status,
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

impl Check {
    fn ok(id: &'static str, summary: impl Into<String>) -> Self {
        Self {
            id,
            status: Status::Ok,
            summary: summary.into(),
            detail: None,
            fix: None,
        }
    }

    fn warn(id: &'static str, summary: impl Into<String>) -> Self {
        Self {
            status: Status::Warn,
            ..Self::ok(id, summary)
        }
    }

    fn fail(id: &'static str, summary: impl Into<String>) -> Self {
        Self {
            status: Status::Fail,
            ..Self::ok(id, summary)
        }
    }

    fn action(id: &'static str, summary: impl Into<String>) -> Self {
        Self {
            status: Status::Action,
            ..Self::ok(id, summary)
        }
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

#[derive(Debug, Serialize)]
struct Report<'a> {
    version: &'static str,
    ok: bool,
    exit_code: u8,
    facts: &'a Facts,
    checks: &'a [Check],
}

pub fn run(ui: &Ui, args: DoctorArgs) -> Result<u8> {
    let loaded = config::load();
    let facts = probe::facts(&loaded);
    // The flag wins over the positional form, and both are explicit: they
    // outrank ANIX_HOST and the active default.
    let positional = args.host.map(Host::name);
    let requested = args.host_name.as_deref().or(positional);
    let target = match crate::host::resolve(requested) {
        Ok(target) => target,
        Err(failure) => return report_failure(ui, &facts, failure),
    };
    let checks = inspect(&facts, &loaded, Some(&target.name));
    let code = exit_code(&checks);

    let report = Report {
        version: env!("CARGO_PKG_VERSION"),
        ok: code == 0,
        exit_code: code,
        facts: &facts,
        checks: &checks,
    };

    if ui.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report, ui);
    }

    Ok(code)
}

/// Report a host-resolution failure in doctor's own shape: the JSON report
/// keeps its fields with one failed `host` check, and the exit code is the
/// failure's (`2` for a usage or unknown-host error).
fn report_failure(ui: &Ui, facts: &Facts, failure: Failure) -> Result<u8> {
    let check = Check::fail("host", failure.message.clone())
        .fix("pass --host <name>, or declare the host in hosts/inventory.toml");
    let code = failure.code;
    let report = Report {
        version: env!("CARGO_PKG_VERSION"),
        ok: false,
        exit_code: code,
        facts,
        checks: std::slice::from_ref(&check),
    };
    if ui.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        ui.fail(&failure.message);
        if let Some(fix) = &check.fix {
            ui.hint(fix);
        }
    }
    Ok(code)
}

fn exit_code(checks: &[Check]) -> u8 {
    if checks.iter().any(|c| c.status == Status::Fail) {
        1
    } else if checks.iter().any(|c| c.status == Status::Action) {
        3
    } else {
        0
    }
}

/// `NixOS-WSL` marks itself with `/etc/NIXOS`, not `os-release`.
fn nixos() -> bool {
    std::path::Path::new("/etc/NIXOS").exists()
}

fn inspect(facts: &Facts, loaded: &Loaded, requested: Option<&str>) -> Vec<Check> {
    let mut checks = Vec::new();

    if probe::supported_os(facts.os) {
        checks.push(Check::ok(
            "platform",
            format!("{} on {}", facts.os, facts.arch),
        ));
    } else {
        checks.push(
            Check::fail("platform", format!("unsupported platform: {}", facts.os))
                .fix("anix runs on NixOS-WSL and macOS only"),
        );
    }

    if facts.wsl {
        match crate::interop::probe() {
            Some(windows) if windows.elevated => {
                checks.push(Check::ok("interop", crate::interop::summary(&windows)))
            }
            // NixOS needs no Windows elevation: nothing after the import
            // asks for it, so a token that is not elevated is expected.
            Some(windows) if nixos() => checks.push(
                Check::ok("interop", crate::interop::summary(&windows))
                    .detail("Windows elevation is not needed on NixOS"),
            ),
            Some(windows) => checks.push(
                Check::action("interop", crate::interop::summary(&windows))
                    .fix("run anix interop for the restart steps"),
            ),
            // A missing binary is a lookup problem, not disabled interop, and
            // `anix interop --fix` cannot repair it.
            None if crate::interop::powershell().is_none() => {
                let summary = if crate::interop::interop_enabled() {
                    "enabled, but powershell.exe is not reachable"
                } else {
                    "off; powershell.exe is not reachable"
                };
                checks.push(
                    Check::warn("interop", summary)
                        .detail("not on PATH, and no /mnt/<drive>/Windows/System32/WindowsPowerShell/v1.0 has it")
                        .fix("check that Windows is mounted at /mnt/c, and set [interop] enabled=true and appendWindowsPath=false in %USERPROFILE%\\.wslconfig, then wsl --shutdown"),
                )
            }
            None => checks.push(
                Check::action("interop", "off; powershell.exe did not run")
                    .fix("run anix interop --fix, then wsl --shutdown"),
            ),
        }
    }

    // The inventory may name this machine differently from the legacy
    // platform name; both count as "this machine".
    let local = crate::host::local_host();
    match requested {
        Some(wanted) if wanted != facts.host && wanted != local => checks.push(
            Check::warn(
                "host",
                format!("requested {wanted}, but this machine looks like {}", facts.host),
            )
            .detail(format!("hostname: {}", facts.hostname)),
        ),
        _ => checks.push(Check::ok(
            "host",
            format!("{} ({})", facts.host, facts.hostname),
        )),
    }

    match &facts.root {
        Some(root) => checks.push(Check::ok("checkout", root.clone())),
        None => checks.push(
            Check::warn("checkout", "no flake.nix in this directory or above it")
                .fix("run anix from the checkout, or clone it to ~/.config/anix-config"),
        ),
    }

    if let Some(error) = &loaded.error {
        checks.push(
            Check::fail("config", "local/anix.toml is invalid")
                .detail(error.clone())
                .fix("fix the file, then rerun anix doctor"),
        );
    } else if let Some(path) = &facts.config {
        checks.push(Check::ok("config", path.clone()));
    } else {
        checks.push(
            Check::warn(
                "config",
                "no local/anix.toml; using defaults derived from $USER",
            )
            .detail(format!(
                "anix = {}, amac = {}, projectsDir = {}",
                loaded.config.anix, loaded.config.amac, loaded.config.projects_dir
            ))
            .fix("create local/anix.toml, or let anix install write it"),
        );
    }

    let configured_user = if cfg!(target_os = "macos") {
        &loaded.config.amac
    } else {
        &loaded.config.anix
    };
    if configured_user == &facts.user {
        checks.push(Check::ok("user", facts.user.clone()));
    } else {
        let key = if cfg!(target_os = "macos") { "amac" } else { "anix" };
        checks.push(
            Check::warn(
                "user",
                format!(
                    "configured {key} user is {configured_user}, but the current user is {}",
                    facts.user
                ),
            )
            .fix(format!(
                "edit {key} in local/anix.toml, or run as the configured user"
            )),
        );
    }

    match &facts.nix {
        Some(version) => checks.push(Check::ok("nix", version.clone())),
        None => checks.push(
            Check::action("nix", "nix is not on PATH").fix("install Nix, then rerun anix doctor"),
        ),
    }

    match &facts.git {
        Some(version) => checks.push(Check::ok("git", version.clone())),
        None => checks.push(
            Check::warn("git", "git is not on PATH").fix("install git, then rerun anix doctor"),
        ),
    }

    // Without a usable key there is nothing to decrypt with, so the secrets
    // check would only repeat the age-key todo. `check_keys` already explains a
    // decrypt failure; doctor only needs to say who owns the fix.
    let (key, readable) = age_key_check();
    checks.push(key);
    if readable {
        checks.push(secrets_check(loaded, facts.host));
    }

    add_host_feature_checks(&mut checks, loaded);

    checks
}

/// Rex and host Tailscale are host-local features. Disabled flags add no
/// checks, so the existing no-flag doctor run still passes.
fn add_host_feature_checks(checks: &mut Vec<Check>, loaded: &Loaded) {
    // The Linux checks below are not meaningful on macOS (no systemctl, no
    // /run/rex socket, no sops key requirement). The Mac pass adds its own
    // app/LaunchAgent/pref checks; until then, a Mac with host.toml enabled
    // must not fail doctor for missing Linux paths.
    if cfg!(target_os = "macos") {
        mac_feature_checks(checks, loaded);
        return;
    }
    if !cfg!(target_os = "linux") {
        return;
    }
    let Some(root) = &loaded.root else {
        return;
    };
    let flags = match HostFlags::load(root) {
        Ok(flags) => flags,
        Err(error) => {
            checks.push(
                Check::fail("host-flags", "local/host.toml is invalid")
                    .detail(format!("{error:#}"))
                    .fix("fix local/host.toml, then rerun anix doctor"),
            );
            return;
        }
    };
    if flags.tailscale {
        tailscale_checks(checks);
    }
    if flags.rex {
        rex_checks(checks, &flags);
    }
}

fn mac_feature_checks(checks: &mut Vec<Check>, loaded: &Loaded) {
    let Some(root) = &loaded.root else {
        return;
    };
    let flags = match HostFlags::load(root) {
        Ok(flags) => flags,
        Err(error) => {
            checks.push(
                Check::fail("host-flags", "local/host.toml is invalid")
                    .detail(format!("{error:#}"))
                    .fix("fix local/host.toml, then rerun anix doctor"),
            );
            return;
        }
    };
    // MacPorts is the Intel long-term fallback. Its absence is normal before
    // the first switch and on Apple silicon, where nixpkgs still updates.
    if cfg!(target_arch = "x86_64") {
        let port = std::path::Path::new("/opt/local/bin/port");
        if port.is_file() {
            checks.push(Check::ok("macports", "MacPorts is installed at /opt/local"));
        } else {
            checks.push(
                Check::action("macports", "MacPorts is not installed")
                    .fix("run a host switch; the Intel module installs MacPorts 2.12.7"),
            );
        }
    }

    // The host firewall is intentionally left at the macOS default; report the
    // state so a remote-only machine does not hide a surprising change.
    let firewall = std::process::Command::new(
        "/usr/libexec/ApplicationFirewall/socketfilterfw",
    )
    .arg("--getglobalstate")
    .output();
    match firewall {
        Ok(output) if String::from_utf8_lossy(&output.stdout).contains("enabled.") => {
            checks.push(Check::ok("firewall", "Application Firewall is enabled"))
        }
        Ok(_) => checks.push(
            Check::warn("firewall", "Application Firewall is off")
                .detail("macOS default; SSH is key-only and the tailnet is the remote path")
                .fix("enable it in System Settings > Network > Firewall if this host needs one"),
        ),
        Err(error) => checks.push(
            Check::warn("firewall", "cannot read the Application Firewall state")
                .detail(format!("{error}")),
        ),
    }

    let ui = Ui::new(false, true);
    if flags.tailscale {
        match tailscale::status_json(&ui) {
            Ok(status) => {
                tailscale_node_check(
                    checks,
                    &status,
                    "amac",
                    tailscale::host_identity_mac_ok(&status),
                );
                magicdns_check(checks, &status);
            }
            Err(error) => {
                checks.push(
                    Check::action("tailscale-node", "host Tailscale is not reachable")
                        .detail(format!("{error:#}"))
                        .fix("run anix tailscale enable"),
                );
            }
        }
    } else if flags.rex {
        checks.push(
            Check::warn("tailscale-node", "host Tailscale is off")
                .fix("run anix tailscale enable if SSH or NFS should use the tailnet"),
        );
    }
    if flags.rex {
        match crate::rex_mac::healthy_now(&ui) {
            Ok(true) => checks.push(Check::ok("rex", "Rex app and tsnet are healthy")),
            Ok(false) => checks.push(
                Check::action("rex", "Rex is installed but not healthy")
                    .fix("run anix rex doctor, then anix rex repair --login"),
            ),
            Err(error) => checks.push(
                Check::action("rex", "Rex is not ready")
                    .detail(format!("{error:#}"))
                    .fix("run anix rex doctor, then anix rex enable"),
            ),
        }
    }
}

fn tailscale_checks(checks: &mut Vec<Check>) {
    if let Err(error) = tailscale::bin() {
        checks.push(
            Check::action("tailscale", "host Tailscale is not installed")
                .detail(format!("{error:#}"))
                .fix("run anix rebuild, then anix tailscale enable"),
        );
        return;
    }
    checks.push(Check::ok("tailscale", "tailscale is installed"));

    let ui = Ui::new(false, true);
    let status = match tailscale::status_json(&ui) {
        Ok(status) => status,
        Err(error) => {
            checks.push(
                Check::action("tailscale-node", "host Tailscale is not reachable")
                    .detail(format!("{error:#}"))
                    .fix("run anix tailscale enable"),
            );
            return;
        }
    };

    tailscale_node_check(checks, &status, "anix", tailscale::host_identity_ok(&status));
    magicdns_check(checks, &status);

    let expiry = status
        .get("Self")
        .and_then(|own| own.get("KeyExpiry"))
        .and_then(serde_json::Value::as_str);
    checks.push(key_expiry_check(expiry));

    if has_peer(&status, "apc") {
        checks.push(Check::ok("tailscale-apc", "Windows node apc is announced"));
    } else {
        checks.push(
            Check::warn("tailscale-apc", "Windows node apc is not announced")
                .fix("install and log in to Tailscale on apc"),
        );
    }
}

/// The same node-identity check on both platforms. A failed lookup can be a
/// DNS-name collision (`HostName = amac`, `DNSName = amac-1...`), which
/// `anix tailscale enable` cannot fix; name the label and send the user to the
/// admin console.
fn tailscale_node_check(
    checks: &mut Vec<Check>,
    status: &serde_json::Value,
    expected: &str,
    identity_ok: bool,
) {
    let state = status
        .get("BackendState")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    if state == "Running" {
        if identity_ok {
            checks.push(Check::ok(
                "tailscale-node",
                format!("host node is running as {expected}"),
            ));
        } else {
            let own = status.get("Self");
            let hostname = own
                .and_then(|node| node.get("HostName"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            let label = own
                .and_then(|node| node.get("DNSName"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .and_then(|name| name.trim_end_matches('.').split('.').next())
                .unwrap_or(hostname);
            checks.push(
                Check::action(
                    "tailscale-node",
                    format!(
                        "host node is {label} (HostName {hostname}), expected {expected}"
                    ),
                )
                .fix(
                    "rename the node in the tailnet admin console, then rerun anix tailscale enable",
                ),
            );
        }
    } else {
        checks.push(
            Check::action("tailscale-node", format!("host node is {state}"))
                .fix("run anix tailscale enable"),
        );
    }
}

fn magicdns_check(checks: &mut Vec<Check>, status: &serde_json::Value) {
    if status
        .get("BackendState")
        .and_then(serde_json::Value::as_str)
        != Some("Running")
    {
        return;
    }
    let suffix = status
        .get("MagicDNSSuffix")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if suffix.is_empty() {
        checks.push(
            Check::action("tailscale-magicdns", "MagicDNS is not reported")
                .fix("enable MagicDNS in the tailnet admin console"),
        );
    } else {
        checks.push(Check::ok("tailscale-magicdns", suffix.trim_end_matches('.')));
    }
}

fn key_expiry_check(expiry: Option<&str>) -> Check {
    key_expiry_check_at(expiry, &probe::now_utc())
}

fn key_expiry_check_at(expiry: Option<&str>, now: &str) -> Check {
    let Some(expiry) = expiry.filter(|value| !value.is_empty()) else {
        return Check::warn("tailscale-key", "host key expiry is not reported")
            .fix("check the host node's key expiry in the admin console");
    };
    if expiry.starts_with("0001-") {
        return Check::ok("tailscale-key", "host key does not expire");
    }
    let Some(expiry_seconds) = probe::parse_rfc3339(expiry) else {
        return Check::warn("tailscale-key", format!("host key expiry is not a valid timestamp ({expiry})"))
            .fix("check the host node's key expiry in the admin console");
    };
    let Some(now_seconds) = probe::parse_rfc3339(now) else {
        return Check::warn("tailscale-key", "cannot determine today's date")
            .fix("check the host node's key expiry in the admin console");
    };
    if expiry_seconds < now_seconds {
        return Check::action("tailscale-key", format!("host key expired ({expiry})"))
            .fix("reauthenticate the host node in the admin console");
    }
    if expiry_date(expiry) == expiry_date(now) {
        return Check::action("tailscale-key", format!("host key expires today ({expiry})"))
            .fix("reauthenticate the host node in the admin console");
    }
    Check::ok("tailscale-key", format!("host key expires {expiry}"))
}

fn expiry_date(expiry: &str) -> Option<String> {
    let seconds = crate::probe::parse_rfc3339(expiry)?;
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    Some(format!("{year:04}{month:02}{day:02}"))
}

/// Howard Hinnant's civil-from-days conversion, the inverse of the parser's
/// date arithmetic. Using the parsed instant keeps an offset timestamp on the
/// UTC day it actually expires.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096)
            / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

fn has_peer(status: &serde_json::Value, wanted: &str) -> bool {
    status
        .get("Peer")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|peers| {
            peers.values().any(|node| {
                let hostname = node
                    .get("HostName")
                    .and_then(serde_json::Value::as_str);
                let dns = node
                    .get("DNSName")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .and_then(|name| name.trim_end_matches('.').split('.').next());
                match dns {
                    Some(label) => label.eq_ignore_ascii_case(wanted),
                    None => hostname.is_some_and(|name| name.eq_ignore_ascii_case(wanted)),
                }
            })
        })
}

fn rex_checks(checks: &mut Vec<Check>, flags: &HostFlags) {
    let ui = Ui::new(false, true);
    let mut have_binary = false;
    if let Err(error) = rex::bin() {
        checks.push(
            Check::action("rex", "rex is not on PATH")
                .detail(format!("{error:#}"))
                .fix("run anix rebuild, or anix rex enable"),
        );
    } else {
        have_binary = true;
        checks.push(Check::ok("rex", "rex is installed"));
    }

    if std::path::Path::new(rex::SOCKET).exists() {
        checks.push(Check::ok("rex-socket", rex::SOCKET));
    } else {
        checks.push(
            Check::action("rex-socket", format!("{} is missing", rex::SOCKET))
                .fix("run anix rex start, or run the host switch"),
        );
    }

    match crate::proc::probe("systemctl", &["is-active", rex::SERVICE]) {
        Some(state) if state == "active" => {
            checks.push(Check::ok("rex-service", format!("{} is active", rex::SERVICE)))
        }
        Some(state) => checks.push(
            Check::action("rex-service", format!("{} is {state}", rex::SERVICE))
                .fix("run anix rex start, or run the host switch"),
        ),
        None => checks.push(
            Check::action("rex-service", format!("{} is not active", rex::SERVICE))
                .fix("run anix rex start, or run the host switch"),
        ),
    }

    match crate::proc::probe("id", &["-nG"]) {
        Some(groups) => {
            let groups: Vec<&str> = groups.split_whitespace().collect();
            for group in ["rex", "systemd-journal"] {
                if groups.contains(&group) {
                    checks.push(Check::ok(
                        if group == "rex" { "rex-group" } else { "journal-group" },
                        format!("{group} group is present"),
                    ));
                } else {
                    checks.push(
                        Check::action(
                            if group == "rex" { "rex-group" } else { "journal-group" },
                            format!("{group} group is missing"),
                        )
                        .fix(format!(
                            "run sudo usermod -aG {group} {} and log out and back in",
                            config::current_user()
                        )),
                    );
                }
            }
        }
        None => checks.push(
            Check::action("rex-group", "could not read the current user's groups")
                .fix("add the rex and systemd-journal groups, then log out and back in"),
        ),
    }

    if have_binary {
        match rex::server_status_json(&ui) {
            Ok(raw) => {
                let ts = rex::tsnet(&raw);
                if rex::healthy(&ts) {
                    if rex::identity_ok(&ts, "rex-anix") {
                        checks.push(Check::ok("rex-tsnet", "builtin tsnet is healthy"));
                    } else {
                        checks.push(
                            Check::action(
                                "rex-tsnet",
                                "builtin tsnet uses an unexpected DNS name",
                            )
                            .detail(format!(
                                "expected rex-anix or rex-anix-<n>, got {}",
                                ts.dns_name.as_deref().unwrap_or("none")
                            ))
                            .fix("check /etc/rex/init.lua and the tailnet DNS name"),
                        );
                    }
                } else if rex::needs_action(&ts) {
                    let mut check = Check::action(
                        "rex-tsnet",
                        "builtin tsnet needs enrollment in Rex",
                    )
                    .fix("run anix rex repair to finish enrollment");
                    if let Some(state) = &ts.state {
                        check = check.detail(format!("tsnet state: {state}"));
                    }
                    if let Some(auth) = &ts.auth_url {
                        check = check.detail(format!("auth URL: {auth}"));
                    }
                    checks.push(check);
                } else if ts.state.as_deref() == Some("disabled") {
                    checks.push(
                        Check::action("rex-tsnet", "builtin tsnet is disabled")
                            .fix("run anix rebuild; the service needs --tailscale"),
                    );
                } else {
                    checks.push(
                        Check::fail("rex-tsnet", "builtin tsnet is not healthy")
                            .fix("run anix rex doctor and anix rex repair"),
                    );
                }
                if ts.https_state.as_deref() != Some("available") || ts.dns_name.is_none() {
                    checks.push(
                        Check::action("rex-https", "MagicDNS/HTTPS is not ready")
                            .fix("check /etc/rex/init.lua and the tailnet admin console"),
                    );
                }
            }
            Err(error) => {
                let text = format!("{error:#}");
                if text.to_ascii_lowercase().contains("permission denied") {
                    checks.push(
                        Check::action("rex-tsnet", "the rex socket is permission denied")
                            .fix("add your user to the rex group, then log out and back in"),
                    );
                } else {
                    checks.push(
                        Check::action("rex-tsnet", "Rex server status is unavailable")
                            .detail(text)
                            .fix("run anix rex start, or run the host switch"),
                    );
                }
            }
        }
    }

    if !flags.tailscale {
        checks.push(
            Check::warn("rex-host-tailscale", "Rex is configured but host Tailscale is off")
                .detail("SSH and the Mac NFS mount may be unreachable over the tailnet")
                .fix("run anix tailscale enable"),
        );
    }
}

fn personal_age_key_usable() -> bool {
    secrets::personal_key()
        .ok()
        .and_then(|path| fs::read_to_string(path).ok())
        .is_some_and(|contents| has_age_secret(&contents))
}

/// age writes one `AGE-SECRET-KEY-1...` line per key. Only the shape is
/// checked here: the value is never copied into a summary or a detail.
fn has_age_secret(contents: &str) -> bool {
    contents.lines().any(|line| {
        line.trim()
            .strip_prefix("AGE-SECRET-KEY-")
            .is_some_and(|rest| !rest.is_empty())
    })
}

/// Returns the check and whether the key can be used to decrypt.
fn age_key_check() -> (Check, bool) {
    let path = match secrets::personal_key() {
        Ok(path) => path,
        Err(error) => {
            return (
                Check::action("age-key", "the personal age key cannot be located")
                    .detail(format!("{error:#}"))
                    .fix("set HOME, then rerun anix doctor"),
                false,
            )
        }
    };

    match fs::read_to_string(&path) {
        Ok(contents) if has_age_secret(&contents) => {
            (Check::ok("age-key", path.display().to_string()), true)
        }
        Ok(_) => (
            Check::action("age-key", "the personal age key has no AGE-SECRET-KEY- line")
                .detail(path.display().to_string())
                .fix("run anix install, or restore the key from your password manager"),
            false,
        ),
        Err(_) => (
            Check::action("age-key", "the personal age key is missing")
                .detail(path.display().to_string())
                .fix("run anix install, or restore the key from your password manager"),
            false,
        ),
    }
}

/// A missing file is something `anix install` fixes; a file that will not
/// decrypt is a real failure, because the switch would stop there.
fn secrets_check(loaded: &Loaded, host: &'static str) -> Check {
    let Some(root) = &loaded.root else {
        return Check::warn(
            "secrets",
            format!("no checkout, so {} cannot be checked", secrets::SECRETS_REL),
        )
        .fix("run anix from the checkout, or clone it to ~/.config/anix-config");
    };

    let file = secrets::secrets_file(root);
    if !file.exists() {
        return Check::action("secrets", format!("{} is missing", secrets::SECRETS_REL))
            .fix("run anix install to create and encrypt it");
    }
    if let Err(error) = HostFlags::load(root) {
        return Check::warn("secrets", "not checked while local/host.toml is invalid")
            .detail(format!("{error:#}"))
            .fix("fix local/host.toml, then rerun anix doctor");
    }

    // Doctor only captures output, so it never prompts: no dry run, and yes to
    // every question it will not be asked.
    let ui = Ui::new(false, true);
    let nix = Nix::new(&ui, root, host);
    let secrets = Secrets::new(&nix);
    // `anix mac` copies `local/` and the encrypted file, but not the personal
    // age key; the Mac decrypts with its SSH host key. Do not turn that
    // supported shape into a hard doctor failure.
    if host == "amac" && !personal_age_key_usable() {
        if let Ok(Some(recipient)) = secrets.host_recipient() {
            if fs::read_to_string(&file)
                .map(|text| text.contains(&recipient))
                .unwrap_or(false)
            {
                return Check::ok(
                    "secrets",
                    format!("{} lists the Mac host key", secrets::SECRETS_REL),
                );
            }
        }
        return Check::action("secrets", "the personal age key is missing on this Mac")
            .fix("restore the personal key, or rerun `anix mac` from anix to add the host recipient");
    }
    match secrets.missing_keys_for(host == "amac") {
        Ok(missing) if missing.is_empty() => Check::ok(
            "secrets",
            format!(
                "{} decrypts with the personal age key",
                secrets::SECRETS_REL
            ),
        ),
        Ok(missing)
            if missing.len() == 1 && missing[0] == secrets::TAILSCALE_AUTHKEY =>
        {
            Check::action("secrets", "tailscale-authkey is missing or empty")
                .detail(format!(
                    "{} is missing {}",
                    secrets::SECRETS_REL,
                    secrets::TAILSCALE_AUTHKEY
                ))
                .fix("run anix tailscale key, or use `anix install --no-tailscale` for CI")
        }
        Ok(missing) => Check::fail(
            "secrets",
            format!(
                "{} is missing {}",
                secrets::SECRETS_REL,
                missing.join(", ")
            ),
        )
        .fix("restore the age key that matches local/.sops.yaml, or run anix install"),
        Err(error) => {
            let text = format!("{error:#}");
            Check::fail(
                "secrets",
                format!(
                    "{} failed to decrypt or is missing a key",
                    secrets::SECRETS_REL
                ),
            )
            .detail(text)
            .fix("restore the age key that matches local/.sops.yaml, or run anix install")
        }
    }
}

fn print_human(report: &Report, ui: &Ui) {
    let color = ui.color_stdout();
    let unicode = ui.unicode();
    let paint = |text: &str, style: console::Style| {
        // Force the decision so `--color=always` survives a pipe and
        // `--color=never` never emits escapes, whatever console detects.
        style.force_styling(color).apply_to(text).to_string()
    };
    let facts = report.facts;
    let mut place = facts.system.clone();
    if let Some(release) = &facts.release {
        place.push_str(", ");
        place.push_str(release);
    }
    if facts.wsl {
        place.push_str(" (WSL)");
    }
    let separator = if unicode { "—" } else { "-" };

    println!(
        "{} {}{}",
        paint("anix doctor", console::Style::new().bold()),
        report.version,
        paint(&format!(" {separator} {place}"), console::Style::new().dim())
    );
    println!();

    let mut table = Table::new();
    table
        .load_style(preset(unicode))
        .set_content_arrangement(ContentArrangement::Dynamic);
    if color {
        table.enforce_styling();
    }
    table.set_width(crate::ui::table_width());
    table.set_header(vec!["", "check", "result"]);
    for check in report.checks {
        let (label, cell_color) = match check.status {
            Status::Ok => ("ok", Color::Green),
            Status::Warn => ("warn", Color::Yellow),
            Status::Fail => ("fail", Color::Red),
            Status::Action => ("todo", Color::Yellow),
        };
        let mut status = Cell::new(label);
        if color {
            status = status.fg(cell_color);
        }
        table.add_row(vec![status, Cell::new(check.id), Cell::new(&check.summary)]);
    }
    println!("{table}");

    // Keep the bordered table to the three short columns. Detail and fix text
    // is free-form (paths, error messages, commands), so print it below where
    // it can wrap without distorting the grid.
    for check in report.checks {
        if check.detail.is_none() && check.fix.is_none() {
            continue;
        }
        println!("  {}", check.id);
        if let Some(detail) = &check.detail {
            for line in detail.lines() {
                println!("    {line}");
            }
        }
        if let Some(fix) = &check.fix {
            println!("  fix: {fix}");
        }
    }

    println!();
    let mut failed = 0;
    let mut warned = 0;
    let mut actions = 0;
    for check in report.checks {
        match check.status {
            Status::Ok => {}
            Status::Warn => warned += 1,
            Status::Fail => failed += 1,
            Status::Action => actions += 1,
        }
    }
    if failed > 0 {
        println!(
            "{}",
            paint(
                &format!("{failed} check{} failed", plural(failed)),
                console::Style::new().red().bold()
            )
        );
    } else if actions > 0 {
        println!(
            "{}",
            paint(
                &format!(
                    "{actions} step{} need{} a human",
                    plural(actions),
                    if actions == 1 { "s" } else { "" }
                ),
                console::Style::new().yellow().bold()
            )
        );
    } else if warned > 0 {
        println!(
            "{}",
            paint(
                &format!("{warned} warning{}", plural(warned)),
                console::Style::new().yellow().bold()
            )
        );
    } else {
        println!(
            "{}",
            paint("all checks passed", console::Style::new().green().bold())
        );
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 {
        ""
    } else {
        "s"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(id: &'static str, status: Status) -> Check {
        Check {
            status,
            ..Check::ok(id, "test")
        }
    }

    #[test]
    fn exit_codes_follow_the_worst_check() {
        assert_eq!(exit_code(&[status("a", Status::Ok)]), 0);
        assert_eq!(
            exit_code(&[status("a", Status::Ok), status("b", Status::Warn)]),
            0
        );
        assert_eq!(exit_code(&[status("a", Status::Action)]), 3);
        assert_eq!(
            exit_code(&[status("a", Status::Action), status("b", Status::Fail)]),
            1
        );
    }

    #[test]
    fn finds_only_real_age_secret_lines() {
        assert!(has_age_secret("AGE-SECRET-KEY-1ABC\n"));
        assert!(has_age_secret(
            "# created: 2026-01-01\n# public key: age1xyz\nAGE-SECRET-KEY-1ABC\n"
        ));
        assert!(has_age_secret("  AGE-SECRET-KEY-1ABC  \n"));

        assert!(!has_age_secret(""));
        assert!(!has_age_secret("# public key: age1xyz\n"));
        assert!(!has_age_secret("AGE-SECRET-KEY-\n"));
        assert!(!has_age_secret("SOPS_AGE_KEY=AGE-SECRET-KEY-1ABC\n"));
    }

    #[test]
    fn key_expiry_compares_the_full_timestamp() {
        let now = "2026-12-04T12:00:00Z";
        assert_eq!(
            key_expiry_check_at(Some("2026-12-04T02:00:00Z"), now).status,
            Status::Action
        );
        assert_eq!(
            key_expiry_check_at(Some("2026-12-04T18:00:00Z"), now).status,
            Status::Action
        );
        assert_eq!(
            key_expiry_check_at(Some("2026-12-05T00:00:00Z"), now).status,
            Status::Ok
        );
        assert_eq!(
            key_expiry_check_at(Some("2026-12-03T00:00:00Z"), now).status,
            Status::Action
        );
        assert_eq!(
            key_expiry_check_at(Some("not-a-date"), now).status,
            Status::Warn
        );
        assert_eq!(
            key_expiry_check_at(Some("2026-12-04T18:00:00.5Z"), now).status,
            Status::Action
        );
        assert_eq!(
            key_expiry_check_at(Some("2026-12-04T18:00:00Z"), "").status,
            Status::Warn
        );
        assert_eq!(
            expiry_date("2026-12-04T00:00:00Z").as_deref(),
            Some("20261204")
        );
        assert_eq!(
            expiry_date("2026-12-04T23:00:00-05:00").as_deref(),
            Some("20261205")
        );
        assert_eq!(expiry_date("2026-04-31T00:00:00Z"), None);
    }

    #[test]
    fn apc_is_found_by_name_or_dns_label() {
        let by_name = serde_json::json!({
            "Peer": {"n": {"HostName": "apc"}}
        });
        assert!(has_peer(&by_name, "apc"));
        let by_dns = serde_json::json!({
            "Peer": {"n": {"DNSName": "apc.tailnet.ts.net."}}
        });
        assert!(has_peer(&by_dns, "apc"));
        let absent = serde_json::json!({"Peer": {}});
        assert!(!has_peer(&absent, "apc"));
    }

    #[test]
    fn a_collided_mac_node_reports_the_expected_name() {
        let status = serde_json::json!({
            "BackendState": "Running",
            "MagicDNSSuffix": "",
            "Self": {"HostName": "amac", "DNSName": "amac-1.tailnet.ts.net."}
        });
        let mut checks = Vec::new();
        tailscale_node_check(&mut checks, &status, "amac", false);
        magicdns_check(&mut checks, &status);
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0].status, Status::Action);
        assert!(checks[0].summary.contains("amac-1"));
        assert!(checks[0].summary.contains("expected amac"));
        assert!(checks[0]
            .fix
            .as_deref()
            .unwrap_or_default()
            .contains("rename the node"));
        assert_eq!(checks[1].id, "tailscale-magicdns");
        assert_eq!(checks[1].status, Status::Action);
    }
}
