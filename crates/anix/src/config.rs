use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Config file, relative to the repository root.
pub const CONFIG_RELATIVE: &str = "local/anix.toml";

/// User configuration shared by the CLI and `flake.nix`.
///
/// Keys match `users.nix` so the flake can read the TOML file without an
/// adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    pub anix: String,
    pub amac: String,
    #[serde(default = "default_mac_host")]
    pub mac_host: String,
    #[serde(default = "default_projects_dir")]
    pub projects_dir: String,
    #[serde(default = "default_time_zone")]
    pub time_zone: String,
}

fn default_projects_dir() -> String {
    "src".to_string()
}

fn default_time_zone() -> String {
    "UTC".to_string()
}

fn default_mac_host() -> String {
    "amac".to_string()
}

pub fn current_user() -> String {
    env::var("USER")
        .or_else(|_| env::var("LOGNAME"))
        .unwrap_or_else(|_| "anix".to_string())
}

impl Default for Config {
    fn default() -> Self {
        let user = current_user();
        Self {
            anix: user.clone(),
            amac: user,
            mac_host: default_mac_host(),
            projects_dir: default_projects_dir(),
            time_zone: default_time_zone(),
        }
    }
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        validate_user("anix", &self.anix)?;
        validate_user("amac", &self.amac)?;
        validate_projects_dir(self)?;
        validate_time_zone(&self.time_zone)?;
        Ok(())
    }
}

fn validate_user(key: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("{key} must not be empty");
    }
    if key == "anix" && value == "rex" {
        bail!("anix cannot be rex; the Rex service reserves the rex account and group");
    }
    if value.starts_with('-') || value == "." || value == ".." {
        bail!("{key} is not a login name: {value:?}");
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        bail!("{key} must use only letters, digits, dot, underscore and dash: {value:?}");
    }
    Ok(())
}

/// The Linux login `provision::sanitize_user` produces and the first switch can
/// use: `[a-z_][a-z0-9_-]*`, never `root` and never empty. `validate` is looser
/// (it also allows dots and other names macOS accepts), so a value it takes
/// would otherwise reach an import or a prompt as `root`.
pub(crate) fn validate_login(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("the Linux user must not be empty");
    }
    if name == "root" {
        bail!("the Linux user must not be root; use your own login");
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first == '_' => {}
        _ => bail!("the Linux user must start with a lowercase letter or underscore: {name:?}"),
    }
    if !chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-') {
        bail!("the Linux user must use only letters, digits, underscore and dash: {name:?}");
    }
    Ok(())
}


