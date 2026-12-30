use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::config;
use crate::nix::Nix;
use crate::secrets::Secrets;
use crate::ui::Ui;

const LINUX_PLUGIN_ASSET: &str = "ida_mcp-linux-x64.so";
const LINUX_PLUGIN_SHA256: &str =
    "fff82074f694f12e33ab8ed7c69140a0903f68b78810489283ba7e2490a292aa";
const MACOS_PLUGIN_ASSET: &str = "ida_mcp-macos-universal.dylib";
const MACOS_PLUGIN_SHA256: &str =
    "29d7e6e8a302da7ee43842763ad0ca44b4837a5f13f7e5a596a9261e90c471d1";
const IDA_PLUGIN_URL: &str =
    "https://github.com/0xshlomil/ida-free-mcp/releases/download/v1.1.4";
const IDA_REGISTRATION: &str = "{\n  \"mode\": \"attached\",\n  \"protocol\": \"native\",\n  \"url\": \"http://127.0.0.1:13337/mcp\"\n}\n";
const IDA_FREE_TAG: &str = "ida-free:latest";
const SKILL_FILES: &[&str] = &[
    "SKILL.md",
    "references/connection-and-recovery.md",
    "references/native-and-artifacts.md",
    "references/javascript-applications.md",
    "references/android-applications.md",
    "references/runtime-observation.md",
    "references/evidence-workflows.md",
    "references/environments.md",
    "references/desktop-build.md",
];

#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Report REA, OpenCode wiring, and reverse-engineering tools.
    Status,
    /// Install the IDA Free MCP plugin and write the managed IDA registration.
    Setup(SetupArgs),
    /// Store or rotate the sops hcli-api-key.
    Key,
}

#[derive(Debug, clap::Args)]
pub struct SetupArgs {
    /// Local official IDA Free installer to unpack and inspect. Omit to download it with HCLI.
    #[arg(long, value_name = "PATH")]
    pub ida_installer: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Ok,
    Action,
    Fail,
}

#[derive(Debug, Serialize)]
struct Check {
    id: &'static str,
    status: Status,
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

impl Check {
    fn ok(id: &'static str, summary: impl Into<String>) -> Self {
        Self {
            id,
            status: Status::Ok,
            summary: summary.into(),
            detail: None,
            fix: None,
        }
    }

    fn action(id: &'static str, summary: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            id,
            status: Status::Action,
            summary: summary.into(),
            detail: None,
            fix: Some(fix.into()),
        }
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

#[derive(Debug, Serialize)]
struct Report {
    version: &'static str,
    ok: bool,
    exit_code: u8,
    checks: Vec<Check>,
}

pub fn run(ui: &Ui, args: Args) -> Result<u8> {
    match args.command {
        Command::Status => status(ui),
        Command::Setup(options) => setup(ui, options).map(|()| 0),
        Command::Key => key(ui),
    }
}

fn host() -> &'static str {
    crate::probe::host()
}

fn checkout() -> Option<PathBuf> {
    let cwd = env::current_dir().ok()?;
    config::checkout_root(&cwd)
}

fn require_checkout() -> Result<PathBuf> {
    checkout().context("no anix checkout; run anix install first")
}

fn key(ui: &Ui) -> Result<u8> {
    if crate::install::current_uid() == 0 {
        ui.fail("run as your user, not root");
        ui.hint("sudo would rewrite the encrypted secrets file as root");
        return Ok(1);
    }
    let root = require_checkout()?;
    let host = host();
    let nix = Nix::new(ui, &root, host);
    let secrets = Secrets::new(&nix);
    if ui.dry_run {
        ui.would("prompt for an HCLI API key and store it as hcli-api-key");
        if cfg!(target_os = "macos") {
            ui.would("run the first or normal darwin-rebuild switch");
        } else {
            ui.would(&format!(
                "run sudo nixos-rebuild switch --flake {}#{host}",
                nix.flake()
            ));
        }
        return Ok(0);
    }
    secrets.set_hcli_api_key()?;
    if cfg!(target_os = "macos") {
        if crate::install::switch_mac(ui, &nix)? == crate::install::SwitchOutcome::RebootScheduled {
            ui.ok("stored hcli-api-key; the daemon switch resumes after the reboot");
            return Ok(0);
        }
    } else {
        crate::install::switch_anix(ui, &nix)?;
    }
    ui.ok("stored hcli-api-key and applied the switch");
    Ok(0)
}

fn status(ui: &Ui) -> Result<u8> {
    let checks = inspect();
    let code = exit_code(&checks);
    let report = Report {
        version: env!("CARGO_PKG_VERSION"),
        ok: code == 0,
        exit_code: code,
        checks,
    };
    if ui.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(ui, &report);
    }
    Ok(code)
}

fn exit_code(checks: &[Check]) -> u8 {
    if checks.iter().any(|check| check.status == Status::Fail) {
        1
    } else if checks.iter().any(|check| check.status == Status::Action) {
        3
    } else {
        0
    }
}

fn print_human(ui: &Ui, report: &Report) {
    let rows: Vec<Vec<String>> = report
        .checks
        .iter()
        .map(|check| {
            let status = match check.status {
                Status::Ok => "ok",
                Status::Action => "action",
                Status::Fail => "fail",
            };
            let mut detail = check.summary.clone();
            if let Some(fix) = &check.fix {
                detail.push_str(" - ");
                detail.push_str(fix);
            }
            vec![check.id.to_string(), status.to_string(), detail]
        })
        .collect();
    ui.table(&["Check", "Status", "Detail"], &rows);
}

