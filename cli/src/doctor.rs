use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config;
use crate::status;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub status: CheckStatus,
    pub message: String,
}

impl Check {
    pub fn new(name: &str, status: CheckStatus, message: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            status,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Summary {
    pub ok: usize,
    pub warn: usize,
    pub fail: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DoctorReport {
    pub healthy: bool,
    pub summary: Summary,
    pub checks: Vec<Check>,
}

impl DoctorReport {
    pub fn from_checks(checks: Vec<Check>) -> Self {
        let ok = checks
            .iter()
            .filter(|check| check.status == CheckStatus::Ok)
            .count();
        let warn = checks
            .iter()
            .filter(|check| check.status == CheckStatus::Warn)
            .count();
        let fail = checks
            .iter()
            .filter(|check| check.status == CheckStatus::Fail)
            .count();
        Self {
            healthy: fail == 0,
            summary: Summary { ok, warn, fail },
            checks,
        }
    }
}

enum ServiceState {
    Active,
    Inactive,
    Unavailable,
}

fn systemctl_is_active(unit: &str) -> ServiceState {
    match Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .status()
    {
        Ok(status) if status.success() => ServiceState::Active,
        Ok(_) => ServiceState::Inactive,
        Err(_) => ServiceState::Unavailable,
    }
}

fn directory_check(name: &str, path: &str, ok_message: &str, missing_message: &str) -> Check {
    match std::fs::metadata(Path::new(path)) {
        Ok(meta) if meta.is_dir() => Check::new(name, CheckStatus::Ok, ok_message),
        Ok(_) => Check::new(
            name,
            CheckStatus::Fail,
            format!("{path} exists but is not a directory"),
        ),
        Err(_) => Check::new(name, CheckStatus::Fail, missing_message),
    }
}

pub fn collect() -> DoctorReport {
    let mut checks = Vec::new();
    let root = config::config_root();
    let root_display = root.display().to_string();

    match status::detect_nix_version() {
        Some(version) => checks.push(Check::new("nix", CheckStatus::Ok, version)),
        None => checks.push(Check::new(
            "nix",
            CheckStatus::Fail,
            "nix is not installed or `nix --version` failed",
        )),
    }

    match config::resolve_host_name() {
        Ok(host) => checks.push(Check::new(
            "host",
            CheckStatus::Ok,
            format!("host resolved: {host}"),
        )),
        Err(err) => checks.push(Check::new(
            "host",
            CheckStatus::Fail,
            format!("host discovery failed: {err:#}"),
        )),
    }

    let etc_anix_present = format!("{root_display} is present");
    let etc_anix_missing = format!("{root_display} is missing; host is not configured");
    checks.push(directory_check(
        "etc-anix",
        &root_display,
        &etc_anix_present,
        &etc_anix_missing,
    ));
    checks.push(directory_check(
        "var-lib-anix",
        "/var/lib/anix",
        "/var/lib/anix is present",
        "/var/lib/anix is missing",
    ));

    if Path::new("/run/systemd/system").is_dir() {
        checks.push(Check::new("systemd", CheckStatus::Ok, "systemd is running"));
    } else {
        checks.push(Check::new(
            "systemd",
            CheckStatus::Fail,
            "systemd is not running (/run/systemd/system missing)",
        ));
    }

    match systemctl_is_active("tailscaled") {
        ServiceState::Active => checks.push(Check::new(
            "tailscaled",
            CheckStatus::Ok,
            "tailscaled service is active",
        )),
        ServiceState::Inactive => checks.push(Check::new(
            "tailscaled",
            CheckStatus::Fail,
            "tailscaled service is not active",
        )),
        ServiceState::Unavailable => checks.push(Check::new(
            "tailscaled",
            CheckStatus::Fail,
            "systemctl is unavailable; cannot verify tailscaled",
        )),
    }

    match systemctl_is_active("sshd") {
        ServiceState::Active => checks.push(Check::new(
            "sshd",
            CheckStatus::Ok,
            "sshd service is active",
        )),
        ServiceState::Inactive => checks.push(Check::new(
            "sshd",
            CheckStatus::Warn,
            "sshd service is not active; remote access will be unavailable",
        )),
        ServiceState::Unavailable => checks.push(Check::new(
            "sshd",
            CheckStatus::Warn,
            "systemctl is unavailable; cannot verify sshd",
        )),
    }

    DoctorReport::from_checks(checks)
}

fn status_label(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Ok => "ok",
        CheckStatus::Warn => "warn",
        CheckStatus::Fail => "fail",
    }
}

pub fn print_human(report: &DoctorReport) {
    for check in &report.checks {
        println!(
            "{:<4} {}: {}",
            status_label(check.status).to_uppercase(),
            check.name,
            check.message
        );
    }
    println!(
        "summary: {} ok, {} warn, {} fail",
        report.summary.ok, report.summary.warn, report.summary.fail
    );
}

pub fn run(json: bool) -> Result<DoctorReport> {
    let report = collect();
    if json {
        let rendered =
            serde_json::to_string_pretty(&report).context("serializing doctor report as JSON")?;
        println!("{rendered}");
    } else {
        print_human(&report);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_report() -> DoctorReport {
        DoctorReport::from_checks(vec![
            Check::new("nix", CheckStatus::Ok, "nix (Nix) 2.30.1"),
            Check::new("etc-anix", CheckStatus::Ok, "/etc/anix is present"),
            Check::new("sshd", CheckStatus::Warn, "sshd service is not active"),
            Check::new(
                "tailscaled",
                CheckStatus::Fail,
                "tailscaled service is not active",
            ),
        ])
    }

    #[test]
    fn doctor_report_serializes_to_expected_json() {
        let report = sample_report();
        assert!(!report.healthy);
        assert_eq!(
            report.summary,
            Summary {
                ok: 2,
                warn: 1,
                fail: 1
            }
        );
        let value = serde_json::to_value(&report).expect("serialize doctor report");
        assert_eq!(
            value,
            json!({
                "healthy": false,
                "summary": { "ok": 2, "warn": 1, "fail": 1 },
                "checks": [
                    { "name": "nix", "status": "ok", "message": "nix (Nix) 2.30.1" },
                    { "name": "etc-anix", "status": "ok", "message": "/etc/anix is present" },
                    { "name": "sshd", "status": "warn", "message": "sshd service is not active" },
                    { "name": "tailscaled", "status": "fail", "message": "tailscaled service is not active" }
                ]
            })
        );
    }

    #[test]
    fn doctor_report_round_trips() {
        let report = sample_report();
        let rendered = serde_json::to_string(&report).expect("serialize");
        let parsed: DoctorReport = serde_json::from_str(&rendered).expect("deserialize");
        assert_eq!(parsed, report);
    }

    #[test]
    fn doctor_report_without_failures_is_healthy() {
        let report = DoctorReport::from_checks(vec![
            Check::new("nix", CheckStatus::Ok, "ok"),
            Check::new("sshd", CheckStatus::Warn, "not active"),
        ]);
        assert!(report.healthy);
        assert_eq!(report.summary.fail, 0);
        assert_eq!(report.summary.warn, 1);
        assert_eq!(report.summary.ok, 1);
    }
}
