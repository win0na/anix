//! `anix ios`: device and app management, plus the config repository
//! commands. Phase 0 has no device transport, so the device commands report
//! that they need the anix iOS app instead of pretending to work.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{json, Value};

use crate::json::{self, Failure};
use crate::ui::Ui;

/// The committed host manifest, relative to the config repository.
pub const INVENTORY_REL: &str = "hosts/inventory.toml";

#[derive(Debug, Args)]
pub struct IosArgs {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Pair this device with the anix iOS app.
    Pair(PairArgs),
    /// Install the device identity on a host.
    Provision(ProvisionArgs),
    /// Bootstrap a device from an image.
    Bootstrap(BootstrapArgs),
    /// Inspect, validate, or sync the config repository.
    Config(ConfigArgs),
    /// Report the device and app status.
    Status(StatusArgs),
}

#[derive(Debug, Args)]
pub struct PairArgs {
    /// Host name, such as aphone.
    #[arg(long, value_name = "NAME")]
    pub host: Option<String>,

    /// Pairing code shown by the app.
    #[arg(long, value_name = "VALUE")]
    pub code: Option<String>,
}

#[derive(Debug, Args)]
pub struct ProvisionArgs {
    /// Host name, such as aphone.
    #[arg(long, value_name = "NAME")]
    pub host: Option<String>,

    /// Where the device identity comes from.
    #[arg(long, value_enum)]
    pub method: Option<Method>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Method {
    /// GitHub device flow.
    Github,
    /// The local app.
    Local,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Method::Github => "github",
            Method::Local => "local",
        }
    }
}

#[derive(Debug, Args)]
pub struct BootstrapArgs {
    /// Host name, such as aphone.
    #[arg(long, value_name = "NAME")]
    pub host: Option<String>,

    /// Local image to install.
    #[arg(long, value_name = "PATH")]
    pub image: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub command: ConfigCommand,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Show the resolved config repository and inventory.
    Show(ShowArgs),
    /// Validate the host inventory.
    Validate(ValidateArgs),
    /// Sync the config repository to the app.
    Sync(SyncArgs),
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Config repository. Defaults to the anix checkout.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ValidateArgs {
    /// Host name to resolve in the inventory.
    #[arg(long, value_name = "NAME")]
    pub host: Option<String>,
}

#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Config repository. Defaults to the anix checkout.
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,

    /// Host name, such as aphone.
    #[arg(long, value_name = "NAME")]
    pub host: Option<String>,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Host name, such as aphone.
    #[arg(long, value_name = "NAME")]
    pub host: Option<String>,
}

pub fn run(ui: &Ui, args: IosArgs) -> anyhow::Result<u8> {
    let (command, result) = match args.command {
        Command::Pair(options) => (
            "ios pair",
            device(
                ui,
                "pair",
                options.host.as_deref(),
                json!({"code": options.code.is_some()}),
            ),
        ),
        Command::Provision(options) => (
            "ios provision",
            device(
                ui,
                "provision",
                options.host.as_deref(),
                json!({"method": options.method.map(Method::name)}),
            ),
        ),
        Command::Bootstrap(options) => (
            "ios bootstrap",
            device(
                ui,
                "bootstrap",
                options.host.as_deref(),
                json!({"image": options.image.as_ref().map(|path| path.display().to_string())}),
            ),
        ),
        Command::Status(options) => {
            ("ios status", device(ui, "status", options.host.as_deref(), json!({})))
        }
        Command::Config(options) => match options.command {
            ConfigCommand::Show(options) => ("ios config show", config_show(ui, &options)),
            ConfigCommand::Validate(options) => {
                ("ios config validate", config_validate(ui, &options))
            }
            ConfigCommand::Sync(options) => ("ios config sync", config_sync(ui, &options)),
        },
    };
    Ok(json::finish(ui, command, result))
}

/// The inventory host-name shape: `a` followed by a lowercase letter or digit,
/// then optional lowercase letters, digits, and inner hyphens. At most 32
/// characters and no trailing hyphen.
pub fn validate_host_name(name: &str) -> Result<(), String> {
    let bytes = name.as_bytes();
    if bytes.len() > 32 {
        return Err(format!("the host name is longer than 32 characters: {name}"));
    }
    let valid = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let shape = bytes.len() >= 2
        && bytes[0] == b'a'
        && valid(bytes[1])
        && valid(bytes[bytes.len() - 1])
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|byte| valid(*byte) || *byte == b'-');
    if shape {
        Ok(())
    } else {
        Err(format!(
            "the host name must match ^a[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$: {name}"
        ))
    }
}

