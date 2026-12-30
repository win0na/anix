use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::proc::{self, Mode, Output};
use crate::ui::Ui;

const NOT_INSTALLED: &str = "apw not installed or cannot start; run `anix apw install`";
const DEFAULT_BACKUP_NAME: &str = "anix-sops-age-key";
const DEFAULT_LOGIN_HOST: &str = "https://anix.invalid";
const USERNAME: &str = "anix";

const OK: u8 = 0;
const MISMATCH: u8 = 1;
const USAGE: u8 = 2;
const ABSENT: u8 = 3;
const UNAVAILABLE: u8 = 5;

#[derive(clap::Args, Debug)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// List what apw can tell you (JSON-backed availability check).
    Available,
    /// Print the apw version.
    Version,
    /// Sign in to Apple Passwords.
    Login,
    /// Force a sync.
    Sync,
    /// Check the local backup state.
    Backup,
    /// Back up the age key and secrets bundle for restore or migration.
    Bootstrap {
        /// Print the payload instead of storing it. On the Mac, `anix install`
        /// restores the item when readable, or a 0600 `ANIX_SOPS_BOOTSTRAP_FILE`;
        /// set ANIX_SOPS_BOOTSTRAP to pass JSON directly.
        #[arg(long)]
        print: bool,
    },
    /// Inspect or change one secret.
    Secret(SecretArgs),
    /// Build on Linux or download the pinned release on macOS.
    Install(crate::apw_install::InstallArgs),
    /// Run the adapter self-test.
    SelfTest,
}

#[derive(clap::Args, Debug)]
pub struct SecretArgs {
    #[command(subcommand)]
    pub command: SecretCommand,
}

#[derive(clap::Subcommand, Debug)]
pub enum SecretCommand {
    /// Report whether one secret exists.
    Exists { name: String },
    /// Print one secret.
    Get { name: String },
    /// Store a one-line value from stdin, then sync.
    Set {
        name: String,
        /// Read the value from stdin.
        #[arg(long)]
        value_stdin: bool,
        /// Login URL for a new entry. Defaults to https://anix.invalid/NAME.
        #[arg(long)]
        url: Option<String>,
    },
    /// Delete one secret, then sync.
    Delete { name: String },
    /// Compare stdin with the stored value.
    Verify { name: String },
}

pub fn run(ui: &Ui, args: Args) -> Result<u8> {
    let Some(command) = args.command else {
        ui.fail("apw needs a command; see --help for usage");
        return Ok(USAGE);
    };
    // The command line and the release-tarball installer work on macOS; the
    // bootstrap writer stays Linux-only.
    if cfg!(target_os = "macos")
        && !matches!(
            &command,
            Command::SelfTest
                | Command::Version
                | Command::Available
                | Command::Login
                | Command::Sync
                | Command::Install(_)
        )
    {
        ui.fail("this anix apw command is not supported on macOS");
        ui.hint("run `anix apw install`, then `apw login` and `apw sync`; the Mac install reads a 0600 file or `apw export`");
        return Ok(UNAVAILABLE);
    }
    match command {
        Command::Available => check_available(ui),
        Command::Version => check_version(ui),
        Command::Login => check_login(ui),
        Command::Sync => check_sync(ui),
        Command::Backup => check_backup(ui),
        Command::Bootstrap { print } => bootstrap(ui, print),
        Command::Secret(args) => run_secret(ui, args),
        Command::Install(args) => crate::apw_install::run(ui, args),
        Command::SelfTest => self_test(ui),
    }
}

#[allow(dead_code)] // install checks this before offering a secret.
pub fn available() -> bool {
    let Some(bin) = find() else {
        return false;
    };
    proc::run(&bin.to_string_lossy(), &["list", "--json"], Mode::Capture)
        .is_ok_and(|output| output.success())
}

#[allow(dead_code)] // install reports this with the Apple Passwords step.
pub fn version() -> Option<String> {
    version_of(&find()?)
}

fn run_secret(ui: &Ui, args: SecretArgs) -> Result<u8> {
    match args.command {
        SecretCommand::Exists { name } => secret_exists(ui, &name),
        SecretCommand::Get { name } => secret_get(ui, &name),
        SecretCommand::Set {
            name,
            value_stdin,
            url,
        } => secret_set(ui, &name, value_stdin, url.as_deref()),
        SecretCommand::Delete { name } => secret_delete(ui, &name),
        SecretCommand::Verify { name } => secret_verify(ui, &name),
    }
}

enum Lookup {
    Found(String),
    Absent,
    Duplicate,
    Unavailable,
}

pub(crate) fn find() -> Option<PathBuf> {
    if let Some(value) = env::var_os("APW_BIN").filter(|value| !value.is_empty()) {
        let bin = PathBuf::from(value);
        return starts(&bin).then_some(bin);
    }

    let home = env::var_os("HOME");
    let mut candidates = Vec::new();
    if let Some(home) = &home {
        candidates.push(PathBuf::from(home).join(".local/bin/apw"));
    }
    if let Some(found) = path_lookup("apw") {
        candidates.push(found);
    }
    if let Some(home) = &home {
        candidates.push(PathBuf::from(home).join(".cargo/bin/apw"));
    }
    candidates.push(PathBuf::from("/usr/local/bin/apw"));

    candidates.into_iter().find(|candidate| starts(candidate))
}

