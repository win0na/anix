//! `anix ios`: device and app management, plus the config repository
//! commands. Phase 0 has no device transport, so the device commands report
//! that they need the anix iOS app instead of pretending to work.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{json, Value};

use anix_host::inventory::{self, Host, Inventory, Registry};

use crate::json::{self, Failure};
use crate::ui::Ui;

/// The committed host manifest, relative to the config repository.
pub const INVENTORY_REL: &str = "hosts/inventory.toml";
/// The optional local override layer.
const LOCAL_INVENTORY_REL: &str = "local/inventory.toml";
/// The roles and modules the inventory may reference.
const REGISTRY_REL: &str = "hosts/registry.toml";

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

/// The inventory host-name shape, borrowed from the shared schema:
/// `a` followed by a lowercase letter or digit, then optional lowercase
/// letters, digits, and inner hyphens. At most 32 characters, no trailing
/// hyphen. The reserved name `anix` is rejected by the inventory itself.
pub fn validate_host_name(name: &str) -> Result<(), String> {
    inventory::check_host_name_shape(name).map_err(|error| error.to_string())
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

/// The inventory layers read from a config repository: the committed
/// manifest, the optional local override, and the optional registry.
struct InventoryLayers {
    layers: Vec<(PathBuf, Inventory)>,
    registry: Option<(PathBuf, Registry)>,
}

impl InventoryLayers {
    fn load(repo: &Path) -> Result<Self, Failure> {
        let mut layers = Vec::new();
        for relative in [INVENTORY_REL, LOCAL_INVENTORY_REL] {
            let path = repo.join(relative);
            if path.is_file() {
                layers.push((path.clone(), read_layer(&path)?));
            }
        }
        let registry_path = repo.join(REGISTRY_REL);
        let registry = if registry_path.is_file() {
            let text = read(&registry_path)?;
            let registry = Registry::parse(&text)
                .map_err(|error| Failure::usage(format!("{}: {error}", registry_path.display())))?;
            Some((registry_path, registry))
        } else {
            None
        };
        Ok(InventoryLayers { layers, registry })
    }

    fn inventories(&self) -> Vec<Inventory> {
        self.layers
            .iter()
            .map(|(_, inventory)| inventory.clone())
            .collect()
    }

    fn merged(&self) -> Result<Inventory, Vec<inventory::InventoryError>> {
        inventory::merge_validated(
            &self.inventories(),
            self.registry.as_ref().map(|(_, registry)| registry),
        )
    }

    fn paths(&self) -> Vec<String> {
        self.layers
            .iter()
            .map(|(path, _)| path.display().to_string())
            .collect()
    }
}

/// The merged inventory of a config repository, or `None` when the committed
/// manifest is missing. `anix install --host` resolves its host through the
/// same layers as `anix ios config validate`.
pub(crate) fn merged_inventory(repo: &Path) -> Result<Option<Inventory>, Failure> {
    if !repo.join(INVENTORY_REL).is_file() {
        return Ok(None);
    }
    let layers = InventoryLayers::load(repo)?;
    layers.merged().map(Some).map_err(|errors| {
        Failure::usage(format!(
            "the host inventory is invalid: {}",
            join_errors(&errors)
        ))
    })
}

fn read(path: &Path) -> Result<String, Failure> {
    fs::read_to_string(path)
        .map_err(|error| Failure::usage(format!("could not read {}: {error}", path.display())))
}

fn read_layer(path: &Path) -> Result<Inventory, Failure> {
    let text = read(path)?;
    inventory::parse(&text).map_err(|error| {
        Failure::usage(format!("{}: {error}", path.display()))
            .with_data(json!({"errors": [error.to_string()]}))
    })
}

fn join_errors(errors: &[inventory::InventoryError]) -> String {
    errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// One host line for the human lane: `name (class, system)`.
fn host_line(host: &Host) -> String {
    match host.system.as_deref() {
        Some(system) => format!("{} ({}, {system})", host.name, host.class),
        None => format!("{} ({})", host.name, host.class),
    }
}

fn config_show(ui: &Ui, options: &ShowArgs) -> Result<Value, Failure> {
    let repo = config_repo(options.repo.as_deref());
    let inventory_path = repo.join(INVENTORY_REL);
    let exists = inventory_path.is_file();
    let local_path = repo.join(LOCAL_INVENTORY_REL);
    let local_exists = local_path.is_file();

    // A broken inventory is reported in the document, not as a failed show:
    // the command exists to say what is there.
    let mut hosts = Vec::new();
    let mut error = None;
    match InventoryLayers::load(&repo) {
        Ok(loaded) => match loaded.merged() {
            Ok(merged) => hosts = merged.hosts.iter().map(host_line).collect(),
            Err(errors) => error = Some(join_errors(&errors)),
        },
        Err(failure) => error = Some(failure.message),
    }

    if !ui.json {
        ui.key_values(&[
            ("repo", repo.display().to_string()),
            (
                "inventory",
                if exists {
                    inventory_path.display().to_string()
                } else {
                    format!("{INVENTORY_REL} is missing")
                },
            ),
            (
                "local",
                if local_exists {
                    local_path.display().to_string()
                } else {
                    format!("{LOCAL_INVENTORY_REL} is missing")
                },
            ),
            (
                "hosts",
                if hosts.is_empty() {
                    "none".to_string()
                } else {
                    hosts.join(", ")
                },
            ),
        ]);
        if let Some(error) = &error {
            ui.detail(error);
        }
    }
    Ok(json!({
        "repo": repo.display().to_string(),
        "inventory": {
            "path": inventory_path.display().to_string(),
            "exists": exists,
        },
        "local_inventory": {
            "path": local_path.display().to_string(),
            "exists": local_exists,
        },
        "hosts": hosts,
        "error": error,
    }))
}

fn config_validate(ui: &Ui, options: &ValidateArgs) -> Result<Value, Failure> {
    let host = host_argument(options.host.as_deref())?;
    let repo = config_repo(None);
    validate_at(ui, &repo, host.as_deref())
}

fn validate_at(ui: &Ui, repo: &Path, host: Option<&str>) -> Result<Value, Failure> {
    let inventory_path = repo.join(INVENTORY_REL);
    if !inventory_path.is_file() {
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

    let loaded = InventoryLayers::load(repo)?;
    let merged = loaded.merged().map_err(|errors| {
        let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
        Failure::usage(format!(
            "the host inventory is invalid: {}",
            messages.join("; ")
        ))
        .with_data(json!({"errors": messages}))
    })?;
    let hosts: Vec<String> = merged.hosts.iter().map(|host| host.name.clone()).collect();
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
            ("inventory", inventory_path.display().to_string()),
            ("layers", loaded.paths().join(", ")),
            (
                "registry",
                loaded
                    .registry
                    .as_ref()
                    .map(|(path, _)| path.display().to_string())
                    .unwrap_or_else(|| format!("{REGISTRY_REL} is missing")),
            ),
            ("hosts", listed(&hosts)),
        ]);
        ui.summary("the host inventory is valid");
    }
    Ok(json!({
        "repo": repo.display().to_string(),
        "inventory": inventory_path.display().to_string(),
        "layers": loaded.paths(),
        "registry": loaded.registry.as_ref().map(|(path, _)| path.display().to_string()),
        "version": merged.version,
        "hosts": hosts,
    }))
}

