use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::cli::InteropArgs;
use crate::proc::{self, Mode};
use crate::ui::Ui;

/// Reads the Windows user and whether that token is elevated.
const PROBE: &str = r#"$id=[Security.Principal.WindowsIdentity]::GetCurrent(); $p=New-Object Security.Principal.WindowsPrincipal($id); "$($id.Name) $($p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator))""#;

/// The `[interop]` block a host needs. `--fix` cannot write it when PowerShell
/// cannot run (there is no way to find `%USERPROFILE%`), so it prints these
/// lines; `install.ps1` writes the same block from Windows.
const WSL_CONFIG_INTEROP: [&str; 3] = ["[interop]", "enabled=true", "appendWindowsPath=false"];

#[derive(Debug, PartialEq, Eq)]
pub struct Windows {
    pub user: String,
    pub elevated: bool,
}

/// The Windows PowerShell to run, when this host can reach one.
///
/// NixOS-WSL leaves the Windows mounts off `PATH`, so a bare `powershell.exe`
/// lookup fails even though interop works. Try `PATH` first, then the standard
/// `WindowsPowerShell` directory on every mounted drive.
pub fn powershell() -> Option<String> {
    if let Some(found) = on_path("powershell.exe") {
        return Some(found);
    }
    for entry in fs::read_dir("/mnt").ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let mut chars = name.chars();
        let (Some(drive), None) = (chars.next(), chars.next()) else {
            continue;
        };
        if !drive.is_ascii_alphabetic() {
            continue;
        }
        let candidate = entry
            .path()
            .join("Windows/System32/WindowsPowerShell/v1.0/powershell.exe");
        if candidate.is_file() {
            return Some(candidate.display().to_string());
        }
    }
    None
}

fn on_path(program: &str) -> Option<String> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .map(|candidate| candidate.display().to_string())
}

/// The `gsudo.exe` this host can run. NixOS-WSL sets `appendWindowsPath=false`,
/// so the Windows PATH is absent and a bare lookup misses gsudo even where it
/// is installed; fall back to its per-machine directory on every mounted drive.
fn gsudo() -> Option<String> {
    if let Some(found) = on_path("gsudo.exe") {
        return Some(found);
    }
    for entry in fs::read_dir("/mnt").ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let mut chars = name.chars();
        let (Some(drive), None) = (chars.next(), chars.next()) else {
            continue;
        };
        if !drive.is_ascii_alphabetic() {
            continue;
        }
        let candidate = gsudo_candidate(&entry.path());
        if candidate.is_file() {
            return Some(candidate.display().to_string());
        }
    }
    None
}

/// Where the gsudo installer puts its launcher on a Windows drive.
fn gsudo_candidate(drive: &Path) -> PathBuf {
    drive
        .join("Program Files")
        .join("gsudo")
        .join("Current")
        .join("gsudo.exe")
}

/// The `--fix` invocation named the way it can actually run here: a bare
/// `anix` exists only after the command is installed.
fn fix_command(installed: bool) -> String {
    if installed {
        "anix interop --fix".to_string()
    } else {
        "nix run github:win0na/anix#anix -- interop --fix".to_string()
    }
}

/// `NixOS-WSL` identifies itself with `/etc/NIXOS`, not `os-release`.
fn nixos() -> bool {
    Path::new("/etc/NIXOS").exists()
}

/// WSL registers its interop handler through `binfmt_misc`.
///
/// This separates "interop is disabled" from "interop works, but
/// `powershell.exe` is not where this host looks for it".
pub fn interop_enabled() -> bool {
    fs::read_to_string("/proc/sys/fs/binfmt_misc/WSLInterop")
        .map(|text| text.trim_start().starts_with("enabled"))
        .unwrap_or(false)
}

