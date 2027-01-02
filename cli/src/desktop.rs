use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::config;
use crate::host::{self, HostOptions};
use crate::util;

const WEB_CONSOLE_PORT: u16 = 47992;
const HOST_API_PORT: u16 = 47990;
const PASSWORD_PREFIX: &str = "PUNKTFUNK_UI_PASSWORD=";
const PASSWORD_HASH_PREFIX: &str = "PUNKTFUNK_UI_PASSWORD_HASH=";
#[derive(Debug, Clone)]
pub struct DesktopContext {
    pub root: PathBuf,
    pub home: PathBuf,
    pub bin_dir: Option<PathBuf>,
}

impl DesktopContext {
    pub fn current() -> Self {
        let home = env::var("HOME")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/root"));
        Self {
            root: config::config_root(),
            home,
            bin_dir: None,
        }
    }

    fn command(&self, program: &str) -> std::process::Command {
        util::command(program, self.bin_dir.as_deref())
    }

}

fn ensure_remote_desktop(host: &str, options: &HostOptions) -> Result<()> {
    if options
        .profiles
        .iter()
        .any(|profile| profile == "remote-desktop")
    {
        Ok(())
    } else {
        bail!(
            "host {host} does not enable the remote-desktop profile; run anix profile add remote-desktop --yes"
        )
    }
}

fn load_remote_desktop(ctx: &DesktopContext) -> Result<(String, HostOptions)> {
    if !ctx.root.is_dir() {
        bail!(
            "config root {} does not exist; set ANIX_CONFIG_DIR or run anix install first",
            ctx.root.display()
        );
    }
    let host = config::resolve_host_name()?;
    let options = host::read_host_options(&ctx.root, &host)?;
    ensure_remote_desktop(&host, &options)?;
    Ok((host, options))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceStatus {
    pub unit: String,
    pub active: bool,
    pub state: String,
}

fn restart_web_service(ctx: &DesktopContext) -> Result<()> {
    let output = ctx
        .command("systemctl")
        .args(["--user", "restart", "punktfunk-web.service"])
        .output()
        .context("running systemctl --user restart punktfunk-web.service")?;
    if !output.status.success() {
        bail!(
            "failed to restart punktfunk-web.service: {}",
            util::summarize_output(&output.stderr, &output.stdout)
        );
    }
    Ok(())
}

fn query_service(ctx: &DesktopContext, unit: &str) -> ServiceStatus {
    let output = ctx
        .command("systemctl")
        .args(["--user", "is-active", unit])
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            ServiceStatus {
                unit: unit.to_string(),
                active: true,
                state: if text.is_empty() {
                    "active".to_string()
                } else {
                    text
                },
            }
        }
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let state = if !stdout.is_empty() {
                stdout
            } else if !stderr.is_empty() {
                stderr
            } else {
                format!(
                    "inactive (exit {})",
                    output.status.code().unwrap_or_default()
                )
            };
            ServiceStatus {
                unit: unit.to_string(),
                active: false,
                state,
            }
        }
        Err(err) => ServiceStatus {
            unit: unit.to_string(),
            active: false,
            state: format!("unavailable ({err})"),
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasswordStatus {
    pub path: String,
    pub exists: bool,
    pub mode: Option<String>,
    pub private: bool,
    pub non_empty: bool,
    pub has_prefix: bool,
}

fn password_path(ctx: &DesktopContext) -> PathBuf {
    ctx.home.join(".config/punktfunk/web-password")
}

fn inspect_password(path: &Path) -> PasswordStatus {
    match fs::metadata(path) {
        Ok(meta) => {
            let (has_prefix, non_empty) = match fs::read_to_string(path) {
                Ok(content) => {
                    let prefix = [PASSWORD_PREFIX, PASSWORD_HASH_PREFIX]
                        .into_iter()
                        .find(|prefix| content.starts_with(prefix));
                    let has_prefix = prefix.is_some();
                    let value = match prefix {
                        Some(prefix) => &content[prefix.len()..],
                        None => content.as_str(),
                    };
                    (has_prefix, !value.trim().is_empty())
                }
                Err(_) => (false, meta.len() > 0),
            };
            PasswordStatus {
                path: path.display().to_string(),
                exists: true,
                mode: util::mode_string(path),
                private: util::is_private_file(path).unwrap_or(false),
                non_empty,
                has_prefix,
            }
        }
        Err(_) => PasswordStatus {
            path: path.display().to_string(),
            exists: false,
            mode: None,
            private: false,
            non_empty: false,
            has_prefix: false,
        },
    }
}

#[derive(Debug, Serialize)]
struct DesktopStatusReport {
    ok: bool,
    host: String,
    profiles: Vec<String>,
    host_service: ServiceStatus,
    web_service: ServiceStatus,
    services: Vec<ServiceStatus>,
    web_password: PasswordStatus,
    message: String,
}

fn status_report(
    ctx: &DesktopContext,
    host: &str,
    options: &HostOptions,
) -> Result<DesktopStatusReport> {
    ensure_remote_desktop(host, options)?;
    let host_service = query_service(ctx, "punktfunk-host.service");
    let web_service = query_service(ctx, "punktfunk-web.service");
    let services = vec![host_service.clone(), web_service.clone()];
    let web_password = inspect_password(&password_path(ctx));
    let message = format!(
        "punktfunk-host.service: {}, punktfunk-web.service: {}",
        host_service.state, web_service.state
    );
    Ok(DesktopStatusReport {
        ok: true,
        host: host.to_string(),
        profiles: options.profiles.clone(),
        host_service,
        web_service,
        services,
        web_password,
        message,
    })
}

pub fn status(json: bool) -> Result<()> {
    let ctx = DesktopContext::current();
    let (host, options) = load_remote_desktop(&ctx)?;
    let report = status_report(&ctx, &host, &options)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_status_human(&report);
    }
    Ok(())
}