fn inspect() -> Vec<Check> {
    let home = home_dir();
    let data = data_dir();
    let config = config_home();
    let mut checks = Vec::new();

    checks.push(check_rea());
    checks.push(check_hcli());
    checks.push(check_opencode(&config));
    checks.push(check_skill(&config));
    checks.push(check_single_tool("kuna", "Kuna", "kuna"));
    checks.push(check_tools("ghidra", "Ghidra and JDK", &["ghidra", "java"]));
    let mut core = vec!["rizin", "objdump", "readelf", "nm", "strings", "patchelf"];
    if cfg!(target_os = "linux") {
        core.push("gdb");
    }
    checks.push(check_tools("native-core", "Native analysis core", &core));
    checks.push(check_tools("android", "Android tools", &["jadx", "apktool"]));
    checks.push(check_tools(
        "capture",
        "Network capture tools",
        &["mitmdump", "tshark", "capinfos"],
    ));
    checks.push(check_tools(
        "firmware",
        "Firmware tools",
        &["binwalk", "unblob"],
    ));
    checks.push(check_tools(
        "runtime",
        "Runtime and rewrite tools",
        &["frida", "pwn"],
    ));
    checks.push(check_ida(&home, &data));
    checks
}

fn check_rea() -> Check {
    let Some(path) = find_on_path("rea") else {
        return Check::action(
            "rea",
            "rea binary not found on PATH",
            "run anix rebuild to install the managed REA toolchain",
        );
    };
    let version = ProcessCommand::new(&path)
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|value| !value.is_empty());
    let summary = match version {
        Some(version) => format!("REA {version}"),
        None => "REA installed".to_string(),
    };
    Check::ok("rea", summary).detail(path.display().to_string())
}

fn check_hcli() -> Check {
    let Some(path) = find_on_path("hcli") else {
        return Check::action(
            "hcli",
            "hcli binary not found on PATH",
            "run anix rebuild to install the managed REA toolchain",
        );
    };
    let version = ProcessCommand::new(&path)
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .rsplit("version ")
                .next()
                .map(|version| format!("HCLI {}", version.trim()))
                .unwrap_or_else(|| format!("HCLI {value}"))
        });
    let summary = version.unwrap_or_else(|| "HCLI installed".to_string());
    Check::ok("hcli", summary).detail(path.display().to_string())
}

fn check_opencode(config_home: &Path) -> Check {
    let path = config_home.join("opencode/opencode.json");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            return Check::action(
                "opencode",
                format!("cannot read {}", path.display()),
                "run anix rebuild to install the managed OpenCode config",
            )
            .detail(error.to_string())
        }
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            return Check::action(
                "opencode",
                format!("cannot parse {}", path.display()),
                "repair the managed OpenCode config",
            )
            .detail(error.to_string())
        }
    };
    let registered = value
        .pointer("/mcp/servers/rea")
        .or_else(|| value.pointer("/mcp/rea"))
        .is_some();
    if registered {
        Check::ok("opencode", "REA MCP is registered").detail(path.display().to_string())
    } else {
        Check::action(
            "opencode",
            "REA MCP is missing from the OpenCode config",
            "run anix rebuild to install the managed OpenCode config",
        )
        .detail(path.display().to_string())
    }
}

fn check_skill(config_home: &Path) -> Check {
    let dir = config_home.join("opencode/skills/reverse-engineer-anything");
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Check::action(
                "skill",
                "REA skill directory is a symbolic link",
                "run anix rebuild to install the workflow as real files",
            )
            .detail(dir.display().to_string());
        }
        Ok(metadata) if !metadata.is_dir() => {
            return Check::action(
                "skill",
                "REA skill path is not a directory",
                "run anix rebuild to reinstall the workflow",
            )
            .detail(dir.display().to_string());
        }
        Err(_) => {
            return Check::action(
                "skill",
                "REA workflow skill not found",
                "run anix rebuild to install the managed REA skill",
            )
            .detail(dir.display().to_string());
        }
        Ok(_) => {}
    }
    if let Ok(metadata) = fs::symlink_metadata(dir.join("references")) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Check::action(
                "skill",
                "REA skill references directory is not a real directory",
                "run anix rebuild to install the workflow as real files",
            )
            .detail(dir.join("references").display().to_string());
        }
    }
    let missing: Vec<&str> = SKILL_FILES
        .iter()
        .copied()
        .filter(|rel| {
            !fs::symlink_metadata(dir.join(rel))
                .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
                .unwrap_or(false)
        })
        .collect();
    if missing.is_empty() {
        Check::ok(
            "skill",
            format!("REA workflow skill is installed ({} files)", SKILL_FILES.len()),
        )
        .detail(dir.display().to_string())
    } else {
        Check::action(
            "skill",
            format!("REA skill files missing or linked: {}", missing.join(", ")),
            "run anix rebuild to install the workflow as real files",
        )
        .detail(dir.display().to_string())
    }
}

fn check_single_tool(id: &'static str, label: &str, tool: &str) -> Check {
    match find_on_path(tool) {
        Some(path) => Check::ok(id, format!("{label}: {tool}")).detail(path.display().to_string()),
        None => Check::action(
            id,
            format!("{label}: {tool} not found"),
            "run anix rebuild to install the managed REA toolchain",
        ),
    }
}

fn check_tools(id: &'static str, label: &str, tools: &[&str]) -> Check {
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for tool in tools {
        match find_on_path(tool) {
            Some(path) => found.push(format!("{tool}={}", path.display())),
            None => missing.push(*tool),
        }
    }
    if missing.is_empty() {
        Check::ok(id, format!("{label}: all {} found", found.len())).detail(found.join(", "))
    } else {
        Check::action(
            id,
            format!("{label}: missing {}", missing.join(", ")),
            "run anix rebuild to install the managed REA toolchain",
        )
        .detail(found.join(", "))
    }
}