pub(crate) fn listed(hosts: &[String]) -> String {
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

    const VALID: &str = "version = 1\n\
        [[hosts]]\n\
        name = \"aphone\"\n\
        class = \"ios\"\n\
        system = \"aarch64-linux\"\n\
        roles = []\n";

    fn write_inventory(repo: &Path, text: &str) {
        fs::create_dir_all(repo.join("hosts")).unwrap();
        fs::write(repo.join(INVENTORY_REL), text).unwrap();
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
        assert_eq!(document["local_inventory"]["exists"], json!(false));
        assert_eq!(document["hosts"], json!([]));
        assert_eq!(document["error"], json!(null));

        write_inventory(&repo, VALID);
        let document = config_show(
            &plain(),
            &ShowArgs {
                repo: Some(repo.clone()),
            },
        )
        .unwrap();
        assert_eq!(document["inventory"]["exists"], json!(true));
        assert_eq!(document["hosts"], json!(["aphone (ios, aarch64-linux)"]));
        assert_eq!(document["error"], json!(null));
    }

    #[test]
    fn config_show_reports_a_broken_inventory_inline() {
        let repo = fixture("show-broken");
        write_inventory(&repo, "[[hosts]\n");
        let document = config_show(&plain(), &ShowArgs { repo: Some(repo) }).unwrap();
        assert_eq!(document["hosts"], json!([]));
        assert!(document["error"].as_str().unwrap().contains("TOML"));
    }

    #[test]
    fn config_validate_parses_the_inventory() {
        let repo = fixture("validate");
        // No inventory and no host: nothing to validate, not an error.
        let document = validate_at(&plain(), &repo, None).unwrap();
        assert_eq!(document["hosts"], json!([]));
        // No inventory but a host: the host cannot resolve.
        assert_eq!(
            validate_at(&plain(), &repo, Some("aphone"))
                .unwrap_err()
                .code,
            json::USAGE
        );

        write_inventory(&repo, VALID);
        let document = validate_at(&plain(), &repo, Some("aphone")).unwrap();
        assert_eq!(document["hosts"], json!(["aphone"]));
        assert_eq!(document["version"], json!(1));
        let unknown = validate_at(&plain(), &repo, Some("amac")).unwrap_err();
        assert_eq!(unknown.code, json::USAGE);
        assert!(unknown.message.contains("unknown host amac"));
        assert!(unknown.message.contains("aphone"));
    }

    #[test]
    fn config_validate_merges_the_local_layer() {
        let repo = fixture("validate-local");
        write_inventory(&repo, VALID);
        fs::create_dir_all(repo.join("local")).unwrap();
        fs::write(
            repo.join(LOCAL_INVENTORY_REL),
            "version = 1\n\
             [[hosts]]\n\
             name = \"aphone\"\n\
             class = \"ios\"\n\
             system = \"aarch64-linux\"\n\
             roles = []\n\
             tags = [\"local\"]\n\
             [[hosts]]\n\
             name = \"apad\"\n\
             class = \"ios\"\n\
             system = \"aarch64-linux\"\n\
             roles = []\n",
        )
        .unwrap();
        let document = validate_at(&plain(), &repo, Some("apad")).unwrap();
        assert_eq!(document["hosts"], json!(["aphone", "apad"]));
        assert_eq!(document["layers"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn config_validate_checks_the_registry() {
        let repo = fixture("validate-registry");
        write_inventory(
            &repo,
            "version = 1\n\
             [[hosts]]\n\
             name = \"aphone\"\n\
             class = \"ios\"\n\
             system = \"aarch64-linux\"\n\
             roles = [\"mystery\"]\n",
        );
        // Without a registry the role is not checked.
        validate_at(&plain(), &repo, None).unwrap();
        fs::write(repo.join(REGISTRY_REL), "roles = [\"ios-userland\"]\n").unwrap();
        let failure = validate_at(&plain(), &repo, None).unwrap_err();
        assert_eq!(failure.code, json::USAGE);
        assert!(
            failure.message.contains("unknown role mystery"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn config_validate_rejects_an_invalid_host() {
        let repo = fixture("validate-invalid");
        write_inventory(
            &repo,
            "version = 1\n\
             [[hosts]]\n\
             name = \"anix\"\n\
             class = \"nixos\"\n\
             system = \"x86_64-linux\"\n\
             roles = []\n",
        );
        let failure = validate_at(&plain(), &repo, None).unwrap_err();
        assert_eq!(failure.code, json::USAGE);
        assert!(failure.message.contains("reserved"), "{}", failure.message);
        assert_eq!(failure.data["errors"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn config_validate_rejects_broken_toml() {
        let repo = fixture("broken");
        write_inventory(&repo, "[[hosts]\n");
        let failure = validate_at(&plain(), &repo, None).unwrap_err();
        assert_eq!(failure.code, json::USAGE);
        assert!(failure.message.contains("TOML"), "{}", failure.message);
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