/// Mirror the checks `flake.nix` applies to `projectsDir`.
pub fn validate_projects_dir(config: &Config) -> Result<()> {
    let value = config.projects_dir.as_str();

    if value.is_empty() {
        bail!("projectsDir must not be empty");
    }
    if value == "/" {
        bail!("projectsDir must not be /");
    }
    if value.contains("//") {
        bail!("projectsDir must not contain empty segments: {value}");
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    {
        bail!(
            "projectsDir must use only letters, digits, dot, underscore, dash and slash: {value}"
        );
    }

    let anix_home = format!("/home/{}", config.anix);
    let amac_home = format!("/Users/{}", config.amac);
    let home = env::var("HOME").unwrap_or_default();
    let mut roots = vec![anix_home.as_str(), amac_home.as_str()];
    if !home.is_empty() {
        roots.push(home.as_str());
    }

    if roots.iter().any(|root| value == *root) {
        bail!(
            "projectsDir must not be a home directory ({}): {value}",
            roots.join(" or ")
        );
    }

    // The home root's own segment (`home`, `Users`) is not held to the
    // relative rules; check what sits inside the root instead.
    let inside = roots
        .iter()
        .find_map(|root| value.strip_prefix(&format!("{root}/")))
        .unwrap_or(value);

    let segments: Vec<&str> = inside.split('/').filter(|s| !s.is_empty()).collect();
    if segments.iter().any(|s| s.starts_with('.')) {
        bail!("projectsDir must not contain a hidden segment: {value}");
    }

    const BLOCKED: &[&str] = &[
        "applications",
        "desktop",
        "documents",
        "downloads",
        "library",
        "movies",
        "music",
        "pictures",
        "public",
        "system",
        "users",
    ];
    if let Some(segment) = segments
        .iter()
        .find(|s| BLOCKED.contains(&s.to_ascii_lowercase().as_str()))
    {
        bail!("projectsDir must not use a protected directory name: {value} (at {segment})");
    }

    if value.starts_with('/') {
        let under_home = roots
            .iter()
            .any(|root| value.strip_prefix(&format!("{root}/")).is_some());
        let under_mnt = value.starts_with("/mnt/") && {
            let drive = value[5..].split('/').next().unwrap_or("");
            // A drive root (`/mnt/c`, `/mnt/c/`) is not a project root; the
            // Windows mount must name a directory under the drive.
            let after_drive = value
                .get(6..)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(|rest| !rest.is_empty());
            drive.len() == 1
                && drive.chars().all(|c| c.is_ascii_alphabetic())
                && !matches!(drive.to_ascii_lowercase().as_str(), "wsl" | "wslg")
                && after_drive
        };
        if !under_home && !under_mnt {
            bail!("projectsDir must be under {anix_home} or {amac_home} or /mnt/<name>: {value}");
        }
    }

    Ok(())
}

/// A time zone is `UTC` or `/`-separated IANA segments. It reaches
/// `time.timeZone` unchanged, so anything that is not a plain zone name (a
/// space, a shell metacharacter) is rejected here.
pub fn validate_time_zone(value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("timeZone must not be empty");
    }
    if value.trim() != value {
        bail!("timeZone must not start or end with space: {value:?}");
    }

    let segments: Vec<&str> = value.split('/').collect();
    if segments.len() > 3 {
        bail!("timeZone must be UTC or Area/City or Area/Sub/Zone: {value}");
    }
    for segment in segments {
        if segment.is_empty() {
            bail!("timeZone must not contain empty segments: {value}");
        }
        if !segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
        {
            bail!("timeZone must use only letters, digits, underscore, plus and dash: {value}");
        }
    }
    Ok(())
}

/// The zones the interactive list offers after the detected one.
pub const COMMON_TIME_ZONES: &[&str] = &[
    "UTC",
    "America/New_York",
    "America/Chicago",
    "America/Denver",
    "America/Los_Angeles",
    "America/Sao_Paulo",
    "Europe/London",
    "Europe/Paris",
    "Europe/Berlin",
    "Europe/Madrid",
    "Europe/Warsaw",
    "Europe/Moscow",
    "Africa/Cairo",
    "Africa/Lagos",
    "Asia/Dubai",
    "Asia/Kolkata",
    "Asia/Shanghai",
    "Asia/Tokyo",
    "Asia/Seoul",
    "Australia/Sydney",
];

