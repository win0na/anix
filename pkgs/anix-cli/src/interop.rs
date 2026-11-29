use std::env;
use std::fs;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};

use crate::cli::InteropArgs;
use crate::proc::{self, Mode};
use crate::ui::Ui;

/// Reads the Windows user and whether that token is elevated.
const PROBE: &str = r#"$id=[Security.Principal.WindowsIdentity]::GetCurrent(); $p=New-Object Security.Principal.WindowsPrincipal($id); "$($id.Name) $($p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator))""#;

#[derive(Debug, PartialEq, Eq)]
pub struct Windows {
    pub user: String,
    pub elevated: bool,
}

/// Ask Windows who we are through WSL interop.
///
/// `None` means `powershell.exe` did not run, so interop is off or broken.
pub fn probe() -> Option<Windows> {
    let output = proc::run(
        "powershell.exe",
        &["-NoProfile", "-Command", PROBE],
        Mode::Capture,
    )
    .ok()?;
    if !output.success() {
        return None;
    }
    parse(&output.stdout)
}

fn parse(output: &str) -> Option<Windows> {
    let text = output.trim();
    let mut parts = text.rsplitn(2, char::is_whitespace);
    let elevated = match parts.next()? {
        "True" | "true" => true,
        "False" | "false" => false,
        _ => return None,
    };
    Some(Windows {
        user: parts.next().unwrap_or("").trim().to_string(),
        elevated,
    })
}

pub fn summary(windows: &Windows) -> String {
    let label = if windows.elevated {
        "enabled and elevated"
    } else {
        "enabled, not elevated"
    };
    if windows.user.is_empty() {
        label.to_string()
    } else {
        format!("{label} ({})", windows.user)
    }
}

fn distro() -> String {
    env::var("WSL_DISTRO_NAME").unwrap_or_else(|_| "Ubuntu".to_string())
}

/// Print the state and the fix. Returns 0, 1 when interop is off, or 3 when it
/// runs without an elevated Windows token.
pub fn check(ui: &Ui) -> Result<u8> {
    evaluate(ui, false)
}

pub fn run(ui: &Ui, args: &InteropArgs) -> Result<u8> {
    evaluate(ui, args.fix)
}

fn evaluate(ui: &Ui, fix: bool) -> Result<u8> {
    if !crate::probe::is_wsl() {
        ui.info("not WSL; Windows interop does not apply");
        return Ok(0);
    }

    ui.step("windows interop");
    match probe() {
        Some(windows) if windows.elevated => {
            ui.ok(&summary(&windows));
            Ok(0)
        }
        Some(windows) => {
            ui.fail(&summary(&windows));
            ui.note("Windows interop runs, but SSH cannot raise UAC");
            if fix {
                fix_elevation(ui)?;
            } else {
                ui.note("on Windows, open PowerShell as Administrator and run:");
                ui.note("  wsl --shutdown");
                ui.note(&format!("  wsl -d {}", distro()));
                ui.note("or cache one elevation at the machine (gsudo cache on), then:");
                ui.note(&format!("  gsudo wsl -d {}", distro()));
                ui.note("or run: anix interop --fix");
            }
            Ok(3)
        }
        None => {
            ui.fail("off; powershell.exe did not run");
            if fix {
                apply_fix(ui)?;
            } else {
                ui.note("in Windows, add this to %USERPROFILE%\\.wslconfig:");
                ui.note("  [interop]");
                ui.note("  enabled=true");
                ui.note("  appendWindowsPath=true");
                ui.note("then run `wsl --shutdown` and start the distro again");
                ui.note("or run: anix interop --fix");
            }
            Ok(1)
        }
    }
}

/// Cache one Windows elevation and restart the distro under gsudo.
///
/// A local console can answer the UAC prompt; SSH cannot, so there the command
/// explains the one-time cache and automates the restart after it.
fn fix_elevation(ui: &Ui) -> Result<()> {
    let remote =
        env::var_os("SSH_CONNECTION").is_some() || env::var_os("SSH_TTY").is_some();
    let gsudo = ui
        .capture("gsudo.exe", &["--version"])
        .map(|output| output.success())
        .unwrap_or(false);
    if !gsudo {
        ui.note("gsudo is not installed on Windows");
        ui.note("at the machine: winget install gerardog.gsudo");
        ui.note("then run `gsudo cache on`, and rerun: anix interop --fix");
        return Ok(());
    }
    if remote {
        ui.note("UAC cannot be shown over SSH");
        ui.note("at the machine, run `gsudo cache on` once");
        ui.note("then rerun `anix interop --fix`; it restarts the distro under gsudo");
        return Ok(());
    }
    let cached = ui.run("gsudo.exe", &["cache", "on"])?;
    if !cached.ok() {
        ui.note("gsudo could not cache an elevation; run `gsudo cache on` at the machine");
        return Ok(());
    }
    if !ui.ask(
        "restart the distro under gsudo? every WSL session ends",
        true,
    )? {
        return Ok(());
    }
    let script = format!(
        "Start-Sleep 2; wsl.exe --shutdown; wsl.exe -d {}",
        distro()
    );
    let ran = ui.run(
        "gsudo.exe",
        &[
            "-n",
            "--",
            "powershell.exe",
            "-NoProfile",
            "-Command",
            &script,
        ],
    )?;
    if ran.ok() {
        ui.ok("restarting under gsudo; reconnect, then rerun anix interop");
    } else {
        ui.note("could not start the elevated restart; at the machine run:");
        ui.note(&format!("  gsudo wsl -d {}", distro()));
    }
    Ok(())
}

