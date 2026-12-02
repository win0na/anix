use std::fs;

use anyhow::Result;
use serde::Serialize;

use crate::cli::{DoctorArgs, Host};
use crate::config::{self, Loaded};
use crate::nix::Nix;
use crate::probe::{self, Facts};
use crate::secrets::{self, Secrets};
use crate::ui::Ui;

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

pub fn run(args: DoctorArgs) -> Result<u8> {
    let loaded = config::load();
    let facts = probe::facts(&loaded);
    let checks = inspect(&facts, &loaded, args.host);
    let code = exit_code(&checks);

    let report = Report {
        version: env!("CARGO_PKG_VERSION"),
        ok: code == 0,
        exit_code: code,
        facts: &facts,
        checks: &checks,
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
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

fn inspect(facts: &Facts, loaded: &Loaded, requested: Option<Host>) -> Vec<Check> {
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
            // NixOS needs no Windows elevation: nothing after the migration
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

    match requested {
        Some(wanted) if wanted.name() != facts.host => checks.push(
            Check::warn(
                "host",
                format!(
                    "requested {}, but this machine looks like {}",
                    wanted.name(),
                    facts.host
                ),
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
                .fix("run anix from the checkout, or clone it to ~/.config/anix"),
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

    if loaded.config.anix == facts.user {
        checks.push(Check::ok("user", facts.user.clone()));
    } else {
        checks.push(
            Check::warn(
                "user",
                format!(
                    "configured anix user is {}, but the current user is {}",
                    loaded.config.anix, facts.user
                ),
            )
            .fix("edit anix in local/anix.toml, or run as the configured user"),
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

    checks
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
        .fix("run anix from the checkout, or clone it to ~/.config/anix");
    };

    let file = secrets::secrets_file(root);
    if !file.exists() {
        return Check::action("secrets", format!("{} is missing", secrets::SECRETS_REL))
            .fix("run anix install to create and encrypt it");
    }

    // Doctor only captures output, so it never prompts: no dry run, and yes to
    // every question it will not be asked.
    let ui = Ui::new(false, true);
    let nix = Nix::new(&ui, root, host);
    match Secrets::new(&nix).check_keys() {
        Ok(()) => Check::ok(
            "secrets",
            format!(
                "{} decrypts with the personal age key",
                secrets::SECRETS_REL
            ),
        ),
        Err(error) => Check::fail(
            "secrets",
            format!(
                "{} failed to decrypt or is missing a key",
                secrets::SECRETS_REL
            ),
        )
        .detail(format!("{error:#}"))
        .fix("restore the age key that matches local/.sops.yaml, or run anix install"),
    }
}

fn print_human(report: &Report) {
    let facts = report.facts;
    let mut place = facts.system.clone();
    if let Some(release) = &facts.release {
        place.push_str(", ");
        place.push_str(release);
    }
    if facts.wsl {
        place.push_str(" (WSL)");
    }

    println!(
        "{} {}{}",
        paint("anix doctor", console::Style::new().bold()),
        report.version,
        paint(&format!(" — {place}"), console::Style::new().dim())
    );
    println!();

    let width = report.checks.iter().map(|c| c.id.len()).max().unwrap_or(0);
    for check in report.checks {
        let (label, style) = match check.status {
            Status::Ok => ("ok", console::Style::new().green()),
            Status::Warn => ("warn", console::Style::new().yellow()),
            Status::Fail => ("fail", console::Style::new().red()),
            Status::Action => ("todo", console::Style::new().yellow()),
        };
        println!(
            "  {}  {:<width$}  {}",
            paint(&format!("{label:<4}"), style),
            check.id,
            check.summary,
            width = width
        );
        if let Some(detail) = &check.detail {
            println!("        {:<width$}  {}", "", detail, width = width);
        }
        if let Some(fix) = &check.fix {
            println!(
                "        {:<width$}  {}",
                "",
                paint(&format!("fix: {fix}"), console::Style::new().dim()),
                width = width
            );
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

fn paint(text: &str, style: console::Style) -> String {
    if colors() {
        style.apply_to(text).to_string()
    } else {
        text.to_string()
    }
}

fn colors() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if std::env::var("TERM").is_ok_and(|term| term == "dumb") {
        return false;
    }
    console::Term::stdout().is_term()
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
}