fn check_ida(home: &Path, data: &Path) -> Check {
    let root = find_ida_root(data, home);
    let config_path = data.join("ida-mcp.json");
    let config_ok = fs::read_to_string(&config_path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some_and(|value| {
            value.get("mode").and_then(|v| v.as_str()) == Some("attached")
                && value.get("protocol").and_then(|v| v.as_str()) == Some("native")
                && value.get("url").and_then(|v| v.as_str())
                    == Some("http://127.0.0.1:13337/mcp")
        });
    let plugin_name = plugin_file_name();
    let plugin_user = home.join(".idapro/plugins").join(plugin_name);
    let plugin_ok = plugin_user.is_file()
        || root
            .as_ref()
            .is_some_and(|root| ida_plugin_dir(root).join(plugin_name).is_file());

    if root.is_some() && config_ok && plugin_ok {
        let mut detail = format!("config={}", config_path.display());
        if let Some(root) = root {
            detail.push_str(&format!("; ida={}", root.display()));
        }
        return Check::ok("ida", "IDA Free, MCP plugin, and registration are present").detail(detail);
    }

    let mut missing = Vec::new();
    if root.is_none() {
        missing.push("IDA Free installation");
    }
    if !config_ok {
        missing.push("IDA MCP registration");
    }
    if !plugin_ok {
        missing.push("IDA MCP plugin");
    }
    Check::action(
        "ida",
        format!("missing {}", missing.join(", ")),
        "run anix rea setup to download IDA Free with HCLI",
    )
    .detail(format!("config={}", config_path.display()))
}

fn setup(ui: &Ui, options: SetupArgs) -> Result<()> {
    let home = home_dir();
    let data = data_dir();
    let plugin_name = plugin_file_name();

    if let Some(installer) = &options.ida_installer {
        if !installer.is_file() {
            bail!("IDA Free installer not found: {}", installer.display());
        }
        install_ida_free(ui, installer, &data)?;
    } else if find_ida_root(&data, &home).is_none() {
        if ui.dry_run {
            let tag = ida_free_download_tag()?;
            ui.would(&format!("download the IDA Free installer with hcli ({tag})"));
            ui.would(&format!(
                "install IDA Free under {}",
                data.join("ida-free").display()
            ));
        } else {
            let installer = download_ida_free_installer(ui, &data)?;
            let result = install_ida_free(ui, &installer, &data);
            let _ = fs::remove_dir_all(ida_download_dir(&data));
            result?;
        }
    }

    let asset = plugin_asset()?;
    let staged = data.join("ida-free-mcp").join(plugin_name);
    if ui.dry_run {
        ui.would(&format!("download and verify {}", asset.url));
        ui.would(&format!("install plugin to {}", staged.display()));
        if let Some(root) = find_ida_root(&data, &home) {
            ui.would(&format!(
                "install plugin to {}",
                ida_plugin_dir(&root).join(plugin_name).display()
            ));
        }
        ui.would(&format!(
            "install plugin to {}",
            home.join(".idapro/plugins").join(plugin_name).display()
        ));
        ui.would(&format!("write {}", data.join("ida-mcp.json").display()));
        ui.ok("dry run complete; no files were changed");
        return Ok(());
    }

    ensure_plugin(ui, &asset, &staged)?;
    let mut targets = vec![home.join(".idapro/plugins")];
    if let Some(root) = find_ida_root(&data, &home) {
        targets.push(ida_plugin_dir(&root));
    }
    for target in targets {
        install_plugin(ui, &staged, &target.join(plugin_name))?;
    }

    let config_path = data.join("ida-mcp.json");
    if write_if_changed(&config_path, IDA_REGISTRATION.as_bytes(), 0o644)? {
        ui.ok(&format!("wrote {}", config_path.display()));
    } else {
        ui.detail(&format!("{} is current", config_path.display()));
    }
    if find_ida_root(&data, &home).is_none() {
        ui.warn("IDA Free is not installed yet; rerun anix rea setup");
    }
    Ok(())
}

fn hcli_platform_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Some("x64linux"),
        ("linux", "aarch64") => Some("armlinux"),
        ("macos", "aarch64") => Some("armmac"),
        ("macos", "x86_64") => Some("x64mac"),
        _ => None,
    }
}

fn hcli_platform() -> Result<&'static str> {
    hcli_platform_for(env::consts::OS, env::consts::ARCH).with_context(|| {
        format!(
            "HCLI has no IDA Free platform tag for {}/{}",
            env::consts::OS,
            env::consts::ARCH
        )
    })
}

fn ida_free_download_tag() -> Result<String> {
    Ok(format!("{IDA_FREE_TAG}:{}", hcli_platform()?))
}

fn ida_download_dir(data: &Path) -> PathBuf {
    data.join("ida-download")
}

fn ida_free_fallback_keys(platform: &str) -> Vec<String> {
    let suffix = match platform {
        "x64linux" => "x64linux.run",
        "armlinux" => "armlinux.run",
        "armmac" => "armmac.app.zip",
        "x64mac" => "x64mac.app.zip",
        _ => return Vec::new(),
    };
    ["9.5", "9.4", "9.3", "9.2"]
        .into_iter()
        .map(|version| {
            let compact = version.replace('.', "");
            format!("release/ida-free/{version}/ida-free-pc_{compact}_{suffix}")
        })
        .collect()
}

fn sops_hcli_api_key(ui: &Ui) -> Option<String> {
    let root = checkout()?;
    let nix = Nix::new(ui, &root, host());
    Secrets::new(&nix).hcli_api_key()
}

fn reset_download_dir(dir: &Path) -> Result<()> {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))
}

fn download_ida_free_installer(ui: &Ui, data: &Path) -> Result<PathBuf> {
    let hcli = find_on_path("hcli").context(
        "hcli binary not found on PATH; run anix rebuild to install the managed REA toolchain",
    )?;
    let platform = hcli_platform()?;
    let tag = ida_free_download_tag()?;
    let dir = ida_download_dir(data);
    let explicit_env = env::var_os("HCLI_API_KEY").is_some();
    let sops_key = if explicit_env {
        None
    } else {
        sops_hcli_api_key(ui)
    };
    reset_download_dir(&dir)?;
    ui.detail(&format!("downloading {tag} with HCLI"));

    let mut keys = vec![tag];
    keys.extend(ida_free_fallback_keys(platform));
    let mut last_error = None;
    for key in keys {
        match download_with_retry(&hcli, &key, &dir, sops_key.as_deref()) {
            Ok(path) => return Ok(path),
            Err(error) if hcli_needs_auth(&error.to_string()) => return Err(error),
            Err(error) => last_error = Some(error),
        }
    }
    let _ = fs::remove_dir_all(&dir);
    match last_error {
        Some(error) => Err(error),
        None => bail!("could not download an IDA Free installer for {platform}"),
    }
}