/// Windows zone IDs and their IANA equivalents. `Get-TimeZone` names the zone
/// Windows was set up with, which WSL does not always copy to Linux.
pub const WINDOWS_TIME_ZONES: &[(&str, &str)] = &[
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Mountain Standard Time", "America/Denver"),
    ("Central Standard Time", "America/Chicago"),
    ("Eastern Standard Time", "America/New_York"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("South America Standard Time", "America/Sao_Paulo"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Argentina Standard Time", "America/Argentina/Buenos_Aires"),
    ("GMT Standard Time", "Europe/London"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("Romance Standard Time", "Europe/Paris"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("FLE Standard Time", "Europe/Kyiv"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("India Standard Time", "Asia/Kolkata"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
];

/// Map a Windows zone ID to IANA, case-insensitively. Pure, for tests.
pub fn windows_zone_to_iana(id: &str) -> Option<&'static str> {
    let key = id.trim();
    WINDOWS_TIME_ZONES
        .iter()
        .find(|(windows, _)| windows.eq_ignore_ascii_case(key))
        .map(|(_, iana)| *iana)
}

/// Find the zone at the end of a `/etc/localtime` symlink target.
fn zone_from_localtime(target: &str) -> Option<String> {
    let zone = target.split("zoneinfo/").nth(1)?.trim_start_matches('/');
    if zone.is_empty() || zone.starts_with("posix/") || zone.starts_with("right/") {
        return None;
    }
    validate_time_zone(zone).ok()?;
    Some(zone.to_string())
}

/// `timedatectl show -p Timezone --value` prints one zone per line.
fn parse_timedatectl(output: &str) -> Option<String> {
    let zone = output.trim();
    if zone.is_empty() {
        return None;
    }
    validate_time_zone(zone).ok()?;
    Some(zone.to_string())
}

/// A UTC value from Linux does not settle a WSL host: Windows may hold the
/// real zone. Prefer any usable non-UTC Linux zone, then the Windows zone.
fn resolve_detection(
    linux: Option<&str>,
    windows: Option<(&str, Option<&str>)>,
) -> Detection {
    let usable = |zone: &&str| validate_time_zone(zone).is_ok();
    let linux = linux
        .filter(usable)
        .filter(|zone| !is_utc_alias(zone));
    let mapped = windows
        .and_then(|(_, mapped)| mapped)
        .filter(usable);
    let zone = match (linux, mapped) {
        (Some(linux), _) => linux.to_string(),
        (None, Some(windows)) => windows.to_string(),
        (None, None) => "UTC".to_string(),
    };
    // Only a Windows ID that fell through to the fallback is worth reporting:
    // a real Linux zone settles the question, and a mapped ID speaks for
    // itself.
    let unmapped_windows = match (linux, windows) {
        (None, Some((raw, None))) => Some(raw.to_string()),
        _ => None,
    };
    Detection {
        zone,
        unmapped_windows,
    }
}

/// The mapped form used by the older pure tests.
#[cfg(test)]
fn resolve_time_zone(linux: Option<&str>, windows: Option<&str>) -> String {
    resolve_detection(linux, windows.map(|zone| (zone, Some(zone)))).zone
}

fn is_utc_alias(zone: &str) -> bool {
    matches!(
        zone,
        "UTC"
            | "GMT"
            | "Etc/UTC"
            | "Etc/GMT"
            | "Etc/GMT+0"
            | "Etc/GMT-0"
            | "Universal"
            | "Etc/Universal"
            | "Zulu"
            | "Etc/Zulu"
            | "Etc/UCT"
            | "UCT"
            | "Etc/GMT0"
            | "GMT0"
            | "Greenwich"
            | "Etc/Greenwich"
    )
}

/// The zone detection chose, plus the raw Windows ID when it did not map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub zone: String,
    pub unmapped_windows: Option<String>,
}

/// The zone this machine is in. Reads the clock configuration only; never the
/// network. An unreadable host falls back to UTC.
#[allow(dead_code)] // kept as the string wrapper for callers and tests
pub fn detect_time_zone() -> String {
    detect_time_zone_detailed().zone
}

/// Like `detect_time_zone`, but keeps a Windows ID the table does not know so
/// the installer can warn instead of silently using UTC.
pub fn detect_time_zone_detailed() -> Detection {
    let windows = detect_windows_zone();
    let linux = detect_linux_zone();
    resolve_detection(
        linux.as_deref(),
        windows
            .as_ref()
            .map(|windows| (windows.raw.as_str(), windows.mapped.as_deref())),
    )
}

fn detect_linux_zone() -> Option<String> {
    if let Ok(target) = fs::read_link("/etc/localtime") {
        if let Some(zone) = zone_from_localtime(&target.to_string_lossy()) {
            return Some(zone);
        }
    }
    let output = crate::proc::run(
        "timedatectl",
        &["show", "-p", "Timezone", "--value"],
        crate::proc::Mode::Capture,
    )
    .ok()?;
    output.success().then_some(())?;
    parse_timedatectl(&output.stdout)
}

/// A Windows ID and the IANA zone it maps to, if any.
struct WindowsZone {
    raw: String,
    mapped: Option<String>,
}

/// WSL keeps its own clock; Windows names the zone the user actually chose.
fn detect_windows_zone() -> Option<WindowsZone> {
    if !crate::probe::is_wsl() {
        return None;
    }
    let powershell = crate::interop::powershell()?;
    let output = crate::proc::run(
        &powershell,
        &["-NoProfile", "-Command", "(Get-TimeZone).Id"],
        crate::proc::Mode::Capture,
    )
    .ok()?;
    if !output.success() {
        return None;
    }
    let raw = output.stdout.trim().to_string();
    if raw.is_empty() {
        return None;
    }
    let mapped = windows_zone_to_iana(raw.as_str()).map(str::to_string);
    Some(WindowsZone { raw, mapped })
}

/// A loaded configuration plus where it came from.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub config: Config,
    pub path: Option<PathBuf>,
    pub root: Option<PathBuf>,
    /// Set when the file exists but could not be read or parsed.
    pub error: Option<String>,
    /// Set when the file itself names `timeZone`, so a rerun keeps it.
    pub time_zone_set: bool,
}

/// A checkout holds the flake and one repository marker: the CLI crate in the
/// current monorepo, or the host inventory in a config repository. The second
/// marker is transitional until the repository split migration completes. A
/// copied tree, a foreign flake, or a directory that does not exist is not a
/// checkout.
pub fn is_checkout(path: &Path) -> bool {
    path.join("flake.nix").is_file()
        && (path.join("crates/anix").is_dir() || path.join("hosts/inventory.toml").is_file())
}

/// `ANIX_ROOT` is trusted only when it names a checkout: a stale or mistyped
/// value must not send later commands at a directory that holds no anix.
fn checked_root(root: Option<PathBuf>) -> Option<PathBuf> {
    root.filter(|path| is_checkout(path))
}

/// Walk up from `start` to the anix checkout, ignoring `ANIX_ROOT`. A flake
/// this project does not own is skipped.
pub fn find_root_above(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(current) = dir {
        if is_checkout(current) {
            return Some(current.to_path_buf());
        }
        dir = current.parent();
    }
    None
}

/// Walk up from `start` to the anix checkout. An `ANIX_ROOT` that is not a
/// checkout is no root at all.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    if let Some(root) = env::var_os("ANIX_ROOT") {
        return checked_root(Some(PathBuf::from(root)));
    }
    find_root_above(start)
}

/// The checkout to read: the flake above `start`, else the managed checkout
/// (`$HOME/.config/anix-config`, or ANIX_CONFIG_DIR when set).
///
/// `anix install` and `anix doctor` both resolve this way, so a run from `$HOME`
/// finds the same config as the install that wrote it.
pub fn checkout_root(start: &Path) -> Option<PathBuf> {
    if let Some(root) = find_root(start) {
        return Some(root);
    }
    let target = crate::checkout::managed_target()?;
    is_checkout(&target).then_some(target)
}

/// Load the config. A broken file is reported in `error`, never fatal, so
/// `anix doctor` can explain it.
pub fn load() -> Loaded {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match checkout_root(&cwd) {
        Some(root) => load_from(&root),
        None => load_from(&cwd),
    }
}

pub fn load_from(start: &Path) -> Loaded {
    let root = find_root(start);
    let path = match env::var_os("ANIX_CONFIG") {
        Some(explicit) => Some(PathBuf::from(explicit)),
        None => root.as_ref().map(|r| r.join(CONFIG_RELATIVE)),
    };

    let Some(path) = path.filter(|p| p.exists()) else {
        return Loaded {
            config: Config::default(),
            path: None,
            root,
            error: None,
            time_zone_set: false,
        };
    };

    match read(&path) {
        Ok((config, time_zone_set)) => Loaded {
            config,
            path: Some(path),
            root,
            error: None,
            time_zone_set,
        },
        Err(err) => Loaded {
            config: Config::default(),
            path: Some(path),
            root,
            error: Some(format!("{err:#}")),
            time_zone_set: false,
        },
    }
}

fn read(path: &Path) -> Result<(Config, bool)> {
    let text =
        fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    let config: Config =
        toml::from_str(&text).with_context(|| format!("could not parse {}", path.display()))?;
    config.validate()?;
    let time_zone_set = toml::from_str::<toml::Value>(&text)
        .map(|value| value.get("timeZone").is_some())
        .unwrap_or(false);
    Ok((config, time_zone_set))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(anix: &str, amac: &str, projects: &str) -> Config {
        Config {
            anix: anix.to_string(),
            amac: amac.to_string(),
            mac_host: "amac".to_string(),
            projects_dir: projects.to_string(),
            time_zone: "UTC".to_string(),
        }
    }

    #[test]
    fn reads_the_shared_shape() {
        let parsed: Config =
            toml::from_str("anix = \"winona\"\namac = \"winona\"\nprojectsDir = \"src\"\n")
                .unwrap();
        assert_eq!(parsed, config("winona", "winona", "src"));
        parsed.validate().unwrap();
    }

    #[test]
    fn projects_dir_defaults_to_src() {
        let parsed: Config = toml::from_str("anix = \"a\"\namac = \"b\"\n").unwrap();
        assert_eq!(parsed.projects_dir, "src");
    }

    #[test]
    fn time_zone_defaults_to_utc() {
        let parsed: Config = toml::from_str("anix = \"a\"\namac = \"b\"\n").unwrap();
        assert_eq!(parsed.time_zone, "UTC");
    }

    #[test]
    fn an_old_file_roundtrips_without_a_time_zone() {
        let old = "anix = \"winona\"\namac = \"winona\"\nmacHost = \"amac\"\nprojectsDir = \"src\"\n";
        let parsed: Config = toml::from_str(old).unwrap();
        parsed.validate().unwrap();
        assert_eq!(parsed.time_zone, "UTC");

        let written = toml::to_string(&parsed).unwrap();
        assert!(written.contains("timeZone = \"UTC\""), "{written}");
        let reread: Config = toml::from_str(&written).unwrap();
        assert_eq!(reread, parsed);
        reread.validate().unwrap();
    }

    #[test]
    fn a_login_matches_the_provision_sanitizer() {
        for name in ["winona", "_svc", "jane-doe", "u123"] {
            assert!(validate_login(name).is_ok(), "{name}");
        }
        for name in ["", "root", "Winona", "jane.doe", "1winona", "-x", "a b"] {
            assert!(validate_login(name).is_err(), "{name}");
        }
        assert!(validate_login("root").unwrap_err().to_string().contains("root"));
        assert!(validate_login("").unwrap_err().to_string().contains("empty"));
    }

    #[test]
    fn accepts_iana_time_zones() {
        for value in ["UTC", "GMT", "America/Chicago", "Asia/Kolkata", "America/Argentina/Buenos_Aires", "Etc/GMT+5"] {
            assert!(
                validate_time_zone(value).is_ok(),
                "{value:?} should be accepted"
            );
        }
    }

    #[test]
    fn rejects_bad_time_zones() {
        for value in [
            "",
            " UTC",
            "UTC ",
            "/",
            "America//Chicago",
            "/Chicago",
            "America/",
            "America/New York",
            "America/$(id)",
            "America/Chi;cago",
            "America/Chi:cago",
            "A/B/C/D",
        ] {
            assert!(
                validate_time_zone(value).is_err(),
                "{value:?} should be rejected"
            );
        }
    }

    #[test]
    fn maps_windows_zone_ids() {
        assert_eq!(
            windows_zone_to_iana("Central Standard Time"),
            Some("America/Chicago")
        );
        assert_eq!(
            windows_zone_to_iana(" eastern standard time "),
            Some("America/New_York")
        );
        assert_eq!(
            windows_zone_to_iana("GMT Standard Time"),
            Some("Europe/London")
        );
        assert_eq!(
            windows_zone_to_iana("AUS Eastern Standard Time"),
            Some("Australia/Sydney")
        );
        assert_eq!(windows_zone_to_iana("Not A Zone"), None);
        assert_eq!(windows_zone_to_iana(""), None);
    }

    #[test]
    fn reads_a_zone_from_a_localtime_symlink() {
        assert_eq!(
            zone_from_localtime("/usr/share/zoneinfo/America/Chicago"),
            Some("America/Chicago".to_string())
        );
        assert_eq!(
            zone_from_localtime("/usr/share/zoneinfo/Europe/Paris"),
            Some("Europe/Paris".to_string())
        );
        assert_eq!(zone_from_localtime("/usr/share/zoneinfo/posix/UTC"), None);
        assert_eq!(zone_from_localtime("/usr/share/zoneinfo/right/UTC"), None);
        assert_eq!(zone_from_localtime("/etc/localtime"), None);
        assert_eq!(zone_from_localtime("/usr/share/zoneinfo/"), None);
    }

    #[test]
    fn reads_timedatectl_output() {
        assert_eq!(
            parse_timedatectl("America/Denver\n"),
            Some("America/Denver".to_string())
        );
        assert_eq!(parse_timedatectl("UTC"), Some("UTC".to_string()));
        assert_eq!(parse_timedatectl(""), None);
        assert_eq!(parse_timedatectl("not a zone\n"), None);
    }

    #[test]
    fn prefers_a_real_zone_over_utc() {
        // Linux UTC on WSL is not a decision; the Windows zone is.
        assert_eq!(
            resolve_time_zone(Some("Etc/UTC"), Some("America/Chicago")),
            "America/Chicago"
        );
        assert_eq!(
            resolve_time_zone(None, Some("Asia/Tokyo")),
            "Asia/Tokyo"
        );
        // A Linux zone the user set wins over Windows.
        assert_eq!(
            resolve_time_zone(Some("Europe/Paris"), Some("America/Chicago")),
            "Europe/Paris"
        );
        assert_eq!(resolve_time_zone(None, None), "UTC");
        assert_eq!(resolve_time_zone(Some("bogus zone"), None), "UTC");
    }

    #[test]
    fn treats_utc_aliases_as_utc() {
        for zone in [
            "UTC",
            "Etc/UTC",
            "Etc/UCT",
            "UCT",
            "Etc/GMT0",
            "GMT0",
            "Greenwich",
            "Etc/Greenwich",
        ] {
            assert!(is_utc_alias(zone), "{zone:?} should be a UTC alias");
        }
        // A wildcard on Etc/ would hide a real offset.
        assert!(!is_utc_alias("Etc/GMT+5"));
        assert!(!is_utc_alias("America/Chicago"));
    }

    #[test]
    fn reports_only_an_unmapped_windows_zone() {
        let unmapped = resolve_detection(None, Some(("Custom Zone", None)));
        assert_eq!(unmapped.zone, "UTC");
        assert_eq!(unmapped.unmapped_windows.as_deref(), Some("Custom Zone"));

        // A Linux UTC alias is no decision, so the unmapped ID still shows.
        let alias = resolve_detection(Some("Etc/UCT"), Some(("Custom Zone", None)));
        assert_eq!(alias.zone, "UTC");
        assert_eq!(alias.unmapped_windows.as_deref(), Some("Custom Zone"));

        let mapped = resolve_detection(
            None,
            Some(("Central Standard Time", Some("America/Chicago"))),
        );
        assert_eq!(mapped.zone, "America/Chicago");
        assert_eq!(mapped.unmapped_windows, None);

        // A real Linux zone settles it, mapped or not.
        let linux = resolve_detection(Some("Europe/Paris"), Some(("Custom Zone", None)));
        assert_eq!(linux.zone, "Europe/Paris");
        assert_eq!(linux.unmapped_windows, None);

        assert_eq!(resolve_detection(None, None).unmapped_windows, None);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let err = toml::from_str::<Config>("anix = \"a\"\namac = \"b\"\nextra = 1\n").unwrap_err();
        assert!(err.to_string().contains("unknown field"));
    }

    #[test]
    fn defaults_use_the_current_user() {
        let default = Config::default();
        assert!(!default.anix.is_empty());
        assert_eq!(default.projects_dir, "src");
    }

    #[test]
    fn rejects_bad_logins() {
        assert!(validate_user("anix", "").is_err());
        assert!(validate_user("anix", "two words").is_err());
        assert!(validate_user("anix", "-n").is_err());
        assert!(validate_user("anix", "rex").is_err());
        assert!(validate_user("amac", "rex").is_ok());
        assert!(validate_user("anix", "a.b_c-d").is_ok());
    }

    #[test]
    fn rejects_bad_projects_dirs() {
        for value in ["", "/", "a//b", ".hidden", "src/.git", "System/x", "../x"] {
            assert!(
                validate_projects_dir(&config("anix", "amac", value)).is_err(),
                "{value:?} should be rejected"
            );
        }
        for value in ["src", "a/b", "/mnt/c/src"] {
            assert!(
                validate_projects_dir(&config("anix", "amac", value)).is_ok(),
                "{value:?} should be accepted"
            );
        }
    }

    #[test]
    fn accepts_a_tree_home_path() {
        let cfg = config("anix", "amac", "/home/anix/src");
        assert!(validate_projects_dir(&cfg).is_ok());
    }

    #[test]
    fn accepts_a_mac_home_path() {
        let cfg = config("anix", "amac", "/Users/amac/src");
        assert!(validate_projects_dir(&cfg).is_ok());
    }

    #[test]
    fn rejects_a_home_directory() {
        for value in ["/home/anix", "/Users/amac"] {
            let cfg = config("anix", "amac", value);
            assert!(
                validate_projects_dir(&cfg).is_err(),
                "{value:?} should be rejected"
            );
        }
    }

    #[test]
    fn accepts_a_drive_path() {
        let cfg = config("anix", "amac", "/mnt/c/src");
        assert!(validate_projects_dir(&cfg).is_ok());
    }

    #[test]
    fn rejects_a_bare_drive_root() {
        // The flake requires a segment under the single-letter drive: the
        // mount itself is not a place to put projects.
        for value in ["/mnt/c", "/mnt/c/", "/mnt/d"] {
            assert!(
                validate_projects_dir(&config("anix", "amac", value)).is_err(),
                "{value:?} should be rejected"
            );
        }
    }

    #[test]
    fn rejects_the_wsl_mount() {
        let cfg = config("anix", "amac", "/mnt/wsl/src");
        assert!(validate_projects_dir(&cfg).is_err());
    }

    #[test]
    fn accepts_a_relative_path() {
        let cfg = config("anix", "amac", "src");
        assert!(validate_projects_dir(&cfg).is_ok());
    }

    #[test]
    fn missing_file_falls_back_to_defaults() {
        let dir = tempdir();
        let loaded = load_from(&dir);
        assert!(loaded.path.is_none());
        assert_eq!(loaded.config.projects_dir, "src");
    }

    #[test]
    fn reads_a_file_next_to_the_flake() {
        let dir = tempdir();
        fs::write(dir.join("flake.nix"), "").unwrap();
        fs::create_dir_all(dir.join("crates/anix")).unwrap();
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(
            dir.join(CONFIG_RELATIVE),
            "anix = \"winona\"\namac = \"winona\"\n",
        )
        .unwrap();
        let loaded = load_from(&dir);
        assert!(loaded.error.is_none());
        assert_eq!(loaded.config.anix, "winona");
        assert_eq!(loaded.config.projects_dir, "src");
        assert_eq!(loaded.root.as_deref(), Some(dir.as_path()));
    }

    #[test]
    fn an_old_file_is_not_marked_with_a_time_zone() {
        let dir = tempdir();
        fs::write(dir.join("flake.nix"), "").unwrap();
        fs::create_dir_all(dir.join("crates/anix")).unwrap();
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(
            dir.join(CONFIG_RELATIVE),
            "anix = \"winona\"\namac = \"winona\"\nmacHost = \"amac\"\nprojectsDir = \"src\"\n",
        )
        .unwrap();
        let loaded = load_from(&dir);
        assert!(loaded.error.is_none());
        assert_eq!(loaded.config.time_zone, "UTC");
        assert!(!loaded.time_zone_set);
    }

    #[test]
    fn a_written_time_zone_is_marked_set() {
        let dir = tempdir();
        fs::write(dir.join("flake.nix"), "").unwrap();
        fs::create_dir_all(dir.join("crates/anix")).unwrap();
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(
            dir.join(CONFIG_RELATIVE),
            "anix = \"winona\"\namac = \"winona\"\ntimeZone = \"Europe/Paris\"\n",
        )
        .unwrap();
        let loaded = load_from(&dir);
        assert!(loaded.error.is_none());
        assert_eq!(loaded.config.time_zone, "Europe/Paris");
        assert!(loaded.time_zone_set);
    }

    #[test]
    fn a_broken_file_is_reported_not_fatal() {
        let dir = tempdir();
        fs::write(dir.join("flake.nix"), "").unwrap();
        fs::create_dir_all(dir.join("crates/anix")).unwrap();
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(dir.join(CONFIG_RELATIVE), "anix = 3\n").unwrap();
        let loaded = load_from(&dir);
        assert!(loaded.error.is_some());
        assert_eq!(loaded.config.projects_dir, "src");
    }

    #[test]
    fn a_checkout_needs_the_flake_and_one_marker() {
        let dir = tempdir();
        assert!(!is_checkout(&dir));
        fs::write(dir.join("flake.nix"), "").unwrap();
        // A foreign flake has the file but no repository marker.
        assert!(!is_checkout(&dir));
        fs::create_dir_all(dir.join("crates/anix")).unwrap();
        assert!(is_checkout(&dir));
        // A config repository marks itself with the host inventory instead;
        // this is transitional until the repository split migration.
        let config = tempdir();
        fs::write(config.join("flake.nix"), "").unwrap();
        fs::create_dir_all(config.join("hosts")).unwrap();
        fs::write(config.join("hosts/inventory.toml"), "").unwrap();
        assert!(is_checkout(&config));
        // A path that does not exist is not a checkout either.
        assert!(!is_checkout(&dir.join("missing")));
    }

    #[test]
    fn a_foreign_flake_above_the_cwd_is_not_a_root() {
        let dir = tempdir();
        fs::write(dir.join("flake.nix"), "").unwrap();
        assert_eq!(find_root_above(&dir), None);
        fs::create_dir_all(dir.join("crates/anix")).unwrap();
        assert_eq!(find_root_above(&dir), Some(dir.clone()));
    }

    #[test]
    fn an_unchecked_root_is_dropped() {
        let dir = tempdir();
        assert_eq!(checked_root(Some(dir.clone())), None);
        fs::write(dir.join("flake.nix"), "").unwrap();
        fs::create_dir_all(dir.join("crates/anix")).unwrap();
        assert_eq!(checked_root(Some(dir.clone())), Some(dir));
        assert_eq!(checked_root(None), None);
    }

    #[test]
    fn the_checkout_root_honors_anix_config_dir() {
        // `anix mac` and `anix rebuild` resolve their checkout through
        // checkout_root, so --config-dir (ANIX_CONFIG_DIR) must reach them.
        let config = tempdir();
        fs::write(config.join("flake.nix"), "").unwrap();
        fs::create_dir_all(config.join("hosts")).unwrap();
        fs::write(config.join("hosts/inventory.toml"), "").unwrap();
        let elsewhere = tempdir();
        let previous = env::var_os("ANIX_CONFIG_DIR");
        env::set_var("ANIX_CONFIG_DIR", &config);
        let root = checkout_root(&elsewhere);
        match previous {
            Some(value) => env::set_var("ANIX_CONFIG_DIR", value),
            None => env::remove_var("ANIX_CONFIG_DIR"),
        }
        assert_eq!(root, Some(config));
    }

    fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("anix-cli-test-{}-{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}