fn path_lookup(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        let file = dir.join(program);
        if executable(&file) {
            return Some(file);
        }
    }
    None
}

fn starts(bin: &Path) -> bool {
    if !executable(bin) {
        return false;
    }
    proc::run(&bin.to_string_lossy(), &["--version"], Mode::Capture)
        .is_ok_and(|output| output.success())
}

fn version_of(bin: &Path) -> Option<String> {
    proc::probe(&bin.to_string_lossy(), &["--version"])
}

fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn require(ui: &Ui) -> Option<String> {
    match find() {
        Some(bin) => Some(bin.to_string_lossy().into_owned()),
        None => {
            ui.fail(NOT_INSTALLED);
            None
        }
    }
}

fn check_available(ui: &Ui) -> Result<u8> {
    let Some(program) = require(ui) else {
        return Ok(UNAVAILABLE);
    };
    if ui.capture(&program, &["list", "--json"])?.success() {
        return Ok(OK);
    }
    ui.fail("cannot read Apple Passwords snapshot");
    Ok(UNAVAILABLE)
}

fn check_version(ui: &Ui) -> Result<u8> {
    let Some(bin) = find() else {
        ui.fail(NOT_INSTALLED);
        return Ok(UNAVAILABLE);
    };
    match version_of(&bin) {
        Some(text) => {
            println!("{text}");
            Ok(OK)
        }
        None => {
            ui.fail("apw did not report a version");
            Ok(UNAVAILABLE)
        }
    }
}

fn check_login(ui: &Ui) -> Result<u8> {
    let Some(program) = require(ui) else {
        return Ok(UNAVAILABLE);
    };
    if ui.run(&program, &["login"])?.ok() {
        Ok(OK)
    } else {
        ui.fail("apw login failed");
        Ok(MISMATCH)
    }
}

fn check_sync(ui: &Ui) -> Result<u8> {
    let Some(program) = require(ui) else {
        return Ok(UNAVAILABLE);
    };
    if ui.run(&program, &["sync"])?.ok() {
        Ok(OK)
    } else {
        ui.fail("apw sync failed");
        Ok(MISMATCH)
    }
}

fn check_backup(ui: &Ui) -> Result<u8> {
    let name = env::var("ANIX_APW_SECRET")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_BACKUP_NAME.to_string());
    if let Some(code) = check_name(ui, &name) {
        return Ok(code);
    }

    let Some(program) = require(ui) else {
        return Ok(UNAVAILABLE);
    };
    let stored = lookup(ui, &program, &name)?;
    let bootstrap = lookup(ui, &program, crate::keychain::BOOTSTRAP_ACCOUNT)?;
    if matches!(bootstrap, Lookup::Absent) {
        ui.warn(&format!(
            "{} missing; run `anix apw bootstrap` to back up the age key and secrets bundle",
            crate::keychain::BOOTSTRAP_ACCOUNT
        ));
    }
    if matches!(stored, Lookup::Unavailable) {
        ui.fail("cannot read Apple Passwords snapshot");
        return Ok(UNAVAILABLE);
    }
    if !ui.capture(&program, &["--wide", "status"])?.success() {
        ui.fail("cannot read Apple Passwords snapshot");
        return Ok(UNAVAILABLE);
    }

    match stored {
        Lookup::Found(value) => {
            if let Some(key) = local_age_key() {
                if key != value {
                    ui.warn(&format!(
                        "{name} present but does not match local age key; backup stale"
                    ));
                    return Ok(MISMATCH);
                }
            }
            ui.info(&format!("{name} present"));
            Ok(OK)
        }
        Lookup::Absent => {
            ui.fail(&format!(
                "{name} missing; run `anix apw secret set {name} --value-stdin`"
            ));
            Ok(ABSENT)
        }
        Lookup::Duplicate => {
            ui.fail(&format!("{name} matches more than one entry"));
            Ok(USAGE)
        }
        Lookup::Unavailable => Ok(UNAVAILABLE),
    }
}