/// Ask Windows who we are through WSL interop.
///
/// `None` means `powershell.exe` did not run, so interop is off or broken.
pub fn probe() -> Option<Windows> {
    let powershell = powershell()?;
    let output = proc::run(
        &powershell,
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

/// The name `wsl -d` takes. `WSL_DISTRO_NAME` is authoritative; without it the
/// migration source is `Ubuntu`, and a NixOS-WSL host names its distro `NixOS`.
fn distro() -> String {
    match env::var("WSL_DISTRO_NAME") {
        Ok(name) if !name.trim().is_empty() => name,
        _ if nixos() => "NixOS".to_string(),
        _ => "Ubuntu".to_string(),
    }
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
    if fix && ui.dry_run {
        ui.hint("dry run: reporting only; nothing is written or restarted");
    }
    match probe() {
        Some(windows) if windows.elevated => {
            ui.ok(&summary(&windows));
            Ok(0)
        }
        Some(windows) => {
            ui.fail(&summary(&windows));
            if fix {
                fix_elevation(ui)?;
            } else if env::var_os("SSH_CONNECTION").is_some() {
                ui.hint(&format!("start it with gsudo: gsudo wsl -d {}", distro()));
                ui.hint(&format!(
                    "or run: {}",
                    fix_command(on_path("anix").is_some())
                ));
            } else {
                ui.hint("start this distro from an elevated Windows terminal, or use gsudo:");
                ui.hint(&format!("  gsudo wsl -d {}", distro()));
                ui.hint(&format!(
                    "or run: {}",
                    fix_command(on_path("anix").is_some())
                ));
            }
            Ok(3)
        }
        None => {
            if powershell().is_none() {
                if interop_enabled() {
                    ui.fail("interop is enabled, but powershell.exe is not reachable");
                } else {
                    ui.fail("off; interop is disabled and powershell.exe is not reachable");
                }
                ui.hint("it is not on PATH, and no /mnt/<drive>/Windows/System32/WindowsPowerShell/v1.0 has it");
            } else {
                ui.fail("off; powershell.exe did not run");
            }
            // `--fix` cannot repair this from inside the distro: without a
            // running PowerShell there is no %USERPROFILE% to locate
            // .wslconfig from. Print the block for the user to paste instead
            // of pretending a write happened.
            ui.hint("in Windows, add this to %USERPROFILE%\\.wslconfig:");
            ui.hint(&format!("  {}", WSL_CONFIG_INTEROP[0]));
            ui.hint(&format!("  {}", WSL_CONFIG_INTEROP[1]));
            ui.hint(&format!("  {}", WSL_CONFIG_INTEROP[2]));
            ui.hint("then run `wsl --shutdown` and start the distro again");
            ui.hint("`anix interop --fix` cannot edit .wslconfig while powershell.exe cannot run");
            Ok(1)
        }
    }
}

/// A single-quoted PowerShell literal. An apostrophe ends the literal unless
/// it is doubled, so a distro name such as `Ubuntu 24.04` stays one argument.
fn ps_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The PowerShell that stops every WSL session and starts the distro again.
/// The distro name is quoted: `wsl.exe -d Ubuntu 24.04` would name `Ubuntu`.
fn restart_script(distro: &str) -> String {
    format!(
        "Start-Sleep 2; wsl.exe --shutdown; wsl.exe -d {}",
        ps_single_quote(distro)
    )
}

/// Cache one Windows elevation and restart the distro under gsudo.
///
/// A local console can answer the UAC prompt; SSH cannot, so there the command
/// explains the one-time cache and automates the restart after it.
fn fix_elevation(ui: &Ui) -> Result<()> {
    if ui.dry_run {
        ui.detail("would cache one Windows elevation and restart the distro under gsudo");
        ui.hint("  gsudo cache on");
        ui.hint(&format!("  gsudo wsl -d {}", distro()));
        return Ok(());
    }
    let remote =
        env::var_os("SSH_CONNECTION").is_some() || env::var_os("SSH_TTY").is_some();
    let Some(gsudo) = gsudo() else {
        ui.hint("gsudo is not installed on Windows");
        ui.hint("at the machine: winget install gerardog.gsudo");
        ui.hint("then run `gsudo cache on`, and rerun: anix interop --fix");
        return Ok(());
    };
    let usable = ui
        .capture(&gsudo, &["--version"])
        .map(|output| output.success())
        .unwrap_or(false);
    if !usable {
        ui.hint(&format!("could not run {gsudo}"));
        ui.hint("start this distro from an elevated Windows terminal instead");
        return Ok(());
    }
    if remote {
        ui.hint("UAC cannot be shown over SSH");
        ui.hint("at the machine, run `gsudo cache on` once");
        ui.hint("then rerun `anix interop --fix`; it restarts the distro under gsudo");
        return Ok(());
    }
    let cached = ui.run(&gsudo, &["cache", "on"])?;
    if !cached.ok() {
        ui.hint("gsudo could not cache an elevation; run `gsudo cache on` at the machine");
        return Ok(());
    }
    if !ui.ask(
        "restart the distro under gsudo? every WSL session ends",
        true,
    )? {
        return Ok(());
    }
    let script = restart_script(&distro());
    let ran = ui.run(
        &gsudo,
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
        ui.hint("could not start the elevated restart; at the machine run:");
        ui.hint(&format!("  gsudo wsl -d {}", distro()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse;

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
    fn the_fix_hint_uses_the_flake_when_anix_is_not_installed() {
        assert_eq!(super::fix_command(true), "anix interop --fix");
        assert_eq!(
            super::fix_command(false),
            "nix run github:win0na/anix#anix -- interop --fix"
        );
    }

    #[test]
    fn names_the_distro_that_exists() {
        let name = super::distro();
        match std::env::var("WSL_DISTRO_NAME") {
            Ok(distro) if !distro.trim().is_empty() => assert_eq!(name, distro),
            _ if super::nixos() => assert_eq!(name, "NixOS"),
            _ => assert_eq!(name, "Ubuntu"),
        }
    }

    #[test]
    fn the_restart_quotes_the_distro_name() {
        // A distro with a space is one `-d` argument, not two.
        assert_eq!(
            super::restart_script("Ubuntu 24.04"),
            "Start-Sleep 2; wsl.exe --shutdown; wsl.exe -d 'Ubuntu 24.04'"
        );
        // PowerShell ends a single-quoted literal on an apostrophe; doubling
        // it keeps names such as `O'Brien` intact.
        assert_eq!(
            super::restart_script("O'Brien"),
            "Start-Sleep 2; wsl.exe --shutdown; wsl.exe -d 'O''Brien'"
        );
    }

    #[test]
    fn the_manual_block_matches_the_installer() {
        assert_eq!(
            super::WSL_CONFIG_INTEROP,
            ["[interop]", "enabled=true", "appendWindowsPath=false"]
        );
    }

    #[test]
    fn gsudo_is_found_off_the_windows_path() {
        // `appendWindowsPath=false` keeps PATH clean, so the lookup falls back
        // to the installer's per-machine directory on a mounted drive.
        assert_eq!(
            super::gsudo_candidate(std::path::Path::new("/mnt/c")),
            std::path::PathBuf::from("/mnt/c/Program Files/gsudo/Current/gsudo.exe")
        );
        assert_eq!(
            super::gsudo_candidate(std::path::Path::new("/mnt/d")),
            std::path::PathBuf::from("/mnt/d/Program Files/gsudo/Current/gsudo.exe")
        );
    }
}
