use std::env;
use std::fs;

use serde::Serialize;

use crate::config::{self, Loaded};
use crate::proc::probe;

/// What `anix doctor` knows about this machine.
#[derive(Debug, Serialize)]
pub struct Facts {
    pub os: &'static str,
    pub arch: &'static str,
    pub system: String,
    pub host: &'static str,
    pub hostname: String,
    pub user: String,
    pub wsl: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
}

pub const SUPPORTED_OS: &[&str] = &["linux", "macos"];

pub fn supported_os(os: &str) -> bool {
    SUPPORTED_OS.contains(&os)
}

/// Today as YYYYMMDD, for default recovery-key names.
pub fn today() -> String {
    probe("date", &["+%Y%m%d"]).unwrap_or_else(|| "recovery".to_string())
}

/// The Nix system for this machine, such as `x86_64-linux` or `aarch64-darwin`.
pub fn system() -> String {
    format!(
        "{}-{}",
        std::env::consts::ARCH,
        nix_os(std::env::consts::OS)
    )
}

fn nix_os(os: &str) -> &str {
    match os {
        "macos" => "darwin",
        other => other,
    }
}

/// The machine this host is configured to be.
pub fn host(os: &str) -> &'static str {
    if os == "macos" {
        "amac"
    } else {
        "anix"
    }
}

pub fn facts(loaded: &Loaded) -> Facts {
    let os = std::env::consts::OS;
    Facts {
        os,
        arch: std::env::consts::ARCH,
        system: system(),
        host: host(os),
        hostname: hostname(),
        user: config::current_user(),
        wsl: is_wsl(),
        release: release(os),
        nix: probe("nix", &["--version"]),
        git: probe("git", &["--version"]),
        root: loaded.root.as_ref().map(|path| path.display().to_string()),
        config: loaded.path.as_ref().map(|path| path.display().to_string()),
    }
}

fn hostname() -> String {
    if let Ok(text) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let name = text.trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    probe("hostname", &[]).unwrap_or_else(|| "unknown".to_string())
}

pub fn is_wsl() -> bool {
    env::var_os("WSL_DISTRO_NAME").is_some()
        || ["/proc/sys/kernel/osrelease", "/proc/version"]
            .iter()
            .any(|path| {
                fs::read_to_string(path)
                    .map(|text| text.to_ascii_lowercase().contains("microsoft"))
                    .unwrap_or(false)
            })
}

fn release(os: &str) -> Option<String> {
    if os == "macos" {
        let version = probe("sw_vers", &["-productVersion"])?;
        return Some(format!("macOS {version}"));
    }
    let text = fs::read_to_string("/etc/os-release").ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map(|value| value.trim().trim_matches('"').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_macos_to_darwin() {
        assert_eq!(nix_os("macos"), "darwin");
        assert_eq!(nix_os("linux"), "linux");
    }

    #[test]
    fn picks_the_configured_host() {
        assert_eq!(host("linux"), "anix");
        assert_eq!(host("macos"), "amac");
    }

    #[test]
    fn system_has_two_parts() {
        let system = system();
        let (arch, os) = system.split_once('-').unwrap();
        assert!(!arch.is_empty() && !os.is_empty());
    }

    #[test]
    fn only_linux_and_macos_are_supported() {
        assert!(supported_os("linux"));
        assert!(supported_os("macos"));
        assert!(!supported_os("windows"));
    }
}