/// Store one item that carries both the age key and the encrypted bundle.
/// The Mac installer reads it through `apw export` or a 0600 file; an
/// unsigned binary cannot read the Apple Passwords item itself.
fn bootstrap(ui: &Ui, print: bool) -> Result<u8> {
    if env::consts::OS != "linux" {
        ui.fail("apw runs on Linux only");
        return Ok(UNAVAILABLE);
    }
    let Some(age_key) = local_age_key() else {
        ui.fail("no age key at ~/.config/sops/age/keys.txt");
        return Ok(ABSENT);
    };
    let cwd = env::current_dir().context("could not read the current directory")?;
    let root = crate::config::checkout_root(&cwd).context("run this from the anix checkout")?;
    let path = root.join(crate::secrets::SECRETS_REL);
    let bundle =
        fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    if bundle.trim().is_empty() {
        ui.fail(&format!("{} is empty", path.display()));
        return Ok(ABSENT);
    }
    let payload = serde_json::to_string(&crate::keychain::Payload {
        version: 1,
        age_key,
        bundle,
    })?;
    if print {
        println!("{payload}");
        return Ok(OK);
    }
    if ui.dry_run {
        ui.would("store anix-sops-bootstrap in Apple Passwords");
        return Ok(OK);
    }
    let Some(program) = require(ui) else {
        ui.hint("run `anix apw install` and `anix apw login` first");
        return Ok(UNAVAILABLE);
    };
    let legacy = legacy_item_id(ui, &program)?;
    match store_bootstrap(ui, &program, &payload)? {
        StoredBootstrap::Saved(new_id) => {
            if let Some(legacy_id) = legacy {
                if legacy_id != new_id {
                    migrate_legacy_item(ui, &program, &legacy_id, &new_id, &payload)?;
                }
            }
            Ok(OK)
        }
        StoredBootstrap::Usage => Ok(USAGE),
        StoredBootstrap::Unavailable => Ok(UNAVAILABLE),
    }
}

enum StoredBootstrap {
    Saved(String),
    Usage,
    Unavailable,
}

/// The ids of items whose exact title and account match. An empty list is the
/// normal "not stored" state. `apw get` matches a title by substring, so the
/// title is checked again here; a `-backup` entry must not be migrated.
fn bootstrap_ids(ui: &Ui, program: &str, username: &str) -> Result<Vec<String>> {
    let output = ui.capture(
        program,
        &[
            "get",
            crate::keychain::BOOTSTRAP_ACCOUNT,
            "--username",
            username,
            "--json",
        ],
    )?;
    if output.status.code() == Some(3) {
        return Ok(Vec::new());
    }
    if !output.success() {
        bail!("cannot read Apple Passwords: {}", output.stderr.trim());
    }
    let value: serde_json::Value =
        serde_json::from_str(&output.stdout).context("apw get --json did not return JSON")?;
    let data = value
        .get("data")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(data
        .iter()
        .filter(|entry| entry_field(entry, "title") == crate::keychain::BOOTSTRAP_ACCOUNT)
        .filter_map(|entry| entry.get("id").and_then(|value| value.as_str()))
        .map(str::to_string)
        .collect())
}

fn entry_field<'a>(entry: &'a serde_json::Value, key: &str) -> &'a str {
    entry.get(key).and_then(|value| value.as_str()).unwrap_or("")
}

/// Every item with `username`, with its title, URL, and password. Used to find
/// a bootstrap item whose title sidecar is missing and whose label is the
/// fallback.
fn account_entries(
    ui: &Ui,
    program: &str,
    username: &str,
) -> Result<Vec<(String, String, String, String)>> {
    let output = ui.capture(program, &["get", USERNAME, "--username", username, "--json"])?;
    if output.status.code() == Some(3) {
        return Ok(Vec::new());
    }
    if !output.success() {
        bail!("cannot read Apple Passwords: {}", output.stderr.trim());
    }
    let value: serde_json::Value =
        serde_json::from_str(&output.stdout).context("apw get --json did not return JSON")?;
    let data = value
        .get("data")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(data
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?;
            let password = entry.get("password")?.as_str()?;
            Some((
                id.to_string(),
                entry_field(entry, "title").to_string(),
                entry_field(entry, "url").to_string(),
                password.to_string(),
            ))
        })
        .collect())
}

fn is_bootstrap_payload(text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    value.get("version").and_then(|value| value.as_u64()) == Some(1)
        && value
            .get("age_key")
            .and_then(|value| value.as_str())
            .is_some_and(|key| key.starts_with("AGE-SECRET-KEY-"))
        && value
            .get("bundle")
            .and_then(|value| value.as_str())
            .is_some_and(|bundle| !bundle.trim().is_empty())
}

/// The old bootstrap item used the account `anix`. Prefer its exact title and
/// fall back to a payload-shaped item when the title sidecar is missing. The
/// title or URL must still identify the bootstrap: a `cachix-token` entry that
/// happens to hold the payload is not a copy of this item.
fn legacy_item_id(ui: &Ui, program: &str) -> Result<Option<String>> {
    let ids = bootstrap_ids(ui, program, USERNAME)?;
    match ids.as_slice() {
        [id] => return Ok(Some(id.clone())),
        [] => {}
        _ => {
            ui.warn("several old bootstrap items; not migrating");
            return Ok(None);
        }
    }
    let matches: Vec<_> = account_entries(ui, program, USERNAME)?
        .into_iter()
        .filter(|(_, title, url, password)| {
            let named = title == crate::keychain::BOOTSTRAP_ACCOUNT
                || url == "https://anix.invalid/anix-sops-bootstrap"
                || url == "https://anix.invalid";
            named && is_bootstrap_payload(password)
        })
        .map(|(id, _, _, _)| id)
        .collect();
    match matches.as_slice() {
        [id] => Ok(Some(id.clone())),
        [] => Ok(None),
        _ => {
            ui.warn("several old bootstrap items; not migrating");
            Ok(None)
        }
    }
}

