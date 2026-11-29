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
}

fn default_projects_dir() -> String {
    "src".to_string()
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
        }
    }
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        validate_user("anix", &self.anix)?;
        validate_user("amac", &self.amac)?;
        validate_projects_dir(&self.projects_dir)?;
        Ok(())
    }
}

fn validate_user(key: &str, value: &str) -> Result<()> {
    if value.is_empty() {
        bail!("{key} must not be empty");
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

/// Mirror the checks `flake.nix` applies to `projectsDir`.
pub fn validate_projects_dir(value: &str) -> Result<()> {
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

    let segments: Vec<&str> = value.split('/').filter(|s| !s.is_empty()).collect();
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
        let home = env::var("HOME").unwrap_or_default();
        let under_home =
            !home.is_empty() && (value == home || value.starts_with(&format!("{home}/")));
        let under_mnt = value.starts_with("/mnt/") && {
            let drive = value[5..].split('/').next().unwrap_or("");
            drive.len() == 1
                && drive.chars().all(|c| c.is_ascii_alphabetic())
                && !matches!(drive.to_ascii_lowercase().as_str(), "wsl" | "wslg")
        };
        if !under_home && !under_mnt {
            bail!("projectsDir must be under {home} or /mnt/<name>: {value}");
        }
    }

    Ok(())
}

/// A loaded configuration plus where it came from.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub config: Config,
    pub path: Option<PathBuf>,
    pub root: Option<PathBuf>,
    /// Set when the file exists but could not be read or parsed.
    pub error: Option<String>,
}

/// Walk up from `start` to the checkout that holds `flake.nix`.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    if let Some(root) = env::var_os("ANIX_ROOT") {
        return Some(PathBuf::from(root));
    }
    let mut dir = Some(start);
    while let Some(current) = dir {
        if current.join("flake.nix").is_file() {
            return Some(current.to_path_buf());
        }
        dir = current.parent();
    }
    None
}

/// Load the config. A broken file is reported in `error`, never fatal, so
/// `anix doctor` can explain it.
pub fn load() -> Loaded {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_from(&cwd)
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
        };
    };

    match read(&path) {
        Ok(config) => Loaded {
            config,
            path: Some(path),
            root,
            error: None,
        },
        Err(err) => Loaded {
            config: Config::default(),
            path: Some(path),
            root,
            error: Some(format!("{err:#}")),
        },
    }
}

fn read(path: &Path) -> Result<Config> {
    let text =
        fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    let config: Config =
        toml::from_str(&text).with_context(|| format!("could not parse {}", path.display()))?;
    config.validate()?;
    Ok(config)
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
        assert!(validate_user("anix", "a.b_c-d").is_ok());
    }

    #[test]
    fn rejects_bad_projects_dirs() {
        for value in ["", "/", "a//b", ".hidden", "src/.git", "System/x", "../x"] {
            assert!(
                validate_projects_dir(value).is_err(),
                "{value:?} should be rejected"
            );
        }
        for value in ["src", "a/b", "/mnt/c/src"] {
            assert!(
                validate_projects_dir(value).is_ok(),
                "{value:?} should be accepted"
            );
        }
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
    fn a_broken_file_is_reported_not_fatal() {
        let dir = tempdir();
        fs::write(dir.join("flake.nix"), "").unwrap();
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(dir.join(CONFIG_RELATIVE), "anix = 3\n").unwrap();
        let loaded = load_from(&dir);
        assert!(loaded.error.is_some());
        assert_eq!(loaded.config.projects_dir, "src");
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
