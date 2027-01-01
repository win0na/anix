use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config;
use crate::host::{self, enabled_features, HostOptions};

#[allow(dead_code)]
pub const ETC_ANIX: &str = "/etc/anix";
pub const ETC_NIXOS: &str = "/etc/nixos";
pub const VAR_LIB_ANIX: &str = "/var/lib/anix";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathStatus {
    pub path: String,
    pub exists: bool,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NixosLinkStatus {
    pub path: String,
    pub exists: bool,
    pub is_symlink: bool,
    pub target: Option<String>,
    pub points_to_etc_anix: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusReport {
    /// Whether the configured anix root is present as a directory.
    pub configured: bool,
    pub hostname: String,
    pub nix_version: Option<String>,
    pub etc_anix: PathStatus,
    pub etc_nixos: NixosLinkStatus,
    pub var_lib_anix: PathStatus,
    /// Validated host name discovered from ANIX_HOST or the system hostname.
    pub host: Option<String>,
    pub profiles: Vec<String>,
    pub features: Vec<String>,
    pub host_options: Option<HostOptions>,
    pub host_error: Option<String>,
}

pub(crate) fn detect_nix_version() -> Option<String> {
    let output = Command::new("nix").arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

fn inspect_path(path: &str) -> PathStatus {
    match fs::metadata(path) {
        Ok(meta) => PathStatus {
            path: path.to_string(),
            exists: true,
            is_dir: meta.is_dir(),
        },
        Err(_) => PathStatus {
            path: path.to_string(),
            exists: false,
            is_dir: false,
        },
    }
}

fn inspect_nixos_link(root: &Path) -> NixosLinkStatus {
    let path = Path::new(ETC_NIXOS);
    let root_string = root.to_string_lossy().into_owned();
    let Ok(meta) = fs::symlink_metadata(path) else {
        return NixosLinkStatus {
            path: ETC_NIXOS.to_string(),
            exists: false,
            is_symlink: false,
            target: None,
            points_to_etc_anix: false,
        };
    };
    let is_symlink = meta.file_type().is_symlink();
    let target = if is_symlink {
        fs::read_link(path)
            .ok()
            .map(|target| target.to_string_lossy().into_owned())
    } else {
        None
    };
    let points_to_etc_anix = target.as_deref() == Some(root_string.as_str())
        || match (fs::canonicalize(path), fs::canonicalize(root)) {
            (Ok(link), Ok(anix)) => link == anix,
            _ => false,
        };
    NixosLinkStatus {
        path: ETC_NIXOS.to_string(),
        exists: true,
        is_symlink,
        target,
        points_to_etc_anix,
    }
}

pub fn collect() -> StatusReport {
    let root = config::config_root();
    let root_string = root.to_string_lossy().into_owned();
    let etc_anix = inspect_path(&root_string);
    let host_result = config::resolve_host_name();
    let hostname = host_result
        .as_ref()
        .cloned()
        .unwrap_or_else(|_| config::detect_hostname());
    let host = host_result.as_ref().ok().cloned();
    let mut host_error = host_result.as_ref().err().map(|err| format!("{err:#}"));
    let mut host_options = None;

    if etc_anix.exists && etc_anix.is_dir {
        if let Some(host_name) = &host {
            match host::read_host_options(&root, host_name) {
                Ok(options) => host_options = Some(options),
                Err(err) => {
                    if host_error.is_none() {
                        host_error = Some(format!("{err:#}"));
                    }
                }
            }
        }
    }

    let profiles = host_options
        .as_ref()
        .map(|options| options.profiles.clone())
        .unwrap_or_default();
    let features = host_options
        .as_ref()
        .map(enabled_features)
        .unwrap_or_default();

    StatusReport {
        configured: etc_anix.exists && etc_anix.is_dir,
        hostname,
        nix_version: detect_nix_version(),
        etc_anix,
        etc_nixos: inspect_nixos_link(&root),
        var_lib_anix: inspect_path(VAR_LIB_ANIX),
        host,
        profiles,
        features,
        host_options,
        host_error,
    }
}

fn describe_path(status: &PathStatus) -> String {
    if status.is_dir {
        "present (directory)".to_string()
    } else if status.exists {
        "present (not a directory)".to_string()
    } else {
        "missing".to_string()
    }
}

fn describe_link(status: &NixosLinkStatus) -> String {
    if !status.exists {
        return "missing".to_string();
    }
    if !status.is_symlink {
        return "present (not a symlink)".to_string();
    }
    let target = status.target.as_deref().unwrap_or("?");
    if status.points_to_etc_anix {
        format!("symlink -> {target} (points to /etc/anix)")
    } else {
        format!("symlink -> {target}")
    }
}

pub fn print_human(report: &StatusReport) {
    println!("hostname: {}", report.hostname);
    println!(
        "nix: {}",
        report.nix_version.as_deref().unwrap_or("not found")
    );
    println!("/etc/anix: {}", describe_path(&report.etc_anix));
    println!("/etc/nixos: {}", describe_link(&report.etc_nixos));
    println!("/var/lib/anix: {}", describe_path(&report.var_lib_anix));
    if let Some(host) = &report.host {
        println!("host: {host}");
    }
    if let Some(options) = &report.host_options {
        println!("primaryUser: {}", options.primary_user);
        println!("platform: {}", options.platform);
        println!(
            "profiles: {}",
            if report.profiles.is_empty() {
                "(none)".to_string()
            } else {
                report.profiles.join(", ")
            }
        );
        println!(
            "features: {}",
            if report.features.is_empty() {
                "(none)".to_string()
            } else {
                report.features.join(", ")
            }
        );
    } else if let Some(error) = &report.host_error {
        println!("host configuration: unavailable ({error})");
    } else if !report.configured {
        println!("host configuration: not configured");
    }
}

pub fn run(json: bool) -> Result<()> {
    let report = collect();
    if json {
        let rendered =
            serde_json::to_string_pretty(&report).context("serializing status report as JSON")?;
        println!("{rendered}");
    } else {
        print_human(&report);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_report() -> StatusReport {
        StatusReport {
            configured: true,
            hostname: "anix-test".to_string(),
            nix_version: Some("nix (Nix) 2.30.1".to_string()),
            etc_anix: PathStatus {
                path: "/etc/anix".to_string(),
                exists: true,
                is_dir: true,
            },
            etc_nixos: NixosLinkStatus {
                path: "/etc/nixos".to_string(),
                exists: true,
                is_symlink: true,
                target: Some("/etc/anix".to_string()),
                points_to_etc_anix: true,
            },
            var_lib_anix: PathStatus {
                path: "/var/lib/anix".to_string(),
                exists: false,
                is_dir: false,
            },
            host: Some("ci-base".to_string()),
            profiles: vec!["base".to_string(), "desktop".to_string()],
            features: vec!["recovery".to_string()],
            host_options: Some(HostOptions {
                host_name: "ci-base".to_string(),
                profiles: vec!["base".to_string(), "desktop".to_string()],
                features: host::Features {
                    gaming: false,
                    recovery: true,
                },
                ..HostOptions::default()
            }),
            host_error: None,
        }
    }

    #[test]
    fn status_report_serializes_to_expected_json() {
        let value = serde_json::to_value(sample_report()).expect("serialize status report");
        assert_eq!(
            value,
            json!({
                "configured": true,
                "hostname": "anix-test",
                "nix_version": "nix (Nix) 2.30.1",
                "etc_anix": {
                    "path": "/etc/anix",
                    "exists": true,
                    "is_dir": true
                },
                "etc_nixos": {
                    "path": "/etc/nixos",
                    "exists": true,
                    "is_symlink": true,
                    "target": "/etc/anix",
                    "points_to_etc_anix": true
                },
                "var_lib_anix": {
                    "path": "/var/lib/anix",
                    "exists": false,
                    "is_dir": false
                },
                "host": "ci-base",
                "profiles": ["base", "desktop"],
                "features": ["recovery"],
                "host_options": {
                    "hostName": "ci-base",
                    "primaryUser": "anix",
                    "sshAuthorizedKeys": [],
                    "timeZone": "UTC",
                    "stateVersion": "26.11",
                    "platform": "nixos",
                    "profiles": ["base", "desktop"],
                    "features": { "gaming": false, "recovery": true },
                    "desktop": { "autologin": null },
                    "tailscale": {
                        "authMode": "login",
                        "storeAuthKey": false,
                        "authKeyFile": null,
                        "authKeySecret": "tailscale-authkey"
                    },
                    "t2": { "stayAwakeOnBattery": false, "enableIGPU": true },
                    "recovery": { "initrdPort": 4597, "windowsFallback": false },
                    "secrets": { "present": {} },
                    "windows": { "enable": false }
                },
                "host_error": null
            })
        );
    }

    #[test]
    fn status_report_round_trips_and_handles_missing_nix() {
        let mut report = sample_report();
        report.nix_version = None;
        report.configured = false;
        report.host = None;
        report.host_options = None;
        report.profiles.clear();
        report.features.clear();
        report.host_error = Some("host not available".to_string());
        report.etc_anix.exists = false;
        report.etc_anix.is_dir = false;

        let rendered = serde_json::to_string(&report).expect("serialize");
        let parsed: StatusReport = serde_json::from_str(&rendered).expect("deserialize");
        assert_eq!(parsed, report);

        let value = serde_json::to_value(&parsed).expect("to_value");
        assert!(value["nix_version"].is_null());
        assert!(value["host"].is_null());
        assert_eq!(value["etc_anix"]["exists"], false);
        assert_eq!(value["profiles"], json!([]));
    }
}