/// Store the new account item, or update it by id. The title is not enough:
/// an old item shares the title and every `anix apw secret` item shares the
/// old account, so both the title and the account must match.
fn store_bootstrap(ui: &Ui, program: &str, payload: &str) -> Result<StoredBootstrap> {
    let existing = bootstrap_ids(ui, program, crate::keychain::BOOTSTRAP_ACCOUNT)?;
    let arguments = match existing.as_slice() {
        [] => vec![
            "add",
            "login",
            "https://anix.invalid",
            "--username",
            crate::keychain::BOOTSTRAP_ACCOUNT,
            "--title",
            crate::keychain::BOOTSTRAP_ACCOUNT,
            "--password-stdin",
        ],
        [id] => vec!["edit", "--id", id.as_str(), "--password-stdin"],
        _ => {
            ui.fail("the bootstrap account matches more than one entry");
            return Ok(StoredBootstrap::Usage);
        }
    };
    let input = format!("{payload}\n");
    let output = proc::run_capture_stdin(program, &arguments, &[], input.as_bytes())?;
    if !output.success() {
        ui.fail(&failure("could not store anix-sops-bootstrap", &output));
        return Ok(StoredBootstrap::Unavailable);
    }
    if !ui.capture(program, &["sync"])?.success() {
        ui.warn("saved anix-sops-bootstrap locally; run `apw sync` to push it");
        return Ok(StoredBootstrap::Unavailable);
    }
    let ids = bootstrap_ids(ui, program, crate::keychain::BOOTSTRAP_ACCOUNT)?;
    let [id] = ids.as_slice() else {
        ui.fail("the bootstrap account did not read back uniquely");
        return Ok(StoredBootstrap::Unavailable);
    };
    match lookup_account(
        ui,
        program,
        crate::keychain::BOOTSTRAP_ACCOUNT,
        crate::keychain::BOOTSTRAP_ACCOUNT,
    )? {
        Lookup::Found(value) if value == payload => {
            ui.info("stored anix-sops-bootstrap");
            Ok(StoredBootstrap::Saved(id.clone()))
        }
        _ => {
            ui.fail("the bootstrap account did not read back the payload");
            Ok(StoredBootstrap::Unavailable)
        }
    }
}

/// Remove the old-account item only after the new account item reads back.
fn migrate_legacy_item(
    ui: &Ui,
    program: &str,
    legacy_id: &str,
    new_id: &str,
    payload: &str,
) -> Result<()> {
    if legacy_id == new_id {
        return Ok(());
    }
    match lookup_account(
        ui,
        program,
        crate::keychain::BOOTSTRAP_ACCOUNT,
        crate::keychain::BOOTSTRAP_ACCOUNT,
    )? {
        Lookup::Found(value) if value == payload => {}
        Lookup::Found(_) => {
            ui.warn("the new bootstrap item does not match; the old item was kept");
            return Ok(());
        }
        _ => {
            ui.warn("cannot verify the new bootstrap item; the old item was kept");
            return Ok(());
        }
    }
    let deleted = ui.capture(program, &["rm", "--id", legacy_id, "--yes"])?;
    if deleted.status.code() != Some(0) {
        ui.warn("stored the new bootstrap item but could not delete the old one");
        return Ok(());
    }
    if !ui.capture(program, &["sync"])?.success() {
        ui.warn("deleted the old bootstrap item locally; run `apw sync` to push it");
        return Ok(());
    }
    ui.info("removed the old anix bootstrap item");
    Ok(())
}

fn local_age_key() -> Option<String> {
    let home = env::var_os("HOME")?;
    let text = fs::read_to_string(PathBuf::from(home).join(".config/sops/age/keys.txt")).ok()?;
    text.lines()
        .find(|line| line.starts_with("AGE-SECRET-KEY-"))
        .map(|line| line.to_string())
}

fn secret_exists(ui: &Ui, name: &str) -> Result<u8> {
    if let Some(code) = check_name(ui, name) {
        return Ok(code);
    }
    let Some(program) = require(ui) else {
        return Ok(UNAVAILABLE);
    };
    match lookup(ui, &program, name)? {
        Lookup::Found(_) => Ok(OK),
        Lookup::Absent => Ok(ABSENT),
        Lookup::Duplicate => {
            ui.fail(&format!("{name} matches more than one entry"));
            Ok(USAGE)
        }
        Lookup::Unavailable => {
            ui.fail("cannot read Apple Passwords snapshot");
            Ok(UNAVAILABLE)
        }
    }
}