fn download_with_retry(
    hcli: &Path,
    tag: &str,
    dir: &Path,
    sops_key: Option<&str>,
) -> Result<PathBuf> {
    reset_download_dir(dir)?;
    match run_hcli_download(hcli, tag, dir, sops_key) {
        Ok(path) => Ok(path),
        Err(error) if hcli_needs_auth(&error.to_string()) => {
            if sops_key.is_none() {
                let _ = fs::remove_dir_all(dir);
                return Err(error);
            }
            // A stale or revoked sops key must not hide a valid hcli login.
            // Pass an explicit empty value: if the variable were unset, the
            // managed hcli wrapper would inject /run/secrets/hcli-api-key
            // again. An empty caller-set value makes the wrapper skip the
            // secret, and hcli treats empty as unset for its stored login.
            reset_download_dir(dir)?;
            match run_hcli_download(hcli, tag, dir, Some("")) {
                Ok(path) => Ok(path),
                Err(_) => {
                    let _ = fs::remove_dir_all(dir);
                    Err(error)
                }
            }
        }
        Err(error) => {
            let _ = fs::remove_dir_all(dir);
            Err(error)
        }
    }
}

/// Linux returns `ETXTBSY` when a script is executed while another thread or
/// process still has it open for writing. The test scripts and managed
/// adapters are written and executed concurrently, so retry that transient
/// error a few times; every other error returns immediately.
fn retry_executable_busy<T>(mut run: impl FnMut() -> Result<T>) -> Result<T> {
    const ATTEMPTS: u32 = 6;
    let mut delay = Duration::from_millis(10);
    for attempt in 1..=ATTEMPTS {
        match run() {
            Err(error) if is_executable_busy(&error) && attempt < ATTEMPTS => {
                std::thread::sleep(delay);
                delay = delay.saturating_mul(2);
            }
            result => return result,
        }
    }
    unreachable!("the loop returns on the last attempt")
}

fn is_executable_busy(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .any(|error| {
            error.kind() == io::ErrorKind::ExecutableFileBusy
                || error.raw_os_error() == Some(26)
        })
}

fn run_hcli_download(
    hcli: &Path,
    tag: &str,
    dir: &Path,
    api_key: Option<&str>,
) -> Result<PathBuf> {
    let mut command = ProcessCommand::new(hcli);
    command
        .env("HCLI_DISABLE_UPDATES", "1")
        .args(["--disable-updates", "download", "--output-dir"])
        .arg(dir)
        .arg(tag)
        .stdin(Stdio::null());
    if let Some(key) = api_key {
        command.env("HCLI_API_KEY", key);
    }
    let output = retry_executable_busy(|| {
        command
            .output()
            .with_context(|| format!("could not run {}", hcli.display()))
    })?;
    let detail = combined_output(&output.stdout, &output.stderr);
    if !output.status.success() {
        if hcli_needs_auth(&detail) {
            bail!(
                "HCLI is not logged in or cannot authenticate; run `anix rea key` to replace the stored key, run `hcli login`, or create an API key at https://my.hex-rays.com and set `HCLI_API_KEY`, then rerun `anix rea setup`: {detail}"
            );
        }
        bail!("HCLI could not download {tag}: {detail}");
    }
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("could not read {}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_file()
                && !path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with('.'))
        })
        .collect();
    files.sort();
    match files.len() {
        1 => Ok(files.remove(0)),
        0 => {
            let suffix = if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            };
            bail!("HCLI did not download an IDA Free installer for {tag}{suffix}");
        }
        _ => bail!(
            "HCLI downloaded more than one IDA Free installer for {tag} into {}",
            dir.display()
        ),
    }
}

fn combined_output(stdout: &[u8], stderr: &[u8]) -> String {
    [
        String::from_utf8_lossy(stderr).trim().to_string(),
        String::from_utf8_lossy(stdout).trim().to_string(),
    ]
    .into_iter()
    .filter(|text| !text.is_empty())
    .collect::<Vec<_>>()
    .join("\n")
}

fn hcli_needs_auth(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "not logged in",
        "not authenticated",
        "authentication failed",
        "unauthorized",
        "credentials",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

struct PluginAsset {
    url: String,
    sha256: &'static str,
}

fn plugin_asset() -> Result<PluginAsset> {
    let (asset, sha256) = if cfg!(target_os = "macos") {
        (MACOS_PLUGIN_ASSET, MACOS_PLUGIN_SHA256)
    } else if cfg!(target_os = "linux") {
        (LINUX_PLUGIN_ASSET, LINUX_PLUGIN_SHA256)
    } else {
        bail!("REA setup supports Linux and macOS hosts");
    };
    Ok(PluginAsset {
        url: format!("{IDA_PLUGIN_URL}/{asset}"),
        sha256,
    })
}

fn plugin_file_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "ida_mcp.dylib"
    } else {
        "ida_mcp.so"
    }
}

