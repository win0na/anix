use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{bail, Result};

pub const DEFAULT_CONFIG_ROOT: &str = "/etc/anix";
pub const DEFAULT_STATE_DIR: &str = "/var/lib/anix";

/// Configuration root, overridable with ANIX_CONFIG_DIR.
pub fn config_root() -> PathBuf {
    match env::var("ANIX_CONFIG_DIR") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
        _ => PathBuf::from(DEFAULT_CONFIG_ROOT),
    }
}

/// State directory for host age/recovery keys. Defaults to /var/lib/anix;
/// ANIX_STATE_DIR (or ANIX_VAR_LIB) allows safe testing and non-root setups.
pub fn state_dir() -> PathBuf {
    for name in ["ANIX_STATE_DIR", "ANIX_VAR_LIB"] {
        if let Ok(value) = env::var(name) {
            if !value.trim().is_empty() {
                return PathBuf::from(value.trim());
            }
        }
    }
    PathBuf::from(DEFAULT_STATE_DIR)
}

/// Host names are used as file names and flake attribute names. Keep the
/// allowlist deliberately narrow and reject traversal explicitly.
pub fn validate_host_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("host name must not be empty");
    }
    if name == "." || name == ".." || name.contains("..") {
        bail!("host name {name:?} must not contain path traversal");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        bail!(
            "host name {name:?} contains invalid characters; allowed characters are A-Z, a-z, 0-9, '.', '_' and '-'"
        );
    }
    Ok(())
}

#[allow(dead_code)]
pub fn is_valid_host_name(name: &str) -> bool {
    validate_host_name(name).is_ok()
}

/// Best-effort raw hostname discovery, independent of ANIX_HOST.
pub fn detect_hostname() -> String {
    if let Ok(output) = Command::new("hostname").output() {
        if output.status.success() {
            let hostname = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !hostname.is_empty() {
                return hostname;
            }
        }
    }
    if let Ok(hostname) = fs::read_to_string("/etc/hostname") {
        let hostname = hostname.trim();
        if !hostname.is_empty() {
            return hostname.to_string();
        }
    }
    if let Ok(hostname) = env::var("HOSTNAME") {
        let hostname = hostname.trim();
        if !hostname.is_empty() {
            return hostname.to_string();
        }
    }
    "unknown".to_string()
}

/// Pure selection logic for host discovery (testable without touching env).
pub fn select_host_name(env_override: Option<&str>, detected: &str) -> Result<String> {
    let raw = match env_override {
        Some(value) if !value.trim().is_empty() => value.trim(),
        _ => detected.trim(),
    };
    validate_host_name(raw)?;
    Ok(raw.to_string())
}

pub fn resolve_host_name() -> Result<String> {
    let override_value = env::var("ANIX_HOST").ok();
    select_host_name(override_value.as_deref(), &detect_hostname())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_host_names_are_accepted() {
        for name in ["ci-base", "host.example", "A_b-9", "a", "192.0.2.1"] {
            assert!(
                validate_host_name(name).is_ok(),
                "expected {name:?} to be valid"
            );
            assert!(is_valid_host_name(name));
        }
    }

    #[test]
    fn host_names_reject_traversal_and_bad_characters() {
        for name in [
            "",
            ".",
            "..",
            "../host",
            "host/../other",
            "a/b",
            "a b",
            "host\\x",
            "host\n",
            "host#x",
            "host?x",
            "café",
        ] {
            assert!(
                validate_host_name(name).is_err(),
                "expected {name:?} to be rejected"
            );
            assert!(!is_valid_host_name(name));
        }
    }

    #[test]
    fn host_selection_prefers_env_override() {
        assert_eq!(
            select_host_name(Some("ci-t2"), "actual-host").unwrap(),
            "ci-t2"
        );
        assert_eq!(
            select_host_name(Some("  ci-t2  "), "actual").unwrap(),
            "ci-t2"
        );
        assert_eq!(
            select_host_name(None, "actual-host").unwrap(),
            "actual-host"
        );
        assert_eq!(
            select_host_name(Some(""), "actual-host").unwrap(),
            "actual-host"
        );
    }

    #[test]
    fn host_selection_rejects_bad_override() {
        assert!(select_host_name(Some("../escape"), "safe").is_err());
        assert!(select_host_name(None, "bad host").is_err());
    }
}