fn secret_get(ui: &Ui, name: &str) -> Result<u8> {
    if let Some(code) = check_name(ui, name) {
        return Ok(code);
    }
    let Some(program) = require(ui) else {
        return Ok(UNAVAILABLE);
    };
    match lookup(ui, &program, name)? {
        Lookup::Found(value) => {
            println!("{value}");
            Ok(OK)
        }
        Lookup::Duplicate => {
            ui.fail(&format!("{name} matches more than one entry"));
            Ok(USAGE)
        }
        Lookup::Absent => {
            ui.fail(&format!("{name} not present"));
            Ok(ABSENT)
        }
        Lookup::Unavailable => {
            ui.fail("cannot read Apple Passwords snapshot");
            Ok(UNAVAILABLE)
        }
    }
}

fn secret_set(ui: &Ui, name: &str, value_stdin: bool, url: Option<&str>) -> Result<u8> {
    if let Some(code) = check_name(ui, name) {
        return Ok(code);
    }
    if !value_stdin {
        ui.fail("secret set needs --value-stdin");
        return Ok(USAGE);
    }
    let raw = read_stdin().context("could not read the value from stdin")?;
    let value = match one_line(&raw) {
        Ok(value) => value,
        Err(message) => {
            ui.fail(message);
            return Ok(USAGE);
        }
    };
    if ui.dry_run {
        ui.would(&format!("save {name}"));
        return Ok(OK);
    }

    let Some(program) = require(ui) else {
        return Ok(UNAVAILABLE);
    };
    store_secret(ui, &program, name, &value, url, USERNAME)
}

fn store_secret(
    ui: &Ui,
    program: &str,
    name: &str,
    value: &str,
    url: Option<&str>,
    username: &str,
) -> Result<u8> {
    let login = login_url(name, url);
    let (arguments, action) = match lookup(ui, program, name)? {
        Lookup::Found(_) => (vec!["edit", name, "--password-stdin"], "update"),
        Lookup::Absent => (
            vec![
                "add",
                "login",
                login.as_str(),
                "--username",
                username,
                "--title",
                name,
                "--password-stdin",
            ],
            "add",
        ),
        Lookup::Duplicate => {
            ui.fail(&format!("{name} matches more than one entry"));
            return Ok(USAGE);
        }
        Lookup::Unavailable => {
            ui.fail("cannot read Apple Passwords snapshot");
            return Ok(UNAVAILABLE);
        }
    };

    let input = format!("{value}\n");
    let output = proc::run_capture_stdin(program, &arguments, &[], input.as_bytes())?;
    if !output.success() {
        ui.fail(&failure(&format!("could not {action} {name}"), &output));
        return Ok(UNAVAILABLE);
    }
    if !ui.capture(program, &["sync"])?.success() {
        ui.warn(&format!("saved {name} locally; run `apw sync` to push it"));
        return Ok(UNAVAILABLE);
    }
    match reason(&output) {
        Some(text) => ui.info(text),
        None => ui.info(&format!("saved {name}")),
    }
    Ok(OK)
}

fn secret_delete(ui: &Ui, name: &str) -> Result<u8> {
    if let Some(code) = check_name(ui, name) {
        return Ok(code);
    }
    if ui.dry_run {
        ui.would(&format!("delete {name}"));
        return Ok(OK);
    }
    let Some(program) = require(ui) else {
        return Ok(UNAVAILABLE);
    };

    let output = ui.capture(&program, &["rm", name, "--yes"])?;
    match output.status.code() {
        Some(0) => {
            if ui.capture(&program, &["sync"])?.success() {
                ui.info(&format!("deleted {name}"));
            } else {
                ui.warn(&format!(
                    "deleted {name} locally; run `apw sync` to push it"
                ));
            }
            Ok(OK)
        }
        Some(3) => {
            ui.info(&format!("{name} not present"));
            Ok(OK)
        }
        Some(2) => {
            ui.fail(&format!("{name} matches more than one entry"));
            Ok(USAGE)
        }
        _ => {
            ui.fail(&format!("could not delete {name}"));
            Ok(UNAVAILABLE)
        }
    }
}

fn secret_verify(ui: &Ui, name: &str) -> Result<u8> {
    if let Some(code) = check_name(ui, name) {
        return Ok(code);
    }
    let raw = read_stdin().context("could not read the value from stdin")?;
    let expected = match one_line(&raw) {
        Ok(value) => value,
        Err(message) => {
            ui.fail(message);
            return Ok(USAGE);
        }
    };
    let Some(program) = require(ui) else {
        return Ok(UNAVAILABLE);
    };

    match lookup(ui, &program, name)? {
        Lookup::Found(actual) => {
            if actual == expected {
                Ok(OK)
            } else {
                ui.fail(&format!("{name} does not match"));
                Ok(MISMATCH)
            }
        }
        Lookup::Absent => {
            ui.fail(&format!("{name} not present"));
            Ok(ABSENT)
        }
        _ => {
            ui.fail("cannot read stored value");
            Ok(UNAVAILABLE)
        }
    }
}