fn print_status_human(report: &DesktopStatusReport) {
    println!("host: {}", report.host);
    for service in &report.services {
        println!(
            "{}: {} ({})",
            service.unit,
            if service.active { "active" } else { "inactive" },
            service.state
        );
    }
    let password = &report.web_password;
    if password.exists {
        println!(
            "web password: present at {} (mode {}, {}, {})",
            password.path,
            password.mode.as_deref().unwrap_or("unknown"),
            if password.non_empty {
                "non-empty"
            } else {
                "empty"
            },
            if password.has_prefix {
                "recognized PUNKTFUNK_UI_PASSWORD= or PUNKTFUNK_UI_PASSWORD_HASH= prefix"
            } else {
                "missing PUNKTFUNK_UI_PASSWORD= or PUNKTFUNK_UI_PASSWORD_HASH= prefix"
            }
        );
    } else {
        println!(
            "web password: missing at {} (use anix desktop password --rotate)",
            password.path
        );
    }
}

#[derive(Debug, Serialize)]
struct DesktopWebReport {
    ok: bool,
    host: String,
    bind: String,
    port: u16,
    host_api_port: u16,
    url: String,
    local_url: String,
    allowed_tcp_ports: Vec<u16>,
    firewall_interface: String,
    open_firewall: bool,
    service: ServiceStatus,
    notes: Vec<String>,
}

fn web_report(ctx: &DesktopContext, host: &str, options: &HostOptions) -> Result<DesktopWebReport> {
    ensure_remote_desktop(host, options)?;
    let port = WEB_CONSOLE_PORT;
    let bind = "0.0.0.0";
    let service = query_service(ctx, "punktfunk-web.service");
    let notes = vec![
        "web console is bound to 0.0.0.0; firewall opens Punktfunk ports only on tailscale0"
            .to_string(),
        format!("web console port: {WEB_CONSOLE_PORT}; host API port: {HOST_API_PORT}"),
        "allowed TCP ports: 47990, 47992, 47993".to_string(),
        "web password is stored in ~/.config/punktfunk/web-password; both PUNKTFUNK_UI_PASSWORD=<value> and PUNKTFUNK_UI_PASSWORD_HASH=<value> prefixes are recognized (never displayed)"
            .to_string(),
    ];
    Ok(DesktopWebReport {
        ok: true,
        host: host.to_string(),
        bind: bind.to_string(),
        port,
        host_api_port: HOST_API_PORT,
        url: format!("https://{host}:{port}/"),
        local_url: format!("https://localhost:{port}/"),
        allowed_tcp_ports: vec![47990, 47992, 47993],
        firewall_interface: "tailscale0".to_string(),
        open_firewall: false,
        service,
        notes,
    })
}

