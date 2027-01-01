use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROFILES: [&str; 5] = ["base", "desktop", "remote-desktop", "dev", "t2"];
pub const FEATURES: [&str; 2] = ["gaming", "recovery"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct HostOptions {
    pub host_name: String,
    pub primary_user: String,
    pub ssh_authorized_keys: Vec<String>,
    pub time_zone: String,
    pub state_version: String,
    pub platform: String,
    pub profiles: Vec<String>,
    pub features: Features,
    pub desktop: DesktopOptions,
    pub tailscale: TailscaleOptions,
    pub t2: T2Options,
    pub recovery: RecoveryOptions,
    pub secrets: SecretsOptions,
    pub windows: WindowsOptions,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            host_name: "anix".to_string(),
            primary_user: "anix".to_string(),
            ssh_authorized_keys: Vec::new(),
            time_zone: "UTC".to_string(),
            state_version: "26.11".to_string(),
            platform: "nixos".to_string(),
            profiles: vec!["base".to_string()],
            features: Features::default(),
            desktop: DesktopOptions::default(),
            tailscale: TailscaleOptions::default(),
            t2: T2Options::default(),
            recovery: RecoveryOptions::default(),
            secrets: SecretsOptions::default(),
            windows: WindowsOptions::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Features {
    pub gaming: bool,
    pub recovery: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct DesktopOptions {
    pub autologin: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TailscaleOptions {
    pub auth_mode: String,
    pub store_auth_key: bool,
    pub auth_key_file: Option<String>,
    pub auth_key_secret: String,
}

impl Default for TailscaleOptions {
    fn default() -> Self {
        Self {
            auth_mode: "login".to_string(),
            store_auth_key: false,
            auth_key_file: None,
            auth_key_secret: "tailscale-authkey".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct T2Options {
    pub stay_awake_on_battery: bool,
    #[serde(rename = "enableIGPU")]
    pub enable_igpu: bool,
}

impl Default for T2Options {
    fn default() -> Self {
        Self {
            stay_awake_on_battery: false,
            enable_igpu: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct RecoveryOptions {
    pub initrd_port: u16,
    pub windows_fallback: bool,
}

impl Default for RecoveryOptions {
    fn default() -> Self {
        Self {
            initrd_port: 4597,
            windows_fallback: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SecretsOptions {
    pub present: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct WindowsOptions {
    pub enable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub options: HostOptions,
    pub changed: bool,
    pub notes: Vec<String>,
}

pub fn validate_profile_name(name: &str) -> Result<()> {
    if !PROFILES.contains(&name) {
        bail!(
            "unknown profile {name:?}; valid profiles: {}",
            PROFILES.join(", ")
        );
    }
    Ok(())
}

pub fn validate_feature_name(name: &str) -> Result<()> {
    if !FEATURES.contains(&name) {
        bail!(
            "unknown feature {name:?}; valid features: {}",
            FEATURES.join(", ")
        );
    }
    Ok(())
}

pub fn canonical_profiles(profiles: &[String]) -> Vec<String> {
    let mut ordered = Vec::new();
    for known in PROFILES {
        if profiles.iter().any(|p| p == known) {
            ordered.push(known.to_string());
        }
    }
    let mut unknown: Vec<String> = profiles
        .iter()
        .filter(|p| !PROFILES.contains(&p.as_str()))
        .cloned()
        .collect();
    unknown.sort();
    unknown.dedup();
    ordered.extend(unknown);
    ordered
}

fn normalize_options(options: &HostOptions) -> HostOptions {
    let mut normalized = options.clone();
    normalized.profiles = canonical_profiles(&options.profiles);
    normalized
}

fn ensure_base(profiles: &mut Vec<String>) -> bool {
    if profiles.iter().any(|p| p == "base") {
        false
    } else {
        profiles.push("base".to_string());
        true
    }
}

fn check_invariants(options: &HostOptions) -> Result<()> {
    if !options.profiles.iter().any(|p| p == "base") {
        bail!("base profile is required");
    }
    if options.features.gaming && !options.profiles.iter().any(|p| p == "desktop") {
        bail!("gaming requires the desktop profile; add the desktop profile or disable gaming");
    }
    if options.windows.enable && !options.features.recovery {
        bail!(
            "Windows coexistence requires the recovery feature; enable recovery or disable windows"
        );
    }
    Ok(())
}

pub fn profile_add(options: &HostOptions, name: &str) -> Result<Transition> {
    validate_profile_name(name)?;
    let before = normalize_options(options);
    let mut out = before.clone();
    let mut notes = Vec::new();
    if !out.profiles.iter().any(|p| p == name) {
        out.profiles.push(name.to_string());
    }
    if ensure_base(&mut out.profiles) && name != "base" {
        notes.push("added required profile base".to_string());
    }
    out.profiles = canonical_profiles(&out.profiles);
    check_invariants(&out)?;
    let changed = out != before;
    Ok(Transition {
        options: out,
        changed,
        notes,
    })
}

pub fn profile_remove(options: &HostOptions, name: &str) -> Result<Transition> {
    validate_profile_name(name)?;
    if name == "base" {
        bail!("the base profile is required and cannot be removed");
    }
    let before = normalize_options(options);
    let mut out = before.clone();
    let mut notes = Vec::new();
    if let Some(index) = out.profiles.iter().position(|p| p == name) {
        out.profiles.remove(index);
    }
    if ensure_base(&mut out.profiles) {
        notes.push("added required profile base".to_string());
    }
    out.profiles = canonical_profiles(&out.profiles);
    check_invariants(&out).with_context(|| format!("cannot remove profile {name:?}"))?;
    let changed = out != before;
    Ok(Transition {
        options: out,
        changed,
        notes,
    })
}

pub fn feature_enable(options: &HostOptions, name: &str) -> Result<Transition> {
    validate_feature_name(name)?;
    let before = normalize_options(options);
    let mut out = before.clone();
    let mut notes = Vec::new();
    match name {
        "gaming" => {
            out.features.gaming = true;
            if !out.profiles.iter().any(|p| p == "desktop") {
                out.profiles.push("desktop".to_string());
                notes.push("added profile desktop (required by gaming)".to_string());
            }
        }
        "recovery" => {
            out.features.recovery = true;
        }
        _ => unreachable!("validated feature"),
    }
    if ensure_base(&mut out.profiles) {
        notes.push("added required profile base".to_string());
    }
    out.profiles = canonical_profiles(&out.profiles);
    check_invariants(&out)?;
    let changed = out != before;
    Ok(Transition {
        options: out,
        changed,
        notes,
    })
}

pub fn feature_disable(options: &HostOptions, name: &str) -> Result<Transition> {
    validate_feature_name(name)?;
    let before = normalize_options(options);
    let mut out = before.clone();
    let mut notes = Vec::new();
    match name {
        "gaming" => {
            out.features.gaming = false;
        }
        "recovery" => {
            if out.windows.enable {
                bail!(
                    "cannot disable recovery while windows.enable is true; Windows coexistence requires the recovery feature"
                );
            }
            out.features.recovery = false;
        }
        _ => unreachable!("validated feature"),
    }
    if ensure_base(&mut out.profiles) {
        notes.push("added required profile base".to_string());
    }
    out.profiles = canonical_profiles(&out.profiles);
    check_invariants(&out)?;
    let changed = out != before;
    Ok(Transition {
        options: out,
        changed,
        notes,
    })
}

pub fn enabled_features(options: &HostOptions) -> Vec<String> {
    let mut enabled = Vec::new();
    if options.features.gaming {
        enabled.push("gaming".to_string());
    }
    if options.features.recovery {
        enabled.push("recovery".to_string());
    }
    enabled
}

/// Escape a Rust string for use inside a Nix double-quoted string.
pub fn nix_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '$' if chars.peek() == Some(&'{') => out.push_str("\\$"),
            _ => out.push(c),
        }
    }
    out
}

pub fn nix_string(input: &str) -> String {
    format!("\"{}\"", nix_escape(input))
}

fn nix_bool(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn nix_nullable_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "null",
    }
}

fn nix_nullable_string(value: &Option<String>) -> String {
    match value {
        Some(text) => nix_string(text),
        None => "null".to_string(),
    }
}

fn render_string_list(items: &[String], indent: &str) -> String {
    if items.is_empty() {
        return "[ ]".to_string();
    }
    let child_indent = format!("{indent}  ");
    let mut out = String::from("[\n");
    for item in items {
        out.push_str(&child_indent);
        out.push_str(&nix_string(item));
        out.push('\n');
    }
    out.push_str(indent);
    out.push(']');
    out
}

fn render_secrets_present(present: &BTreeMap<String, Vec<String>>, indent: &str) -> String {
    if present.is_empty() {
        return "{ }".to_string();
    }
    let child_indent = format!("{indent}  ");
    let mut out = String::from("{\n");
    for (feature, secrets) in present {
        out.push_str(&child_indent);
        out.push_str(&nix_string(feature));
        out.push_str(" = ");
        out.push_str(&render_string_list(secrets, &child_indent));
        out.push_str(";\n");
    }
    out.push_str(indent);
    out.push('}');
    out
}

/// Render the complete CLI-managed hosts/<host>.nix module.
pub fn render_host_file(host: &str, options: &HostOptions) -> String {
    let opts = normalize_options(options);
    let mut out = String::new();
    out.push_str("# Generated by anix; do not edit this file by hand.\n");
    out.push_str(&format!(
        "# Managed host configuration for {host}. Local overrides belong in hosts/{host}.custom.nix.\n"
    ));
    out.push_str("{ ... }:\n{\n");
    out.push_str("  anix = {\n");
    out.push_str(&format!(
        "    hostName = {};\n",
        nix_string(&opts.host_name)
    ));
    out.push_str(&format!(
        "    primaryUser = {};\n",
        nix_string(&opts.primary_user)
    ));
    out.push_str(&format!(
        "    sshAuthorizedKeys = {};\n",
        render_string_list(&opts.ssh_authorized_keys, "    ")
    ));
    out.push_str(&format!(
        "    timeZone = {};\n",
        nix_string(&opts.time_zone)
    ));
    out.push_str(&format!(
        "    stateVersion = {};\n",
        nix_string(&opts.state_version)
    ));
    out.push_str(&format!("    platform = {};\n", nix_string(&opts.platform)));
    out.push_str(&format!(
        "    profiles = {};\n",
        render_string_list(&opts.profiles, "    ")
    ));
    out.push_str("    features = {\n");
    out.push_str(&format!(
        "      gaming.enable = {};\n",
        nix_bool(opts.features.gaming)
    ));
    out.push_str(&format!(
        "      recovery.enable = {};\n",
        nix_bool(opts.features.recovery)
    ));
    out.push_str("    };\n");
    out.push_str(&format!(
        "    desktop.autologin = {};\n",
        nix_nullable_bool(opts.desktop.autologin)
    ));
    out.push_str("    tailscale = {\n");
    out.push_str(&format!(
        "      authMode = {};\n",
        nix_string(&opts.tailscale.auth_mode)
    ));
    out.push_str(&format!(
        "      storeAuthKey = {};\n",
        nix_bool(opts.tailscale.store_auth_key)
    ));
    out.push_str(&format!(
        "      authKeyFile = {};\n",
        nix_nullable_string(&opts.tailscale.auth_key_file)
    ));
    out.push_str(&format!(
        "      authKeySecret = {};\n",
        nix_string(&opts.tailscale.auth_key_secret)
    ));
    out.push_str("    };\n");
    out.push_str("    t2 = {\n");
    out.push_str(&format!(
        "      stayAwakeOnBattery = {};\n",
        nix_bool(opts.t2.stay_awake_on_battery)
    ));
    out.push_str(&format!(
        "      enableIGPU = {};\n",
        nix_bool(opts.t2.enable_igpu)
    ));
    out.push_str("    };\n");
    out.push_str("    recovery = {\n");
    out.push_str(&format!(
        "      initrdPort = {};\n",
        opts.recovery.initrd_port
    ));
    out.push_str(&format!(
        "      windowsFallback = {};\n",
        nix_bool(opts.recovery.windows_fallback)
    ));
    out.push_str("    };\n");
    out.push_str(&format!(
        "    secrets.present = {};\n",
        render_secrets_present(&opts.secrets.present, "    ")
    ));
    out.push_str(&format!(
        "    windows.enable = {};\n",
        nix_bool(opts.windows.enable)
    ));
    out.push_str("  };\n");
    out.push_str("}\n");
    out
}

/// Produce a valid unified full-file diff. Deterministic and dependency-free.
pub fn unified_diff(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let old_start = if old_lines.is_empty() { 0 } else { 1 };
    let new_start = if new_lines.is_empty() { 0 } else { 1 };
    let old_header = if old.is_empty() {
        "--- /dev/null".to_string()
    } else {
        format!("--- a/{path}")
    };
    let mut out = String::new();
    out.push_str(&old_header);
    out.push('\n');
    out.push_str(&format!("+++ b/{path}\n"));
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        old_start,
        old_lines.len(),
        new_start,
        new_lines.len()
    ));
    for line in old_lines {
        out.push('-');
        out.push_str(line);
        out.push('\n');
    }
    for line in new_lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn summarize_output(stderr: &[u8], stdout: &[u8]) -> String {
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(stderr),
        String::from_utf8_lossy(stdout)
    );
    let lines: Vec<&str> = combined
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("warning:"))
        .collect();
    if lines.is_empty() {
        return "no error output".to_string();
    }
    let start = lines
        .iter()
        .position(|line| line.starts_with("error:"))
        .unwrap_or(lines.len().saturating_sub(8));
    let tail = &lines[start..];
    let selected = if tail.len() > 12 {
        &tail[tail.len() - 12..]
    } else {
        tail
    };
    selected.join("\n")
}

fn as_object_envelope_error(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    if object.get("ok").and_then(Value::as_bool) == Some(false) {
        let message = object
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| object.get("error").and_then(Value::as_str))
            .unwrap_or("nix eval returned an error envelope");
        return Some(message.to_string());
    }
    if object.get("hostName").is_none() {
        if let Some(error) = object.get("error") {
            if let Some(message) = object.get("message").and_then(Value::as_str) {
                return Some(message.to_string());
            }
            if let Some(text) = error.as_str() {
                return Some(text.to_string());
            }
        }
    }
    None
}

/// Parse anixConfigurations JSON, accepting either direct host options or a
/// small success/error envelope around them.
pub fn parse_host_options_json(raw: &str) -> Result<HostOptions> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("nix eval returned empty output");
    }
    let value: Value =
        serde_json::from_str(trimmed).context("nix eval did not return valid JSON")?;
    if let Some(message) = as_object_envelope_error(&value) {
        bail!("nix eval returned an error envelope: {message}");
    }
    if let Value::Object(object) = &value {
        if object.get("hostName").is_none() {
            for key in ["data", "value", "json", "result"] {
                if let Some(inner) = object.get(key) {
                    if let Some(message) = as_object_envelope_error(inner) {
                        bail!("nix eval returned an error envelope: {message}");
                    }
                    if inner.get("hostName").is_some() {
                        return serde_json::from_value::<HostOptions>(inner.clone()).context(
                            "anixConfigurations JSON does not match the host options schema",
                        );
                    }
                }
            }
        }
    }
    serde_json::from_value::<HostOptions>(value)
        .context("anixConfigurations JSON does not match the host options schema")
}

pub fn read_host_options(root: &Path, host: &str) -> Result<HostOptions> {
    crate::config::validate_host_name(host)?;
    let installable = format!("{}#anixConfigurations.{}.json", root.display(), host);
    let output = Command::new("nix")
        .args(["eval", "--json", &installable])
        .output()
        .map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                anyhow!("nix not found in PATH; cannot evaluate {installable}")
            } else {
                anyhow!("failed to run nix eval for {installable}: {err}")
            }
        })?;
    if !output.status.success() {
        let summary = summarize_output(&output.stderr, &output.stdout);
        bail!("nix eval failed for {installable}: {summary}");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_host_options_json(&stdout)
        .with_context(|| format!("reading host {host:?} from {installable}"))
}

/// Validate rendered Nix syntax with nix eval when nix is available. If nix is
/// not installed, skip validation and let the caller write the file.
pub fn validate_nix_syntax(content: &str) -> Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir();
    let file_name = format!("anix-validate-{}-{nanos}.nix", std::process::id());
    let path = dir.join(&file_name);
    fs::write(&path, content)
        .with_context(|| format!("writing temporary validation file {}", path.display()))?;
    let expression = format!("builtins.isFunction (import ./{file_name})");
    let output = Command::new("nix")
        .args(["eval", "--json", "--impure", "--expr", &expression])
        .current_dir(&dir)
        .output();
    let _ = fs::remove_file(&path);
    match output {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(anyhow!("failed to run nix eval validation: {err}")),
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => {
            let summary = summarize_output(&output.stderr, &output.stdout);
            bail!("rendered host file failed nix eval validation: {summary}");
        }
    }
}

pub fn write_host_file_atomic(root: &Path, host: &str, content: &str) -> Result<PathBuf> {
    let hosts_dir = root.join("hosts");
    fs::create_dir_all(&hosts_dir).with_context(|| format!("creating {}", hosts_dir.display()))?;
    let target = hosts_dir.join(format!("{host}.nix"));
    let temp = hosts_dir.join(format!(".{host}.nix.tmp-{}", std::process::id()));
    fs::write(&temp, content)
        .with_context(|| format!("writing temporary host file {}", temp.display()))?;
    if let Err(err) = fs::rename(&temp, &target) {
        let _ = fs::remove_file(&temp);
        return Err(err)
            .with_context(|| format!("replacing managed host file {}", target.display()));
    }
    Ok(target)
}

fn run_git(root: &Path, args: &[&str]) -> Result<std::process::Output> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                anyhow!(
                    "git not found in PATH; install git to auto-commit changes in {}",
                    root.display()
                )
            } else {
                anyhow!("failed to run git in {}: {err}", root.display())
            }
        })
}