fn ensure_plugin(ui: &Ui, asset: &PluginAsset, staged: &Path) -> Result<()> {
    if let Ok(bytes) = fs::read(staged) {
        if sha256_bytes(&bytes)? == asset.sha256 {
            ui.detail(&format!("{} is current", staged.display()));
            return Ok(());
        }
    }
    let parent = staged.parent().context("plugin destination has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    let tmp = parent.join(format!(".ida_mcp.download.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let output = ProcessCommand::new("curl")
        .args([
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--output",
        ])
        .arg(&tmp)
        .arg(&asset.url)
        .output()
        .context("could not run curl to download the IDA MCP plugin")?;
    if !output.status.success() {
        let _ = fs::remove_file(&tmp);
        bail!(
            "could not download {}: {}",
            asset.url,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let bytes = fs::read(&tmp).with_context(|| format!("could not read {}", tmp.display()))?;
    let actual = sha256_bytes(&bytes)?;
    if actual != asset.sha256 {
        let _ = fs::remove_file(&tmp);
        bail!(
            "IDA MCP plugin checksum mismatch: expected {}, got {actual}",
            asset.sha256
        );
    }
    set_mode(&tmp, 0o755)?;
    fs::rename(&tmp, staged).with_context(|| format!("could not install {}", staged.display()))?;
    ui.ok(&format!("downloaded and verified {}", staged.display()));
    Ok(())
}

fn install_plugin(ui: &Ui, source: &Path, destination: &Path) -> Result<()> {
    let parent = destination
        .parent()
        .context("plugin destination has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    let bytes = fs::read(source).with_context(|| format!("could not read {}", source.display()))?;
    if write_if_changed(destination, &bytes, 0o755)? {
        ui.ok(&format!("installed IDA MCP plugin at {}", destination.display()));
    } else {
        ui.detail(&format!("{} is current", destination.display()));
    }
    Ok(())
}

fn install_ida_free(ui: &Ui, installer: &Path, data: &Path) -> Result<()> {
    let destination = data.join("ida-free");
    let kind = installer_kind(installer).with_context(|| {
        format!(
            "unsupported IDA Free installer type: {}",
            installer.display()
        )
    })?;
    if ui.dry_run {
        ui.would(&format!(
            "install IDA Free from {} into {}",
            installer.display(),
            destination.display()
        ));
        return Ok(());
    }
    fs::create_dir_all(&destination)
        .with_context(|| format!("could not create {}", destination.display()))?;

    match kind {
        InstallerKind::Deb => {
            require_tool("dpkg-deb")?;
            run_os("dpkg-deb", &[OsStr::new("-x"), installer.as_os_str(), destination.as_os_str()])
                .context("could not unpack the IDA Free .deb installer")?;
        }
        InstallerKind::Tar => {
            require_tool("tar")?;
            run_os(
                "tar",
                &[
                    OsStr::new("-xf"),
                    installer.as_os_str(),
                    OsStr::new("-C"),
                    destination.as_os_str(),
                ],
            )
            .context("could not unpack the IDA Free archive")?;
        }
        InstallerKind::Zip => {
            if cfg!(target_os = "macos") {
                require_tool("ditto")?;
                run_os(
                    "ditto",
                    &[
                        OsStr::new("-x"),
                        OsStr::new("-k"),
                        installer.as_os_str(),
                        destination.as_os_str(),
                    ],
                )
                .context("could not unpack the IDA Free archive")?;
            } else {
                require_tool("unzip")?;
                run_os(
                    "unzip",
                    &[
                        OsStr::new("-q"),
                        OsStr::new("-o"),
                        installer.as_os_str(),
                        OsStr::new("-d"),
                        destination.as_os_str(),
                    ],
                )
                .context("could not unpack the IDA Free archive")?;
            }
        }
        InstallerKind::Dmg => {
            install_dmg(installer, &destination)?;
        }
        InstallerKind::Pkg => {
            if !cfg!(target_os = "macos") {
                bail!("IDA Free .pkg installers are macOS-only");
            }
            require_tool("pkgutil")?;
            let expanded = data.join("ida-pkg");
            let _ = fs::remove_dir_all(&expanded);
            fs::create_dir_all(&expanded)?;
            run_os(
                "pkgutil",
                &[
                    OsStr::new("--expand-full"),
                    installer.as_os_str(),
                    expanded.as_os_str(),
                ],
            )
            .context("could not expand the IDA Free .pkg installer")?;
            let app = find_app(&expanded)
                .context("no IDA Free application was found in the package")?;
            fs::create_dir_all(&destination)?;
            copy_dir(&app, &destination.join("IDA Free.app"))?;
        }
        InstallerKind::Shell => {
            let local = data.join(".ida-installer.run");
            fs::copy(installer, &local)
                .with_context(|| format!("could not copy {}", installer.display()))?;
            set_mode(&local, 0o700)?;
            let output = ProcessCommand::new(&local)
                .args(["--mode", "unattended", "--prefix"])
                .arg(&destination)
                .output()
                .context("could not run the IDA Free installer")?;
            let _ = fs::remove_file(&local);
            if !output.status.success() {
                bail!(
                    "IDA Free installer failed ({}); install it manually or unpack an archive form: {}",
                    output.status,
                    combined_output(&output.stdout, &output.stderr)
                );
            }
        }
    }

    if find_ida_root(data, &home_dir()).is_none() {
        bail!(
            "IDA Free files were not found after installing {}; check the installer or use an archive installer",
            installer.display()
        );
    }
    ui.ok(&format!("installed IDA Free under {}", destination.display()));
    Ok(())
}

fn install_dmg(installer: &Path, destination: &Path) -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("IDA Free .dmg installers are macOS-only");
    }
    require_tool("hdiutil")?;
    require_tool("ditto")?;
    let mount = destination
        .parent()
        .context("destination has no parent")?
        .join("ida-mount");
    let _ = fs::remove_dir_all(&mount);
    fs::create_dir_all(&mount)?;
    if let Err(error) = run_os(
        "hdiutil",
        &[
            OsStr::new("attach"),
            OsStr::new("-nobrowse"),
            OsStr::new("-readonly"),
            OsStr::new("-mountpoint"),
            mount.as_os_str(),
            installer.as_os_str(),
        ],
    ) {
        let _ = fs::remove_dir_all(&mount);
        return Err(error).context("could not mount the IDA Free disk image");
    }
    let result = (|| -> Result<()> {
        let app = find_app(&mount).context("no IDA Free application was found in the disk image")?;
        copy_dir(&app, &destination.join("IDA Free.app"))?;
        Ok(())
    })();
    let _ = run_os("hdiutil", &[OsStr::new("detach"), OsStr::new("-quiet"), mount.as_os_str()]);
    let _ = fs::remove_dir_all(&mount);
    result
}

fn copy_dir(source: &Path, destination: &Path) -> Result<()> {
    if cfg!(target_os = "macos") {
        run_os(
            "ditto",
            &[source.as_os_str(), destination.as_os_str()],
        )
        .with_context(|| format!("could not copy {} to {}", source.display(), destination.display()))?;
        return Ok(());
    }
    let status = ProcessCommand::new("cp")
        .arg("-a")
        .arg(source)
        .arg(destination)
        .status()
        .context("could not run cp")?;
    if !status.success() {
        bail!("could not copy {} to {}", source.display(), destination.display());
    }
    Ok(())
}

fn installer_kind(path: &Path) -> Option<InstallerKind> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".tar.gz")
        || name.ends_with(".tgz")
        || name.ends_with(".tar.xz")
        || name.ends_with(".tar.bz2")
        || name.ends_with(".tar")
    {
        return Some(InstallerKind::Tar);
    }
    match path.extension()?.to_string_lossy().to_ascii_lowercase().as_str() {
        "deb" => Some(InstallerKind::Deb),
        "zip" => Some(InstallerKind::Zip),
        "dmg" => Some(InstallerKind::Dmg),
        "pkg" => Some(InstallerKind::Pkg),
        "run" | "sh" => Some(InstallerKind::Shell),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallerKind {
    Deb,
    Tar,
    Zip,
    Dmg,
    Pkg,
    Shell,
}

fn managed_ida_root(data: &Path) -> Option<PathBuf> {
    let managed = data.join("ida-free");
    if let Some(app) = find_app(&managed) {
        return Some(app);
    }
    find_ida_binary_dir(&managed, 0)
}

fn find_ida_root(data: &Path, home: &Path) -> Option<PathBuf> {
    if let Some(root) = managed_ida_root(data) {
        return Some(root);
    }
    if cfg!(target_os = "macos") {
        for directory in [PathBuf::from("/Applications"), home.join("Applications")] {
            if let Some(app) = find_ida_app_in(&directory) {
                return Some(app);
            }
        }
    }
    if cfg!(target_os = "linux") {
        if let Ok(entries) = fs::read_dir(home) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if path.is_dir() && (name.starts_with("ida-free") || name.starts_with("idafree")) {
                    if let Some(root) = find_ida_binary_dir(&path, 0) {
                        return Some(root);
                    }
                }
            }
        }
    }
    None
}