pub fn web(json: bool) -> Result<()> {
    let ctx = DesktopContext::current();
    let (host, options) = load_remote_desktop(&ctx)?;
    let report = web_report(&ctx, &host, &options)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("host: {}", report.host);
        println!("bind: {}:{}", report.bind, report.port);
        println!("url: {}", report.url);
        println!("local url: {}", report.local_url);
        println!(
            "service: {} ({})",
            report.service.unit, report.service.state
        );
        for note in &report.notes {
            println!("note: {note}");
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct PairReport {
    ok: bool,
    command: &'static str,
    host: String,
    dry_run: bool,
    method: &'static str,
    web_console_url: String,
    instructions: Vec<String>,
    message: String,
}

fn pair_inner(
    _ctx: &DesktopContext,
    host: &str,
    options: &HostOptions,
    _json: bool,
    dry_run: bool,
) -> Result<PairReport> {
    ensure_remote_desktop(host, options)?;
    let url = format!("https://{host}:{WEB_CONSOLE_PORT}/");
    let instructions = vec![
        format!("open the Punktfunk web console at {url}"),
        "start pairing from the desktop client (for example Moonlight) and enter the PIN shown by the client into the web console".to_string(),
        "approve the paired client in the web console; no separate Punktfunk pairing CLI command is required".to_string(),
    ];
    let message = if dry_run {
        format!("dry-run: pair through the Punktfunk web console at {url}")
    } else {
        format!("pair through the Punktfunk web console at {url}")
    };
    Ok(PairReport {
        ok: true,
        command: "desktop pair",
        host: host.to_string(),
        dry_run,
        method: "web-console",
        web_console_url: url,
        instructions,
        message,
    })
}

pub fn pair(json: bool, dry_run: bool) -> Result<()> {
    let ctx = DesktopContext::current();
    let (host, options) = load_remote_desktop(&ctx)?;
    let report = pair_inner(&ctx, &host, &options, json, dry_run)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", report.message);
        for instruction in &report.instructions {
            println!("  - {instruction}");
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct PasswordReport {
    ok: bool,
    command: &'static str,
    host: String,
    dry_run: bool,
    rotated: bool,
    path: String,
    exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    private: bool,
    non_empty: bool,
    has_prefix: bool,
    actions: Vec<String>,
    message: String,
}

fn password_inner(
    ctx: &DesktopContext,
    host: &str,
    options: &HostOptions,
    rotate: bool,
    json: bool,
    yes: bool,
    dry_run: bool,
) -> Result<PasswordReport> {
    ensure_remote_desktop(host, options)?;
    let path = password_path(ctx);
    if !rotate {
        let status = inspect_password(&path);
        let message = if status.exists {
            format!(
                "Punktfunk web password is present at {} (value not displayed)",
                status.path
            )
        } else {
            format!(
                "Punktfunk web password is missing at {}; run anix desktop password --rotate",
                status.path
            )
        };
        return Ok(PasswordReport {
            ok: true,
            command: "desktop password",
            host: host.to_string(),
            dry_run,
            rotated: false,
            path: status.path,
            exists: status.exists,
            mode: status.mode,
            private: status.private,
            non_empty: status.non_empty,
            has_prefix: status.has_prefix,
            actions: Vec::new(),
            message,
        });
    }
    if dry_run {
        let current = inspect_password(&path);
        return Ok(PasswordReport {
            ok: true,
            command: "desktop password",
            host: host.to_string(),
            dry_run: true,
            rotated: false,
            path: path.display().to_string(),
            exists: current.exists,
            mode: current.mode,
            private: current.private,
            non_empty: current.non_empty,
            has_prefix: current.has_prefix,
            actions: vec![
                format!(
                    "generate a random web password and write {} as {PASSWORD_PREFIX}<value> with mode 0600 (status also recognizes {PASSWORD_HASH_PREFIX}<value>; value never displayed)",
                    path.display()
                ),
                "restart punktfunk-web.service with systemctl --user restart".to_string(),
            ],
            message: "dry-run: would rotate the Punktfunk web console password and restart punktfunk-web.service"
                .to_string(),
        });
    }
    util::require_confirmation(
        "rotate the Punktfunk web console password",
        json,
        yes,
        dry_run,
    )?;
    let bytes = util::random_bytes(32)?;
    let password = util::hex_encode(&bytes);
    let content = format!("{PASSWORD_PREFIX}{password}\n");
    if let Some(parent) = path.parent() {
        util::create_private_dir(parent)?;
    }
    if path.exists() {
        util::write_private_replace(&path, content.as_bytes())?;
    } else {
        util::write_private_new(&path, content.as_bytes())?;
    }
    restart_web_service(ctx).with_context(|| {
        format!(
            "wrote {} but failed to restart punktfunk-web.service",
            path.display()
        )
    })?;
    let status = inspect_password(&path);
    Ok(PasswordReport {
        ok: true,
        command: "desktop password",
        host: host.to_string(),
        dry_run: false,
        rotated: true,
        path: status.path,
        exists: status.exists,
        mode: status.mode,
        private: status.private,
        non_empty: status.non_empty,
        has_prefix: status.has_prefix,
        actions: vec![
            format!(
                "wrote {} as {PASSWORD_PREFIX}<value> with mode 0600 (value not displayed)",
                path.display()
            ),
            "restarted punktfunk-web.service".to_string(),
        ],
        message: format!(
            "rotated Punktfunk web password at {} and restarted punktfunk-web.service (value not displayed)",
            path.display()
        ),
    })
}

pub fn password(rotate: bool, json: bool, yes: bool, dry_run: bool) -> Result<()> {
    let ctx = DesktopContext::current();
    let (host, options) = load_remote_desktop(&ctx)?;
    let report = password_inner(&ctx, &host, &options, rotate, json, yes, dry_run)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", report.message);
        if !report.rotated {
            if let Some(mode) = &report.mode {
                println!("  mode: {mode}");
            }
        }
        for action in &report.actions {
            println!("  - {action}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Features;
    use std::fs;

    fn make_executable(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        {
            let _ = path;
        }
    }

    fn remote_options() -> HostOptions {
        HostOptions {
            profiles: vec!["base".to_string(), "remote-desktop".to_string()],
            features: Features::default(),
            ..HostOptions::default()
        }
    }

    fn fixture_context(name: &str) -> (DesktopContext, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "anix-desktop-test-{name}-{}",
            util::unique_suffix()
        ));
        let bin = base.join("bin");
        let home = base.join("home");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&home).unwrap();
        (
            DesktopContext {
                root: base.join("root"),
                home,
                bin_dir: Some(bin),
            },
            base,
        )
    }

    #[test]
    fn remote_desktop_profile_is_required() {
        let mut options = HostOptions::default();
        assert!(ensure_remote_desktop("example", &options).is_err());
        options.profiles.push("remote-desktop".to_string());
        assert!(ensure_remote_desktop("example", &options).is_ok());
    }

    #[test]
    fn status_parses_fake_systemctl_and_password_metadata() {
        let (ctx, base) = fixture_context("status");
        let systemctl = ctx.bin_dir.as_ref().unwrap().join("systemctl");
        fs::write(
            &systemctl,
            r#"#!/bin/sh
case "$3" in
  punktfunk-host.service) echo active; exit 0 ;;
  punktfunk-web.service) echo inactive; exit 3 ;;
  *) echo unknown; exit 3 ;;
esac
"#,
        )
        .unwrap();
        make_executable(&systemctl);
        let password = password_path(&ctx);
        fs::create_dir_all(password.parent().unwrap()).unwrap();
        fs::write(&password, "fake-password-value").unwrap();
        util::set_private_permissions(&password).unwrap();
        assert!(!inspect_password(&password).has_prefix);

        fs::write(&password, format!("{PASSWORD_PREFIX}fake-password-value\n")).unwrap();
        util::set_private_permissions(&password).unwrap();
        assert!(inspect_password(&password).has_prefix);

        fs::write(
            &password,
            format!("{PASSWORD_HASH_PREFIX}argon2-hash-value\n"),
        )
        .unwrap();
        util::set_private_permissions(&password).unwrap();
        let hash_status = inspect_password(&password);
        assert!(hash_status.has_prefix);
        assert!(hash_status.non_empty);
        assert!(!serde_json::to_string(&hash_status)
            .unwrap()
            .contains("argon2-hash-value"));

        fs::write(&password, format!("{PASSWORD_PREFIX}fake-password-value\n")).unwrap();
        util::set_private_permissions(&password).unwrap();

        let report = status_report(&ctx, "example", &remote_options()).unwrap();
        assert!(report.host_service.active);
        assert_eq!(report.host_service.state, "active");
        assert!(!report.web_service.active);
        assert_eq!(report.web_service.state, "inactive");
        assert!(report.web_password.exists);
        assert!(report.web_password.private);
        assert!(report.web_password.non_empty);
        assert!(report.web_password.has_prefix);
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("fake-password-value"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn web_info_reports_bind_port_and_urls() {
        let (ctx, base) = fixture_context("web");
        let report = web_report(&ctx, "ci-server", &remote_options()).unwrap();
        assert_eq!(report.bind, "0.0.0.0");
        assert_eq!(report.port, 47992);
        assert_eq!(report.host_api_port, 47990);
        assert_eq!(report.url, "https://ci-server:47992/");
        assert_eq!(report.local_url, "https://localhost:47992/");
        assert_eq!(report.allowed_tcp_ports, vec![47990, 47992, 47993]);
        assert_eq!(report.firewall_interface, "tailscale0");
        assert!(!report.open_firewall);
        assert!(report.notes.iter().any(|note| {
            note.contains("PUNKTFUNK_UI_PASSWORD=<value>")
                && note.contains("PUNKTFUNK_UI_PASSWORD_HASH=<value>")
        }));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn pair_uses_web_console_instructions() {
        let (ctx, base) = fixture_context("pair");
        let options = remote_options();
        let report = pair_inner(&ctx, "example", &options, true, false).unwrap();
        assert!(report.ok);
        assert_eq!(report.method, "web-console");
        assert_eq!(report.web_console_url, "https://example:47992/");
        assert!(report.message.contains("https://example:47992/"));
        assert!(report
            .instructions
            .iter()
            .any(|line| line.contains("web console")));

        let dry = pair_inner(&ctx, "example", &options, true, true).unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.web_console_url, "https://example:47992/");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn password_never_echoes_and_rotates_with_mode_0600() {
        let (ctx, base) = fixture_context("password");
        let options = remote_options();
        let path = password_path(&ctx);
        let restart_log = base.join("restart.log");
        let systemctl = ctx.bin_dir.as_ref().unwrap().join("systemctl");
        fs::write(
            &systemctl,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--user\" ] && [ \"$2\" = \"restart\" ] && [ \"$3\" = \"punktfunk-web.service\" ]; then echo restart > \"{}\" ; exit 0; fi\nexit 1\n",
                restart_log.display()
            ),
        )
        .unwrap();
        make_executable(&systemctl);

        let initial = password_inner(&ctx, "example", &options, false, false, true, false).unwrap();
        assert!(!initial.exists);
        assert!(!initial.has_prefix);
        assert!(!path.exists());

        let dry_status = password_inner(&ctx, "example", &options, false, false, true, true).unwrap();
        assert!(dry_status.dry_run);
        assert!(!dry_status.exists);

        let dry = password_inner(&ctx, "example", &options, true, true, false, true).unwrap();
        assert!(dry.dry_run);
        assert!(!dry.has_prefix);
        assert!(!path.exists());

        let rotated = password_inner(&ctx, "example", &options, true, true, true, false).unwrap();
        assert!(rotated.rotated);
        assert!(rotated.private);
        assert!(rotated.has_prefix);
        assert!(path.is_file());
        assert!(util::is_private_file(&path).unwrap());
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.starts_with(PASSWORD_PREFIX));
        assert!(content.ends_with('\n'));
        let password = content
            .strip_prefix(PASSWORD_PREFIX)
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(password.len(), 64);
        assert!(fs::read_to_string(&restart_log).unwrap().contains("restart"));
        let json = serde_json::to_string(&rotated).unwrap();
        assert!(!json.contains(&password));
        assert!(!json.contains(&content));
        assert!(!rotated.message.contains(&password));

        // Second rotation replaces the value and does not display either one.
        let rotated2 = password_inner(&ctx, "example", &options, true, true, true, false).unwrap();
        let content2 = fs::read_to_string(&path).unwrap();
        let password2 = content2
            .strip_prefix(PASSWORD_PREFIX)
            .unwrap()
            .trim()
            .to_string();
        assert_ne!(password, password2);
        assert!(!serde_json::to_string(&rotated2)
            .unwrap()
            .contains(&password2));

        let status = password_inner(&ctx, "example", &options, false, true, false, false).unwrap();
        assert!(status.exists);
        assert!(status.private);
        assert!(status.has_prefix);
        assert!(!serde_json::to_string(&status).unwrap().contains(&password2));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn password_rotation_reports_restart_failure() {
        let (ctx, base) = fixture_context("password-restart-fail");
        let systemctl = ctx.bin_dir.as_ref().unwrap().join("systemctl");
        fs::write(
            &systemctl,
            "#!/bin/sh\necho restart-boom >&2\nexit 1\n",
        )
        .unwrap();
        make_executable(&systemctl);
        let err = password_inner(
            &ctx,
            "example",
            &remote_options(),
            true,
            true,
            true,
            false,
        )
        .unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("failed to restart punktfunk-web.service"), "{message}");
        assert!(message.contains("restart-boom"), "{message}");
        let _ = fs::remove_dir_all(&base);
    }
}