fn lookup(ui: &Ui, program: &str, name: &str) -> Result<Lookup> {
    let output = ui.capture(program, &["get", name, "--password-only"])?;
    Ok(classify(&output))
}

fn lookup_account(ui: &Ui, program: &str, name: &str, username: &str) -> Result<Lookup> {
    let output = ui.capture(
        program,
        &["get", name, "--username", username, "--password-only"],
    )?;
    Ok(classify(&output))
}

fn classify(output: &Output) -> Lookup {
    match output.status.code() {
        Some(0) => {
            let text = output.stdout.strip_suffix('\n').unwrap_or(&output.stdout);
            if text.is_empty() {
                Lookup::Unavailable
            } else if text.contains('\n') {
                Lookup::Duplicate
            } else {
                Lookup::Found(text.to_string())
            }
        }
        Some(3) => Lookup::Absent,
        Some(2) => Lookup::Duplicate,
        _ => Lookup::Unavailable,
    }
}

fn check_name(ui: &Ui, name: &str) -> Option<u8> {
    if valid_name(name) {
        return None;
    }
    ui.fail(&format!("invalid secret name: {name}"));
    Some(USAGE)
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn login_url(name: &str, url: Option<&str>) -> String {
    match url {
        Some(url) => url.to_string(),
        None => format!("{DEFAULT_LOGIN_HOST}/{name}"),
    }
}

fn read_stdin() -> Result<String> {
    let mut text = String::new();
    io::stdin().read_to_string(&mut text)?;
    Ok(text)
}

fn one_line(text: &str) -> std::result::Result<&str, &'static str> {
    let value = text.strip_suffix('\n').unwrap_or(text);
    if value.contains('\n') {
        return Err("the value must be a single line");
    }
    if value.is_empty() {
        return Err("the value must not be empty");
    }
    Ok(value)
}

fn failure(message: &str, output: &Output) -> String {
    match reason(output) {
        Some(detail) => format!("{message}: {detail}"),
        None => message.to_string(),
    }
}

fn reason(output: &Output) -> Option<&str> {
    output
        .stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
}

fn self_test(ui: &Ui) -> Result<u8> {
    let dir = TempDir::new("apw-selftest")?;
    let fake = dir.path.join("apw");
    fs::write(&fake, fake_version())?;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755))?;

    let found = {
        let _guard = EnvGuard::set("APW_BIN", &fake);
        find()
    };
    if found.as_deref() != Some(fake.as_path()) {
        ui.fail("self-test: discovery did not select APW_BIN");
        return Ok(MISMATCH);
    }
    if version_of(&fake).as_deref() != Some("apw 9.9.9-test") {
        ui.fail("self-test: version did not parse");
        return Ok(MISMATCH);
    }
    if !valid_name("backup-key")
        || valid_name("bad name")
        || valid_name("")
        || valid_name("-leading-dash")
    {
        ui.fail("self-test: name validation is wrong");
        return Ok(MISMATCH);
    }

    let payload = r#"{"version":1,"age_key":"AGE-SECRET-KEY-1TEST","bundle":"sops: {}"}"#;
    let file = dir.path.join("sops-bootstrap.json");
    fs::write(&file, payload)?;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    let _no_env = EnvGuard::remove("ANIX_SOPS_BOOTSTRAP");
    let _file_env = EnvGuard::set(crate::keychain::BOOTSTRAP_FILE_ENV, &file);
    match crate::keychain::bootstrap() {
        Ok(Some(bootstrap))
            if bootstrap.age_key == "AGE-SECRET-KEY-1TEST"
                && bootstrap.bundle.as_deref() == Some("sops: {}") => {}
        _ => {
            ui.fail("self-test: the bootstrap file was not read");
            return Ok(MISMATCH);
        }
    }
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
    if crate::keychain::bootstrap().is_ok() {
        ui.fail("self-test: a shared bootstrap file was accepted");
        return Ok(MISMATCH);
    }
    ui.info("apw self-test: ok");
    Ok(OK)
}

fn shell() -> PathBuf {
    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path) {
            let candidate = dir.join("sh");
            if executable(&candidate) {
                return candidate;
            }
        }
    }
    PathBuf::from("/bin/sh")
}

