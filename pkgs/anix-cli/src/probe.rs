use std::fs;
use std::path::Path;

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

/// The current UTC time as RFC 3339, for comparing a key expiry exactly.
pub fn now_utc() -> String {
    probe("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"]).unwrap_or_default()
}

/// Days in a civil month, including the Gregorian leap-year rule.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// Parse an RFC 3339 timestamp to Unix seconds. Fractional seconds and a
/// numeric offset are accepted. Returns `None` for a malformed value instead
/// of letting a string comparison call it expired.
pub(crate) fn parse_rfc3339(value: &str) -> Option<i64> {
    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't'))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    fn number(bytes: &[u8], start: usize, len: usize) -> Option<i64> {
        let slice = bytes.get(start..start + len)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse().ok()
    }
    let year = number(bytes, 0, 4)?;
    let month = number(bytes, 5, 2)?;
    let day = number(bytes, 8, 2)?;
    let hour = number(bytes, 11, 2)?;
    let minute = number(bytes, 14, 2)?;
    let second = number(bytes, 17, 2)?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut index = 19;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == start {
            return None;
        }
    }
    let offset = match bytes.get(index) {
        Some(b'Z' | b'z') if index + 1 == bytes.len() => 0,
        Some(sign @ (b'+' | b'-')) => {
            let hours = number(bytes, index + 1, 2)?;
            if bytes.get(index + 3) != Some(&b':') {
                return None;
            }
            let minutes = number(bytes, index + 4, 2)?;
            if hours > 23 || minutes > 59 || index + 6 != bytes.len() {
                return None;
            }
            let value = hours * 3600 + minutes * 60;
            if *sign == b'+' { value } else { -value }
        }
        _ => return None,
    };
    // Howard Hinnant's civil-date conversion, with 1970-01-01 as day zero.
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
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

/// The host a platform/OS pair is configured to be. Pure, for tests.
pub fn host_name(os: &str, wsl: bool) -> &'static str {
    if os == "macos" {
        "amac"
    } else if wsl {
        "awsl"
    } else {
        "anix"
    }
}

/// The machine this host is configured to be.
pub fn host() -> &'static str {
    host_name(std::env::consts::OS, is_wsl())
}