/// `--host` wins, then `ANIX_HOST`. Without either the command names the local
/// device, so nothing is resolved here.
fn resolve_host(explicit: Option<&str>, environment: Option<&str>) -> Result<Option<String>, Failure> {
    let value = explicit
        .map(str::to_string)
        .or_else(|| environment.filter(|value| !value.is_empty()).map(str::to_string));
    match value {
        Some(name) => {
            validate_host_name(&name).map_err(Failure::usage)?;
            Ok(Some(name))
        }
        None => Ok(None),
    }
}

fn host_argument(host: Option<&str>) -> Result<Option<String>, Failure> {
    let environment = env::var("ANIX_HOST").ok();
    resolve_host(host, environment.as_deref())
}

fn target(host: &Option<String>) -> &str {
    host.as_deref().unwrap_or("the local device")
}

/// A device operation: the arguments are checked, the plan is shown for a dry
/// run, and the missing app is reported. There is no device transport in
/// Phase 0, so this never fakes success.
fn device(ui: &Ui, action: &str, host: Option<&str>, extra: Value) -> Result<Value, Failure> {
    let host = host_argument(host)?;
    if ui.dry_run {
        ui.would(&format!("{action} {}", target(&host)));
    }
    let mut data = json!({"action": action, "host": host});
    if let Some(fields) = extra.as_object() {
        for (key, value) in fields {
            data[key] = value.clone();
        }
    }
    Err(Failure::unavailable("requires the anix iOS app").with_data(data))
}

/// The config repository: `--repo`, else the anix checkout, else the working
/// directory.
fn config_repo(explicit: Option<&Path>) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_path_buf();
    }
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    crate::config::checkout_root(&cwd).unwrap_or(cwd)
}

fn config_show(ui: &Ui, options: &ShowArgs) -> Result<Value, Failure> {
    let repo = config_repo(options.repo.as_deref());
    let inventory = repo.join(INVENTORY_REL);
    let exists = inventory.is_file();
    if !ui.json {
        ui.key_values(&[
            ("repo", repo.display().to_string()),
            (
                "inventory",
                if exists {
                    inventory.display().to_string()
                } else {
                    format!("{INVENTORY_REL} is missing")
                },
            ),
        ]);
    }
    Ok(json!({
        "repo": repo.display().to_string(),
        "inventory": {
            "path": inventory.display().to_string(),
            "exists": exists,
        },
    }))
}

fn config_validate(ui: &Ui, options: &ValidateArgs) -> Result<Value, Failure> {
    let host = host_argument(options.host.as_deref())?;
    let repo = config_repo(None);
    validate_at(ui, &repo, host.as_deref())
}

fn validate_at(ui: &Ui, repo: &Path, host: Option<&str>) -> Result<Value, Failure> {
    let inventory = repo.join(INVENTORY_REL);
    if !inventory.is_file() {
        if let Some(host) = host {
            return Err(Failure::usage(format!(
                "cannot resolve host {host}: {INVENTORY_REL} is missing"
            )));
        }
        if !ui.json {
            ui.key_values(&[("inventory", format!("{INVENTORY_REL} is missing"))]);
        }
        return Ok(json!({
            "repo": repo.display().to_string(),
            "inventory": Value::Null,
            "hosts": [],
        }));
    }

    let text = fs::read_to_string(&inventory).map_err(|error| {
        Failure::usage(format!("could not read {}: {error}", inventory.display()))
    })?;
    let document: toml::Value = toml::from_str(&text).map_err(|error| {
        Failure::usage(format!("{INVENTORY_REL} is not valid TOML: {error}"))
    })?;
    let hosts = host_names(&document);
    if let Some(host) = host {
        if !hosts.iter().any(|name| name == host) {
            return Err(Failure::usage(format!(
                "unknown host {host}; valid hosts: {}",
                listed(&hosts)
            )));
        }
    }
    if !ui.json {
        ui.key_values(&[
            ("inventory", inventory.display().to_string()),
            ("hosts", listed(&hosts)),
        ]);
        ui.summary("inventory is valid TOML");
    }
    Ok(json!({
        "repo": repo.display().to_string(),
        "inventory": inventory.display().to_string(),
        "hosts": hosts,
    }))
}