fn find_ida_app_in(directory: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(directory).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if path.is_dir() && name.ends_with(".app") && name.contains("ida") && name.contains("free") {
            return Some(path);
        }
    }
    None
}

fn find_app(root: &Path) -> Option<PathBuf> {
    find_app_depth(root, 0)
}

fn find_app_depth(directory: &Path, depth: u8) -> Option<PathBuf> {
    if depth > 4 || !directory.is_dir() {
        return None;
    }
    if directory
        .extension()
        .is_some_and(|ext| ext == "app")
    {
        return Some(directory.to_path_buf());
    }
    let entries = fs::read_dir(directory).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_app_depth(&path, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_ida_binary_dir(directory: &Path, depth: u8) -> Option<PathBuf> {
    if depth > 4 || !directory.is_dir() {
        return None;
    }
    let entries = fs::read_dir(directory).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if path.is_file() && matches!(name.as_str(), "ida" | "ida64" | "idat" | "idat64") {
            return Some(directory.to_path_buf());
        }
        if path.is_dir() {
            if let Some(found) = find_ida_binary_dir(&path, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

fn ida_plugin_dir(root: &Path) -> PathBuf {
    if root.extension().is_some_and(|ext| ext == "app") {
        root.join("Contents/MacOS/plugins")
    } else {
        root.join("plugins")
    }
}

fn write_if_changed(path: &Path, bytes: &[u8], mode: u32) -> Result<bool> {
    if fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(false);
    }
    let parent = path.parent().context("managed file has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    let tmp = parent.join(format!(
        ".{}.tmp.{}",
        path.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "rea".to_string()),
        std::process::id()
    ));
    fs::write(&tmp, bytes).with_context(|| format!("could not write {}", tmp.display()))?;
    set_mode(&tmp, mode)?;
    fs::rename(&tmp, path).with_context(|| format!("could not replace {}", path.display()))?;
    Ok(true)
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(mode);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

fn sha256_bytes(bytes: &[u8]) -> Result<String> {
    use std::io::Write;
    use std::process::Stdio;
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("shasum", &["-a", "256"]), ("sha256sum", &[])]
    } else {
        &[("sha256sum", &[]), ("shasum", &["-a", "256"])]
    };
    for (program, args) in candidates {
        let Ok(mut child) = ProcessCommand::new(program)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(bytes);
        }
        let Ok(output) = child.wait_with_output() else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        if let Some(hash) = String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .next()
        {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    bail!("could not compute SHA256; install sha256sum or shasum")
}

fn require_tool(program: &str) -> Result<()> {
    if find_on_path(program).is_some() {
        Ok(())
    } else {
        bail!("required host tool not found on PATH: {program}")
    }
}

fn run_os(program: &str, args: &[&OsStr]) -> Result<()> {
    let output = ProcessCommand::new(program)
        .args(args)
        .output()
        .with_context(|| format!("could not run {program}"))?;
    if !output.status.success() {
        bail!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for directory in env::split_paths(&path) {
        let candidate = directory.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn xdg_dir(variable: &str, fallback: &str) -> PathBuf {
    match env::var_os(variable) {
        Some(value) if Path::new(&value).is_absolute() => PathBuf::from(value),
        _ => home_dir().join(fallback),
    }
}

fn data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share").join("anix/rea")
}

fn config_home() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooses_the_platform_plugin_asset() {
        let asset = plugin_asset().unwrap();
        if cfg!(target_os = "macos") {
            assert!(asset.url.ends_with(MACOS_PLUGIN_ASSET));
            assert_eq!(asset.sha256, MACOS_PLUGIN_SHA256);
        } else {
            assert!(asset.url.ends_with(LINUX_PLUGIN_ASSET));
            assert_eq!(asset.sha256, LINUX_PLUGIN_SHA256);
        }
    }

    #[test]
    fn recognizes_installer_kinds() {
        assert_eq!(
            installer_kind(Path::new("ida-free_9.1.run")),
            Some(InstallerKind::Shell)
        );
        assert_eq!(
            installer_kind(Path::new("ida-free.deb")),
            Some(InstallerKind::Deb)
        );
        assert_eq!(
            installer_kind(Path::new("ida-free.tar.gz")),
            Some(InstallerKind::Tar)
        );
        assert_eq!(
            installer_kind(Path::new("ida-free.dmg")),
            Some(InstallerKind::Dmg)
        );
        assert_eq!(
            installer_kind(Path::new("ida-free.pkg")),
            Some(InstallerKind::Pkg)
        );
        assert_eq!(
            installer_kind(Path::new("ida-free.zip")),
            Some(InstallerKind::Zip)
        );
        assert_eq!(
            installer_kind(Path::new("ida-free-pc_94_x64linux.run")),
            Some(InstallerKind::Shell)
        );
        assert_eq!(
            installer_kind(Path::new("ida-free-pc_94_armmac.app.zip")),
            Some(InstallerKind::Zip)
        );
        assert_eq!(installer_kind(Path::new("README")), None);
    }

    #[test]
    fn maps_hosts_to_hcli_platform_tags() {
        assert_eq!(hcli_platform_for("linux", "x86_64"), Some("x64linux"));
        assert_eq!(hcli_platform_for("linux", "aarch64"), Some("armlinux"));
        assert_eq!(hcli_platform_for("macos", "aarch64"), Some("armmac"));
        assert_eq!(hcli_platform_for("macos", "x86_64"), Some("x64mac"));
        assert_eq!(hcli_platform_for("windows", "x86_64"), None);
        assert_eq!(
            ida_free_download_tag().unwrap(),
            format!("ida-free:latest:{}", hcli_platform().unwrap())
        );
    }

    #[test]
    fn executable_busy_errors_are_classified_and_retried() {
        let raw_busy =
            anyhow::Error::from(io::Error::from_raw_os_error(26)).context("could not run hcli");
        assert!(is_executable_busy(&raw_busy));
        let kind_busy =
            anyhow::Error::from(io::Error::from(io::ErrorKind::ExecutableFileBusy))
                .context("could not run hcli");
        assert!(is_executable_busy(&kind_busy));
        let other = anyhow::Error::from(io::Error::from(io::ErrorKind::NotFound))
            .context("could not run hcli");
        assert!(!is_executable_busy(&other));

        let mut attempts = 0;
        let value = retry_executable_busy(|| -> Result<i32> {
            attempts += 1;
            if attempts < 3 {
                Err(io::Error::from_raw_os_error(26)).context("could not run hcli")
            } else {
                Ok(42)
            }
        })
        .unwrap();
        assert_eq!(value, 42);
        assert_eq!(attempts, 3);

        let mut attempts = 0;
        let error = retry_executable_busy(|| -> Result<()> {
            attempts += 1;
            Err(io::Error::from(io::ErrorKind::PermissionDenied)).context("could not run hcli")
        })
        .unwrap_err();
        assert_eq!(attempts, 1);
        assert!(error.to_string().contains("could not run hcli"));
        assert!(error
            .chain()
            .filter_map(|cause| cause.downcast_ref::<io::Error>())
            .any(|error| error.kind() == io::ErrorKind::PermissionDenied));
    }

    #[test]
    fn executable_busy_retry_stops_after_bounded_attempts() {
        let mut attempts = 0;
        let error = retry_executable_busy(|| -> Result<()> {
            attempts += 1;
            Err(io::Error::from_raw_os_error(26)).context("could not run hcli")
        })
        .unwrap_err();
        assert_eq!(attempts, 6);
        assert!(is_executable_busy(&error));
    }

    #[test]
    fn hcli_download_returns_the_single_installer_file() {
        let root = env::temp_dir().join(format!(
            "anix-rea-hcli-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = root.join("downloads");
        fs::create_dir_all(&dir).unwrap();
        let script = root.join("hcli");
        fs::write(
            &script,
            "#!/bin/sh\nset -eu\n[ \"$1\" = \"--disable-updates\" ]\n[ \"$2\" = \"download\" ]\n[ \"$3\" = \"--output-dir\" ]\n[ \"$5\" = \"ida-free:latest:x64linux\" ]\nprintf '#!/bin/sh\\n' > \"$4/ida-free-pc_94_x64linux.run\"\n",
        )
        .unwrap();
        set_mode(&script, 0o755).unwrap();
        let installer =
            run_hcli_download(&script, "ida-free:latest:x64linux", &dir, None).unwrap();
        assert_eq!(
            installer.file_name().unwrap().to_string_lossy(),
            "ida-free-pc_94_x64linux.run"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hcli_download_passes_the_api_key_only_in_the_environment() {
        let root = env::temp_dir().join(format!(
            "anix-rea-hcli-env-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = root.join("downloads");
        fs::create_dir_all(&dir).unwrap();
        let script = root.join("hcli");
        let key = "hrp-secret-key-123456";
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nset -eu\n[ \"$1\" = \"--disable-updates\" ]\n[ \"$2\" = \"download\" ]\n[ \"$3\" = \"--output-dir\" ]\n[ \"$5\" = \"ida-free:latest:x64linux\" ]\n[ \"${{HCLI_API_KEY:-}}\" = \"{key}\" ] || {{ echo 'missing HCLI_API_KEY' >&2; exit 1; }}\ncase \" $* \" in *\"{key}\"*) echo 'key leaked into argv' >&2; exit 1 ;; esac\nprintf '#!/bin/sh\\n' > \"$4/ida-free.run\"\n"
            ),
        )
        .unwrap();
        set_mode(&script, 0o755).unwrap();
        let installer = run_hcli_download(
            &script,
            "ida-free:latest:x64linux",
            &dir,
            Some(key),
        )
        .unwrap();
        assert_eq!(
            installer.file_name().unwrap().to_string_lossy(),
            "ida-free.run"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stale_sops_key_falls_back_to_hcli_login_and_cleans_staging() {
        let root = env::temp_dir().join(format!(
            "anix-rea-hcli-fallback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = root.join("downloads");
        let script = root.join("hcli");
        let key = "hrp-stale-key-123456";
        fs::create_dir_all(&root).unwrap();
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nset -eu\n[ \"$1\" = \"--disable-updates\" ]\n[ \"$2\" = \"download\" ]\n[ \"$3\" = \"--output-dir\" ]\nif [ \"${{HCLI_API_KEY+x}}\" != x ]; then\n  # Simulate the managed wrapper injecting the stored secret when unset.\n  HCLI_API_KEY=\"{key}\"\nfi\nif [ \"$HCLI_API_KEY\" = \"{key}\" ]; then\n  printf 'partial' > \"$4/partial.bin\"\n  echo 'Authentication failed' >&2\n  exit 1\nfi\n[ \"${{HCLI_API_KEY+x}}\" = x ] && [ -z \"$HCLI_API_KEY\" ] || {{ echo 'retry was not set-but-empty' >&2; exit 1; }}\n[ ! -e \"$4/partial.bin\" ] || {{ echo 'stale staging file survived' >&2; exit 1; }}\nprintf '#!/bin/sh\\n' > \"$4/ida-free.run\"\n"
            ),
        )
        .unwrap();
        set_mode(&script, 0o755).unwrap();
        let installer =
            download_with_retry(&script, "ida-free:latest:x64linux", &dir, Some(key)).unwrap();
        assert_eq!(
            installer.file_name().unwrap().to_string_lossy(),
            "ida-free.run"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hcli_download_errors_explain_authentication_and_empty_results() {
        let root = env::temp_dir().join(format!(
            "anix-rea-hcli-error-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = root.join("downloads");
        fs::create_dir_all(&dir).unwrap();
        let denied = root.join("hcli-denied");
        fs::write(
            &denied,
            "#!/bin/sh\nprintf 'You are not logged in. Use hcli login.\\n'\nexit 1\n",
        )
        .unwrap();
        set_mode(&denied, 0o755).unwrap();
        let secret = "hrp-secret-value-123456";
        let error = run_hcli_download(
            &denied,
            "ida-free:latest:x64linux",
            &dir,
            Some(secret),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("not logged in"), "{error}");
        assert!(error.contains("anix rea key"), "{error}");
        assert!(error.contains("hcli login"), "{error}");
        assert!(error.contains("my.hex-rays.com"), "{error}");
        assert!(error.contains("HCLI_API_KEY"), "{error}");
        assert!(!error.contains(secret), "{error}");

        let empty = root.join("hcli-empty");
        fs::write(&empty, "#!/bin/sh\nexit 0\n").unwrap();
        set_mode(&empty, 0o755).unwrap();
        let error = run_hcli_download(&empty, "ida-free:latest:x64linux", &dir, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("did not download"), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ida_registration_is_attached_native_loopback() {
        let value: serde_json::Value = serde_json::from_str(IDA_REGISTRATION).unwrap();
        assert_eq!(value["mode"], "attached");
        assert_eq!(value["protocol"], "native");
        assert_eq!(value["url"], "http://127.0.0.1:13337/mcp");
    }

    #[test]
    fn finds_an_ida_tree_and_its_plugin_directory() {
        let root = env::temp_dir().join(format!(
            "anix-rea-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let install = root.join("ida-free-9.4");
        fs::create_dir_all(&install).unwrap();
        fs::write(install.join("ida64"), b"").unwrap();
        assert_eq!(
            find_ida_binary_dir(&install, 0),
            Some(install.clone())
        );
        assert_eq!(ida_plugin_dir(&install), install.join("plugins"));
        let app = root.join("IDA Free.app");
        fs::create_dir_all(&app).unwrap();
        assert_eq!(ida_plugin_dir(&app), app.join("Contents/MacOS/plugins"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn writes_only_when_content_changes() {
        let root = env::temp_dir().join(format!(
            "anix-rea-write-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = root.join("nested/ida-mcp.json");
        assert!(write_if_changed(&path, IDA_REGISTRATION.as_bytes(), 0o644).unwrap());
        assert!(!write_if_changed(&path, IDA_REGISTRATION.as_bytes(), 0o644).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), IDA_REGISTRATION);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ignores_an_empty_managed_ida_directory() {
        let root = env::temp_dir().join(format!(
            "anix-rea-ida-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let data = root.join("data");
        fs::create_dir_all(data.join("ida-free")).unwrap();
        assert_eq!(managed_ida_root(&data), None);
        fs::write(data.join("ida-free/ida64"), b"").unwrap();
        assert_eq!(managed_ida_root(&data), Some(data.join("ida-free")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skill_check_requires_real_bundled_files() {
        let root = env::temp_dir().join(format!(
            "anix-rea-skill-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let config = root.join("config");
        let skill = config.join("opencode/skills/reverse-engineer-anything");
        fs::create_dir_all(skill.join("references")).unwrap();
        for rel in SKILL_FILES {
            fs::write(skill.join(rel), b"test").unwrap();
        }
        assert_eq!(check_skill(&config).status, Status::Ok);
        fs::remove_file(skill.join("references/desktop-build.md")).unwrap();
        assert_eq!(check_skill(&config).status, Status::Action);
        let other = root.join("broken-config");
        let linked = other.join("opencode/skills/reverse-engineer-anything");
        fs::create_dir_all(linked.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&skill, &linked).unwrap();
        assert_eq!(check_skill(&other).status, Status::Action);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn xdg_dir_uses_an_absolute_override_only() {
        let previous = env::var_os("XDG_DATA_HOME");
        env::set_var("XDG_DATA_HOME", "/tmp/example-data");
        assert_eq!(data_dir(), PathBuf::from("/tmp/example-data/anix/rea"));
        env::set_var("XDG_DATA_HOME", "relative");
        assert!(data_dir().ends_with("anix/rea"));
        match previous {
            Some(value) => env::set_var("XDG_DATA_HOME", value),
            None => env::remove_var("XDG_DATA_HOME"),
        }
    }
}