fn apply_fix(ui: &Ui) -> Result<()> {
    let path = wslconfig_path(ui)?;
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let updated = ensure_interop(&existing);
    if updated == existing {
        ui.info(&format!("{} already enables interop", path.display()));
    } else {
        if !ui.ask(
            &format!("write the [interop] block to {}?", path.display()),
            true,
        )? {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, updated).with_context(|| format!("could not write {}", path.display()))?;
        ui.ok(&format!("wrote {}", path.display()));
    }
    ui.note("in Windows, run this, then start the distro again:");
    ui.note("  wsl --shutdown");
    ui.note(&format!("  wsl -d {}", distro()));
    Ok(())
}

fn wslconfig_path(ui: &Ui) -> Result<PathBuf> {
    let profile = ui.capture(
        "powershell.exe",
        &["-NoProfile", "-Command", "$env:USERPROFILE"],
    )?;
    if !profile.success() {
        bail!("could not read %USERPROFILE%");
    }
    let windows = profile.stdout.replace('\r', "").trim().to_string();
    let output = ui.capture("wslpath", &["-u", &windows])?;
    if !output.success() {
        bail!("wslpath could not convert {windows}");
    }
    Ok(PathBuf::from(output.stdout.trim()).join(".wslconfig"))
}

/// Add or repair the `[interop]` section, preserving the file's line endings.
fn ensure_interop(text: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| line.trim_end_matches('\r').to_string())
        .collect();
    let section = lines
        .iter()
        .position(|line| line.trim().eq_ignore_ascii_case("[interop]"));

    match section {
        Some(start) => {
            let end = lines[start + 1..]
                .iter()
                .position(|line| line.trim().starts_with('['))
                .map(|offset| start + 1 + offset)
                .unwrap_or(lines.len());
            let enabled = lines[start + 1..end].iter().position(|line| {
                line.split('=')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("enabled")
            });
            match enabled {
                Some(offset) => lines[start + 1 + offset] = "enabled=true".to_string(),
                None => lines.insert(start + 1, "enabled=true".to_string()),
            }
        }
        None => {
            if lines.last().is_some_and(|line| !line.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push("[interop]".to_string());
            lines.push("enabled=true".to_string());
            lines.push("appendWindowsPath=true".to_string());
        }
    }

    let mut out = lines.join(newline);
    out.push_str(newline);
    out
}

#[cfg(test)]
mod tests {
    use super::{ensure_interop, parse};

    #[test]
    fn reads_the_windows_user_and_state() {
        let windows = parse("APC\\winni True\n").unwrap();
        assert_eq!(windows.user, "APC\\winni");
        assert!(windows.elevated);

        let windows = parse("APC\\winni False").unwrap();
        assert!(!windows.elevated);

        assert!(parse("True").unwrap().elevated);
        assert!(!parse("False").unwrap().elevated);
        assert!(parse("garbage").is_none());
        assert!(parse("").is_none());
    }

    #[test]
    fn adds_the_section_when_missing() {
        let text = ensure_interop("[wsl2]\nmemory=24GB\n");
        assert!(text.contains("[wsl2]\nmemory=24GB\n\n[interop]\nenabled=true\n"));
    }

    #[test]
    fn repairs_an_existing_section() {
        let text = ensure_interop("[interop]\nenabled=false\nappendWindowsPath=true\n");
        assert_eq!(
            text,
            "[interop]\nenabled=true\nappendWindowsPath=true\n"
        );
    }

    #[test]
    fn adds_enabled_inside_the_section() {
        let text = ensure_interop("[wsl2]\n[interop]\n# local\n[general]\n");
        assert!(text.contains("[interop]\nenabled=true\n# local\n"));
    }

    #[test]
    fn keeps_crlf() {
        let text = ensure_interop("[wsl2]\r\nmemory=24GB\r\n");
        assert!(text.contains("\r\n[interop]\r\nenabled=true\r\n"));
    }
}