/// A Nix build sandbox has no /bin/sh, so the shebang must point at the
/// interpreter this process can actually find.
fn fake_version() -> String {
    format!("#!{}\nprintf 'apw 9.9.9-test\\n'\n", shell().display())
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("anix-{prefix}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct EnvGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &Path) -> Self {
        let previous = env::var_os(key);
        env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = env::var_os(key);
        env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => env::set_var(self.key, value),
            None => env::remove_var(self.key),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_lookup() -> String {
        format!(
            "#!{}\ncase \"$2\" in\n  absent) exit 3 ;;\n  duplicate) printf 'one\\ntwo\\n' ;;\n  empty) exit 0 ;;\n  *) printf 'secret\\n' ;;\nesac\n",
            shell().display()
        )
    }

    fn tempdir() -> TempDir {
        TempDir::new("apw-test").unwrap()
    }

    fn fake(dir: &TempDir, name: &str, body: &str) -> PathBuf {
        let path = dir.path.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn names_follow_the_adapter_pattern() {
        for name in ["a", "anix-sops-age-key", "A1.b_c-d", "9"] {
            assert!(valid_name(name), "{name}");
        }
        for name in ["", "-x", ".x", "_x", "bad name", "a/b", "a\nb", "é"] {
            assert!(!valid_name(name), "{name}");
        }
    }

    #[test]
    fn one_line_strips_one_newline_only() {
        assert_eq!(one_line("value\n").unwrap(), "value");
        assert_eq!(one_line("value").unwrap(), "value");
        assert!(one_line("one\ntwo\n").is_err());
        assert!(one_line("one\n\n").is_err());
        assert!(one_line("\n").is_err());
        assert!(one_line("").is_err());
    }

    #[test]
    fn the_login_url_matches_the_script_or_the_flag() {
        assert_eq!(
            login_url("anix-sops-age-key", None),
            "https://anix.invalid/anix-sops-age-key"
        );
        assert_eq!(
            login_url("k", Some("https://example.test/login")),
            "https://example.test/login"
        );
    }

    #[test]
    fn a_candidate_counts_only_when_it_reports_a_version() {
        let dir = tempdir();
        let good = fake(&dir, "apw", &fake_version());
        let bad = fake(&dir, "bad", &format!("#!{}\nexit 1\n", shell().display()));
        let plain = dir.path.join("plain");
        fs::write(&plain, fake_version()).unwrap();

        assert!(starts(&good));
        assert_eq!(version_of(&good).as_deref(), Some("apw 9.9.9-test"));
        assert!(!starts(&bad));
        assert!(!starts(&plain));
        assert!(!starts(&dir.path.join("missing")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_macos_stub_leaves_self_test_working() {
        let dir = tempdir();
        let _env = EnvGuard::set("APW_BIN", &dir.path.join("missing"));
        let ui = Ui::new(true, false);
        assert_eq!(
            run(
                &ui,
                Args {
                    command: Some(Command::Version)
                }
            )
            .unwrap(),
            UNAVAILABLE
        );
        assert_eq!(
            run(
                &ui,
                Args {
                    command: Some(Command::SelfTest)
                }
            )
            .unwrap(),
            OK
        );
    }

    #[test]
    fn lookups_map_the_adapter_statuses() {
        let dir = tempdir();
        let bin = fake(&dir, "apw", &fake_lookup());
        let program = bin.to_string_lossy().into_owned();
        let ui = Ui::new(true, false);

        assert!(
            matches!(lookup(&ui, &program, "present").unwrap(), Lookup::Found(value) if value == "secret")
        );
        assert!(matches!(
            lookup(&ui, &program, "absent").unwrap(),
            Lookup::Absent
        ));
        assert!(matches!(
            lookup(&ui, &program, "duplicate").unwrap(),
            Lookup::Duplicate
        ));
        assert!(matches!(
            lookup(&ui, &program, "empty").unwrap(),
            Lookup::Unavailable
        ));
    }

    #[test]
    fn a_secret_with_the_old_account_is_not_the_bootstrap() {
        let dir = tempdir();
        let payload = r#"{"version":1,"age_key":"AGE-SECRET-KEY-1TEST","bundle":"x"}"#;
        let reply = serde_json::json!({
            "status": 0,
            "data": [
                {"id": "secret", "title": "cachix-token", "url": "https://anix.invalid/cachix-token", "password": "s3cret"},
                {"id": "boot", "title": "anix-sops-bootstrap", "url": "https://anix.invalid/anix-sops-bootstrap", "password": payload}
            ]
        });
        let reply_path = dir.path.join("reply.json");
        fs::write(&reply_path, reply.to_string()).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n  'get anix-sops-bootstrap') exit 3 ;;\n  'get anix') cat '{}' ;;\n  *) exit 2 ;;\nesac\n",
            reply_path.display()
        );
        let bin = fake(&dir, "apw", &script);
        let program = bin.to_string_lossy().into_owned();
        let ui = Ui::new(true, false);
        assert_eq!(
            legacy_item_id(&ui, &program).unwrap().as_deref(),
            Some("boot")
        );
    }

    #[test]
    fn a_title_suffix_is_not_the_bootstrap() {
        let dir = tempdir();
        let reply = serde_json::json!({
            "status": 0,
            "data": [{
                "id": "backup",
                "title": "anix-sops-bootstrap-backup",
                "url": "https://anix.invalid/anix-sops-bootstrap-backup",
                "password": "not-the-bootstrap"
            }]
        });
        let reply_path = dir.path.join("reply.json");
        fs::write(&reply_path, reply.to_string()).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n  'get anix-sops-bootstrap') cat '{}' ;;\n  'get anix') exit 3 ;;\n  *) exit 2 ;;\nesac\n",
            reply_path.display()
        );
        let bin = fake(&dir, "apw", &script);
        let program = bin.to_string_lossy().into_owned();
        let ui = Ui::new(true, false);
        assert_eq!(legacy_item_id(&ui, &program).unwrap(), None);
    }

    #[test]
    fn a_foreign_secret_with_the_payload_is_not_the_bootstrap() {
        let dir = tempdir();
        let payload = r#"{"version":1,"age_key":"AGE-SECRET-KEY-1TEST","bundle":"x"}"#;
        let reply = serde_json::json!({
            "status": 0,
            "data": [{
                "id": "token",
                "title": "cachix-token",
                "url": "https://anix.invalid/cachix-token",
                "password": payload
            }]
        });
        let reply_path = dir.path.join("reply.json");
        fs::write(&reply_path, reply.to_string()).unwrap();
        let script = format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n  'get anix-sops-bootstrap') exit 3 ;;\n  'get anix') cat '{}' ;;\n  *) exit 2 ;;\nesac\n",
            reply_path.display()
        );
        let bin = fake(&dir, "apw", &script);
        let program = bin.to_string_lossy().into_owned();
        let ui = Ui::new(true, false);
        assert_eq!(legacy_item_id(&ui, &program).unwrap(), None);
    }

    #[test]
    fn store_bootstrap_adds_the_unique_account() {
        let dir = tempdir();
        let payload = r#"{"version":1,"age_key":"AGE-SECRET-KEY-1TEST","bundle":"x"}"#;
        let payload_path = dir.path.join("payload");
        fs::write(&payload_path, payload).unwrap();
        let reply = serde_json::json!({
            "status": 0,
            "data": [{"id": "new", "title": "anix-sops-bootstrap", "url": "https://anix.invalid/anix-sops-bootstrap", "password": payload}]
        });
        fs::write(dir.path.join("reply.json"), reply.to_string()).unwrap();
        let script = format!(
            "#!/bin/sh\nstate='{}'\nlog=\"$state/log\"\necho \"$*\" >> \"$log\"\ncase \"$1\" in\n  get)\n    if [ \"$2\" = \"anix-sops-bootstrap\" ]; then\n      case \"$*\" in\n        *--password-only*) cat \"$state/payload\" ;;\n        *) [ -f \"$state/added\" ] && cat \"$state/reply.json\" || exit 3 ;;\n      esac\n    else\n      exit 3\n    fi\n    ;;\n  add) cat >/dev/null; : > \"$state/added\" ;;\n  edit) exit 1 ;;\n  sync) ;;\n  *) exit 2 ;;\nesac\n",
            dir.path.display()
        );
        let bin = fake(&dir, "apw", &script);
        let program = bin.to_string_lossy().into_owned();
        let ui = Ui::new(true, false);
        match store_bootstrap(&ui, &program, payload).unwrap() {
            StoredBootstrap::Saved(id) => assert_eq!(id, "new"),
            _ => panic!("the new account item was not saved"),
        }
        let log = fs::read_to_string(dir.path.join("log")).unwrap();
        assert!(
            log.contains("add login https://anix.invalid --username anix-sops-bootstrap --title anix-sops-bootstrap --password-stdin"),
            "{log}"
        );
        assert!(!log.contains("edit"), "{log}");
    }

    #[test]
    fn migration_requires_the_new_payload() {
        let dir = tempdir();
        let script = format!(
            "#!/bin/sh\nstate='{}'\necho \"$*\" >> \"$state/log\"\ncase \"$1\" in\n  get) printf 'other\\n' ;;\n  rm) exit 0 ;;\n  sync) ;;\n  *) exit 2 ;;\nesac\n",
            dir.path.display()
        );
        let bin = fake(&dir, "apw", &script);
        let program = bin.to_string_lossy().into_owned();
        let ui = Ui::new(true, false);
        migrate_legacy_item(&ui, &program, "legacy", "new", "expected").unwrap();
        let log = fs::read_to_string(dir.path.join("log")).unwrap();
        assert!(!log.contains("rm --id legacy"), "{log}");
    }

    #[test]
    fn migration_removes_the_old_id_after_a_match() {
        let dir = tempdir();
        let script = format!(
            "#!/bin/sh\nstate='{}'\necho \"$*\" >> \"$state/log\"\ncase \"$1\" in\n  get) printf 'expected\\n' ;;\n  rm) exit 0 ;;\n  sync) ;;\n  *) exit 2 ;;\nesac\n",
            dir.path.display()
        );
        let bin = fake(&dir, "apw", &script);
        let program = bin.to_string_lossy().into_owned();
        let ui = Ui::new(true, false);
        migrate_legacy_item(&ui, &program, "legacy", "new", "expected").unwrap();
        let log = fs::read_to_string(dir.path.join("log")).unwrap();
        assert!(log.contains("rm --id legacy --yes"), "{log}");
    }
}