pub fn ensure_git_ready(root: &Path) -> Result<()> {
    let output = run_git(root, &["rev-parse", "--is-inside-work-tree"])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || stdout.trim() != "true" {
        bail!(
            "{} is not a git repository; initialize it with `git -C {} init` and configure a git identity before changing host configuration",
            root.display(),
            root.display()
        );
    }
    for key in ["user.name", "user.email"] {
        let output = run_git(root, &["config", "--get", key])?;
        let value = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || value.trim().is_empty() {
            bail!(
                "git identity is not configured for {}: `{key}` is missing; run `git -C {} config {key} ...`",
                root.display(),
                root.display()
            );
        }
    }
    Ok(())
}

pub fn commit_host_file(root: &Path, host: &str, message: &str) -> Result<Option<String>> {
    let relative = format!("hosts/{host}.nix");
    let add = run_git(root, &["add", &relative])?;
    if !add.status.success() {
        let summary = summarize_output(&add.stderr, &add.stdout);
        bail!("git add {relative} failed in {}: {summary}", root.display());
    }
    let commit = run_git(root, &["commit", "-m", message, "--", &relative])?;
    if !commit.status.success() {
        let summary = summarize_output(&commit.stderr, &commit.stdout);
        bail!(
            "git commit failed in {}: {summary}; {relative} was written but not committed",
            root.display()
        );
    }
    let rev = run_git(root, &["rev-parse", "--short", "HEAD"])
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|rev| !rev.is_empty());
    Ok(rev)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_options() -> HostOptions {
        HostOptions {
            host_name: "example".to_string(),
            primary_user: "alice".to_string(),
            ssh_authorized_keys: vec!["ssh-ed25519 AAAA example".to_string()],
            time_zone: "Europe/Amsterdam".to_string(),
            state_version: "26.11".to_string(),
            platform: "nixos".to_string(),
            profiles: vec!["base".to_string()],
            ..HostOptions::default()
        }
    }

    #[test]
    fn profile_and_feature_names_are_validated() {
        for name in PROFILES {
            assert!(validate_profile_name(name).is_ok());
        }
        for name in FEATURES {
            assert!(validate_feature_name(name).is_ok());
        }
        assert!(validate_profile_name("nope").is_err());
        assert!(validate_profile_name("desktop; rm").is_err());
        assert!(validate_feature_name("gaming ").is_err());
        assert!(validate_feature_name("secrets").is_err());
    }

    #[test]
    fn profile_add_and_remove_respect_invariants() {
        let options = base_options();
        let added = profile_add(&options, "dev").unwrap();
        assert!(added.changed);
        assert_eq!(added.options.profiles, vec!["base", "dev"]);

        let noop = profile_add(&added.options, "dev").unwrap();
        assert!(!noop.changed);

        assert!(profile_remove(&options, "base").is_err());

        let removed = profile_remove(&added.options, "dev").unwrap();
        assert!(removed.changed);
        assert_eq!(removed.options.profiles, vec!["base"]);
    }

    #[test]
    fn enabling_gaming_adds_desktop_and_removing_desktop_is_rejected() {
        let options = base_options();
        let enabled = feature_enable(&options, "gaming").unwrap();
        assert!(enabled.options.features.gaming);
        assert!(enabled.options.profiles.contains(&"desktop".to_string()));
        assert!(!enabled.notes.is_empty());

        let err = profile_remove(&enabled.options, "desktop").unwrap_err();
        assert!(format!("{err:#}").contains("gaming requires the desktop profile"));

        let disabled = feature_disable(&enabled.options, "gaming").unwrap();
        assert!(!disabled.options.features.gaming);
        assert_eq!(disabled.options.profiles, vec!["base", "desktop"]);
        let removed = profile_remove(&disabled.options, "desktop").unwrap();
        assert_eq!(removed.options.profiles, vec!["base"]);
    }

    #[test]
    fn windows_coexistence_requires_recovery() {
        let mut options = base_options();
        options.windows.enable = true;
        assert!(profile_add(&options, "dev").is_err());

        let enabled = feature_enable(&options, "recovery").unwrap();
        assert!(enabled.options.features.recovery);
        assert!(profile_add(&enabled.options, "dev").is_ok());

        let err = feature_disable(&enabled.options, "recovery").unwrap_err();
        assert!(format!("{err:#}").contains("windows.enable"));
    }

    #[test]
    fn nix_escaping_handles_special_sequences() {
        assert_eq!(
            nix_escape("a\"b\\c\n\t\r${x}"),
            "a\\\"b\\\\c\\n\\t\\r\\${x}"
        );
        assert_eq!(nix_escape("plain"), "plain");
        assert_eq!(nix_string("plain"), "\"plain\"");
    }

    #[test]
    fn render_is_deterministic_and_contains_all_fields() {
        let mut options = base_options();
        options.profiles = vec!["dev".to_string(), "desktop".to_string(), "base".to_string()];
        options.features.gaming = true;
        options.desktop.autologin = Some(false);
        options.tailscale.auth_key_file = Some("/run/secrets/ts".to_string());
        options.t2.enable_igpu = false;
        options.recovery.initrd_port = 5000;
        options.secrets.present.insert(
            "dev".to_string(),
            vec!["APIFY_TOKEN".to_string(), "HCLI_API_KEY".to_string()],
        );
        options.windows.enable = true;

        let rendered = render_host_file("example", &options);
        assert_eq!(rendered, render_host_file("example", &options));
        assert!(rendered.starts_with("# Generated by anix; do not edit this file by hand.\n"));
        for needle in [
            "hostName = \"example\";",
            "primaryUser = \"alice\";",
            "sshAuthorizedKeys = [",
            "timeZone = \"Europe/Amsterdam\";",
            "stateVersion = \"26.11\";",
            "platform = \"nixos\";",
            "profiles = [\n      \"base\"\n      \"desktop\"\n      \"dev\"\n    ];",
            "gaming.enable = true;",
            "recovery.enable = false;",
            "desktop.autologin = false;",
            "authMode = \"login\";",
            "storeAuthKey = false;",
            "authKeyFile = \"/run/secrets/ts\";",
            "authKeySecret = \"tailscale-authkey\";",
            "stayAwakeOnBattery = false;",
            "enableIGPU = false;",
            "initrdPort = 5000;",
            "windowsFallback = false;",
            "secrets.present = {",
            "\"dev\" = [",
            "\"APIFY_TOKEN\"",
            "\"HCLI_API_KEY\"",
            "windows.enable = true;",
        ] {
            assert!(
                rendered.contains(needle),
                "missing {needle:?} in:\n{rendered}"
            );
        }
    }

    #[test]
    fn render_escapes_untrusted_strings() {
        let mut options = base_options();
        options.host_name = "bad\"x".to_string();
        options.primary_user = "x\"dollar-${evil}".to_string();
        options.ssh_authorized_keys = vec!["key\n\"quoted\" \\ back".to_string()];
        let rendered = render_host_file("example", &options);
        assert!(rendered.contains("hostName = \"bad\\\"x\";"));
        assert!(rendered.contains("primaryUser = \"x\\\"dollar-\\${evil}\";"));
        assert!(rendered.contains("\"key\\n\\\"quoted\\\" \\\\ back\""));
    }

    #[test]
    fn parse_json_handles_defaults_and_error_envelopes() {
        let minimal = r#"{
            "hostName": "ci-base",
            "primaryUser": "anix",
            "profiles": ["base"],
            "features": {"gaming": false, "recovery": true},
            "windows": {"enable": false}
        }"#;
        let parsed = parse_host_options_json(minimal).unwrap();
        assert_eq!(parsed.host_name, "ci-base");
        assert!(parsed.features.recovery);
        assert_eq!(parsed.time_zone, "UTC");
        assert_eq!(parsed.recovery.initrd_port, 4597);
        assert!(parsed.t2.enable_igpu);

        let envelope = r#"{"ok":false,"error":"eval_error","message":"attribute missing"}"#;
        let err = parse_host_options_json(envelope).unwrap_err();
        assert!(format!("{err:#}").contains("attribute missing"));

        let wrapped = r#"{"ok":true,"data":{"hostName":"wrapped","profiles":["base"]}}"#;
        assert_eq!(
            parse_host_options_json(wrapped).unwrap().host_name,
            "wrapped"
        );

        assert!(parse_host_options_json("not json").is_err());
        assert!(parse_host_options_json("").is_err());
    }

    #[test]
    fn unified_diff_has_headers_and_changes() {
        let old = "line1\nline2\n";
        let new = "line1\nline3\n";
        let diff = unified_diff("hosts/example.nix", old, new);
        assert!(diff.starts_with("--- a/hosts/example.nix\n+++ b/hosts/example.nix\n"));
        assert!(diff.contains("@@ -1,2 +1,2 @@"));
        assert!(diff.contains("-line2"));
        assert!(diff.contains("+line3"));
        assert_eq!(unified_diff("x", old, old), "");
        let created = unified_diff("hosts/new.nix", "", new);
        assert!(created.starts_with("--- /dev/null\n+++ b/hosts/new.nix\n"));
        assert!(created.contains("@@ -0,0 +1,2 @@"));
    }
}
