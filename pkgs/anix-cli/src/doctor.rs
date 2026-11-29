use anyhow::Result;
use serde::Serialize;

use crate::cli::{DoctorArgs, Host};
use crate::config::{self, Loaded};
use crate::probe::{self, Facts};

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
            Some(windows) => checks.push(
                Check::action("interop", crate::interop::summary(&windows))
                    .fix("run anix interop for the restart steps"),
            ),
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

    checks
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
}