/// The `name` of each `[[hosts]]` entry. A document without a hosts array has
/// no hosts, which is not a schema error in Phase 0.
fn host_names(document: &toml::Value) -> Vec<String> {
    document
        .get("hosts")
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("name").and_then(toml::Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn listed(hosts: &[String]) -> String {
    if hosts.is_empty() {
        "none".to_string()
    } else {
        hosts.join(", ")
    }
}

fn config_sync(ui: &Ui, options: &SyncArgs) -> Result<Value, Failure> {
    let host = host_argument(options.host.as_deref())?;
    let repo = config_repo(options.repo.as_deref());
    if ui.dry_run {
        ui.would(&format!(
            "sync {} to {}",
            repo.display(),
            target(&host)
        ));
    }
    Err(Failure::unavailable("requires the anix iOS app").with_data(json!({
        "repo": repo.display().to_string(),
        "host": host,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    fn parse(argv: &[&str]) -> crate::cli::Cli {
        crate::cli::Cli::try_parse_from(argv).expect("the arguments parse")
    }

    fn ios(argv: &[&str]) -> Command {
        let cli = parse(argv);
        let crate::cli::Command::Ios(args) = cli.command else {
            panic!("not anix ios");
        };
        args.command
    }

    fn fixture(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "anix-ios-{}-{id}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn plain() -> Ui {
        Ui::new(false, true)
    }

    #[test]
    fn parses_the_device_commands() {
        let Command::Pair(options) =
            ios(&["anix", "ios", "pair", "--host", "aphone", "--code", "1234"])
        else {
            panic!("not ios pair");
        };
        assert_eq!(options.host.as_deref(), Some("aphone"));
        assert_eq!(options.code.as_deref(), Some("1234"));

        let Command::Provision(options) =
            ios(&["anix", "ios", "provision", "--method", "local"])
        else {
            panic!("not ios provision");
        };
        assert_eq!(options.method, Some(Method::Local));

        let Command::Bootstrap(options) =
            ios(&["anix", "ios", "bootstrap", "--image", "/tmp/rootfs.img"])
        else {
            panic!("not ios bootstrap");
        };
        assert_eq!(options.image.as_deref(), Some(Path::new("/tmp/rootfs.img")));

        let Command::Status(options) = ios(&["anix", "ios", "status"]) else {
            panic!("not ios status");
        };
        assert_eq!(options.host, None);
    }

    #[test]
    fn parses_the_config_commands() {
        let Command::Config(options) =
            ios(&["anix", "ios", "config", "show", "--repo", "/tmp/repo"])
        else {
            panic!("not ios config");
        };
        let ConfigCommand::Show(options) = options.command else {
            panic!("not ios config show");
        };
        assert_eq!(options.repo.as_deref(), Some(Path::new("/tmp/repo")));

        let Command::Config(options) =
            ios(&["anix", "ios", "config", "validate", "--host", "aphone"])
        else {
            panic!("not ios config");
        };
        let ConfigCommand::Validate(options) = options.command else {
            panic!("not ios config validate");
        };
        assert_eq!(options.host.as_deref(), Some("aphone"));

        let Command::Config(options) = ios(&[
            "anix",
            "ios",
            "config",
            "sync",
            "--repo",
            "/tmp/repo",
            "--host",
            "aphone",
        ]) else {
            panic!("not ios config");
        };
        let ConfigCommand::Sync(options) = options.command else {
            panic!("not ios config sync");
        };
        assert_eq!(options.repo.as_deref(), Some(Path::new("/tmp/repo")));
        assert_eq!(options.host.as_deref(), Some("aphone"));
    }

    #[test]
    fn the_old_simulator_subcommands_are_gone() {
        for old in [
            "doctor", "devices", "boot", "build", "test", "run", "shot", "stop",
        ] {
            assert!(
                crate::cli::Cli::try_parse_from(["anix", "ios", old]).is_err(),
                "anix ios {old} still parses"
            );
        }
        // The old global --project selector went with them.
        assert!(
            crate::cli::Cli::try_parse_from(["anix", "ios", "--project", "app", "status"])
                .is_err()
        );
    }

    #[test]
    fn host_names_follow_the_inventory_shape() {
        for name in [
            "aa",
            "a1",
            "aphone",
            "apad",
            "a0phone",
            "am-pad",
            // The shape allows anix; the inventory schema reserves it later.
            "anix",
            &format!("a{}", "x".repeat(31)),
        ] {
            assert!(validate_host_name(name).is_ok(), "{name} should be valid");
        }
        for name in [
            "",
            "a",
            "1phone",
            "phone",
            "Aphone",
            "aphone-",
            "a-phone",
            "a_phone",
            "a phone",
            &format!("a{}", "x".repeat(32)),
        ] {
            assert!(validate_host_name(name).is_err(), "{name} should be invalid");
        }
    }

    #[test]
    fn explicit_host_wins_over_the_environment() {
        assert_eq!(
            resolve_host(Some("aphone"), Some("apad")).unwrap().as_deref(),
            Some("aphone")
        );
        assert_eq!(
            resolve_host(None, Some("apad")).unwrap().as_deref(),
            Some("apad")
        );
        assert_eq!(resolve_host(None, None).unwrap(), None);
        assert_eq!(resolve_host(None, Some("")).unwrap(), None);
        let error = resolve_host(Some("1phone"), None).unwrap_err();
        assert_eq!(error.code, json::USAGE);
    }

    #[test]
    fn a_device_command_reports_the_missing_app() {
        let result = device(&plain(), "pair", Some("aphone"), json!({"code": true}));
        let failure = result.unwrap_err();
        assert_eq!(failure.code, json::UNAVAILABLE);
        assert_eq!(failure.message, "requires the anix iOS app");
        assert_eq!(failure.data["host"], json!("aphone"));
        assert_eq!(failure.data["code"], json!(true));
        // The pairing code itself never reaches the document.
        assert!(!failure.data.to_string().contains("1234"));
    }

    #[test]
    fn config_show_reports_the_repository_and_inventory() {
        let repo = fixture("show");
        let document = config_show(
            &plain(),
            &ShowArgs {
                repo: Some(repo.clone()),
            },
        )
        .unwrap();
        assert_eq!(document["repo"], json!(repo.display().to_string()));
        assert_eq!(document["inventory"]["exists"], json!(false));

        fs::create_dir_all(repo.join("hosts")).unwrap();
        fs::write(repo.join(INVENTORY_REL), "[[hosts]]\nname = \"aphone\"\n").unwrap();
        let document = config_show(
            &plain(),
            &ShowArgs {
                repo: Some(repo.clone()),
            },
        )
        .unwrap();
        assert_eq!(document["inventory"]["exists"], json!(true));
    }

    #[test]
    fn config_validate_parses_the_inventory() {
        let repo = fixture("validate");
        // No inventory and no host: nothing to validate, not an error.
        let document = validate_at(&plain(), &repo, None).unwrap();
        assert_eq!(document["hosts"], json!([]));
        // No inventory but a host: the host cannot resolve.
        assert_eq!(
            validate_at(&plain(), &repo, Some("aphone")).unwrap_err().code,
            json::USAGE
        );

        fs::create_dir_all(repo.join("hosts")).unwrap();
        fs::write(
            repo.join(INVENTORY_REL),
            "[[hosts]]\nname = \"aphone\"\n[[hosts]]\nname = \"apad\"\n",
        )
        .unwrap();
        let document = validate_at(&plain(), &repo, Some("apad")).unwrap();
        assert_eq!(document["hosts"], json!(["aphone", "apad"]));
        let unknown = validate_at(&plain(), &repo, Some("amac")).unwrap_err();
        assert_eq!(unknown.code, json::USAGE);
        assert!(unknown.message.contains("unknown host amac"));
        assert!(unknown.message.contains("aphone, apad"));
    }

    #[test]
    fn config_validate_rejects_broken_toml() {
        let repo = fixture("broken");
        fs::create_dir_all(repo.join("hosts")).unwrap();
        fs::write(repo.join(INVENTORY_REL), "[[hosts]\n").unwrap();
        let failure = validate_at(&plain(), &repo, None).unwrap_err();
        assert_eq!(failure.code, json::USAGE);
        assert!(failure.message.contains("not valid TOML"), "{}", failure.message);
    }

    #[test]
    fn config_sync_names_the_repository_and_host() {
        let failure = config_sync(
            &plain(),
            &SyncArgs {
                repo: Some(PathBuf::from("/tmp/repo")),
                host: Some("aphone".to_string()),
            },
        )
        .unwrap_err();
        assert_eq!(failure.code, json::UNAVAILABLE);
        assert_eq!(failure.message, "requires the anix iOS app");
        assert_eq!(failure.data["repo"], json!("/tmp/repo"));
        assert_eq!(failure.data["host"], json!("aphone"));
    }
}