pub fn facts(loaded: &Loaded) -> Facts {
    let os = std::env::consts::OS;
    Facts {
        os,
        arch: std::env::consts::ARCH,
        system: system(),
        host: host(),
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

/// WSL is decided by the kernel, not by `WSL_DISTRO_NAME`: the variable is
/// inherited by processes and set by test harnesses, while a plain Linux host
/// has neither a Microsoft kernel nor the vsock/interop pair WSL2 exposes.
pub fn is_wsl() -> bool {
    // The fast e2e job is plain Linux with stubbed Windows tools; install.sh
    // uses the same marker to skip its plain-host gate.
    if std::env::var_os("ANIX_E2E_SOURCE").is_some() {
        return true;
    }
    let version = fs::read_to_string("/proc/version").ok();
    wsl_markers(
        version.as_deref(),
        Path::new("/dev/vsock").exists(),
        Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists(),
    )
}

/// The marker rule `install.sh` uses. Pure, for tests.
fn wsl_markers(version: Option<&str>, vsock: bool, interop: bool) -> bool {
    version.is_some_and(|text| text.to_ascii_lowercase().contains("microsoft")) || (vsock && interop)
}

/// WSL2 is decided the way `install.sh` does: vsock is WSL2-only, a stock WSL1
/// kernel is `*-Microsoft`, and a custom WSL2 kernel still has the distro name
/// and interop handler.
pub fn is_wsl2() -> bool {
    // The fast e2e job is plain Linux with stubbed Windows tools; install.sh
    // skips its WSL2 gate there too.
    if std::env::var_os("ANIX_E2E_SOURCE").is_some() {
        return true;
    }
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").ok();
    wsl2_markers(
        release.as_deref(),
        Path::new("/dev/vsock").exists(),
        std::env::var_os("WSL_DISTRO_NAME").is_some(),
        Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists(),
    )
}

/// The rule `install.sh` uses for WSL2. Pure, for tests.
fn wsl2_markers(release: Option<&str>, vsock: bool, distro: bool, interop: bool) -> bool {
    if vsock {
        return true;
    }
    if release.is_some_and(|text| text.to_ascii_lowercase().contains("-microsoft")) {
        return false;
    }
    distro && interop
}

/// systemd is running when it manages the system.
pub fn systemd() -> bool {
    Path::new("/run/systemd/system").is_dir()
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
        assert_eq!(host_name("linux", false), "anix");
        assert_eq!(host_name("linux", true), "awsl");
        assert_eq!(host_name("macos", false), "amac");
        assert_eq!(host_name("macos", true), "amac");
    }

    #[test]
    fn system_has_two_parts() {
        let system = system();
        let (arch, os) = system.split_once('-').unwrap();
        assert!(!arch.is_empty() && !os.is_empty());
    }

    #[test]
    fn rfc3339_parses_offsets_and_fractions() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-12-04T12:00:00Z"), Some(1_796_385_600));
        assert_eq!(
            parse_rfc3339("2026-12-04T14:00:00+02:00"),
            parse_rfc3339("2026-12-04T12:00:00Z")
        );
        assert_eq!(
            parse_rfc3339("2026-12-04T12:00:00.5Z"),
            parse_rfc3339("2026-12-04T12:00:00Z")
        );
        assert_eq!(parse_rfc3339("not-a-date"), None);
        assert_eq!(parse_rfc3339("2026-13-04T12:00:00Z"), None);
        assert_eq!(parse_rfc3339("2026-02-29T12:00:00Z"), None);
        assert_eq!(parse_rfc3339("2026-04-31T12:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-02-29T12:00:00Z"), Some(1_709_208_000));
        assert_eq!(parse_rfc3339("2026-12-04T12:00:00"), None);
    }

    #[test]
    fn only_linux_and_macos_are_supported() {
        assert!(supported_os("linux"));
        assert!(supported_os("macos"));
        assert!(!supported_os("windows"));
    }

    #[test]
    fn wsl_needs_a_kernel_marker_not_a_variable() {
        // A Microsoft kernel is enough on its own (WSL1 has no vsock).
        assert!(wsl_markers(Some("Linux version 5.15.0-1-microsoft"), false, false));
        assert!(wsl_markers(Some("Linux ... microsoft-standard-WSL2"), false, false));
        // WSL2 also exposes the vsock/interop pair.
        assert!(wsl_markers(Some("Linux version 6.6"), true, true));
        // One marker without the other is not WSL2, and a bare Linux kernel
        // with the variable set (which the caller no longer reads) is not WSL.
        assert!(!wsl_markers(Some("Linux version 6.6"), true, false));
        assert!(!wsl_markers(Some("Linux version 6.6"), false, true));
        assert!(!wsl_markers(Some("Linux version 6.6"), false, false));
        assert!(!wsl_markers(None, false, false));
    }

    #[test]
    fn wsl2_needs_vsock_or_a_custom_kernel() {
        // WSL2 always exposes vsock; it wins over any kernel string.
        assert!(wsl2_markers(Some("Linux 4.4.0-1-Microsoft"), true, false, false));
        assert!(wsl2_markers(Some("Linux version 6.6"), true, false, false));
        // A stock WSL1 kernel is *-Microsoft even with the distro name and
        // interop handler set, so it cannot outvote the kernel marker.
        assert!(!wsl2_markers(Some("Linux 4.4.0-1-Microsoft"), false, true, true));
        // A custom WSL2 kernel has the distro name and interop handler.
        assert!(wsl2_markers(Some("Linux version 6.6"), false, true, true));
        assert!(wsl2_markers(None, false, true, true));
        // One marker without the other is not WSL2.
        assert!(!wsl2_markers(Some("Linux version 6.6"), false, true, false));
        assert!(!wsl2_markers(Some("Linux version 6.6"), false, false, true));
        assert!(!wsl2_markers(Some("Linux version 6.6"), false, false, false));
    }
}
