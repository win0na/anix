use std::env;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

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
        ui.note("dry run: reporting only; nothing is written or restarted");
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
                ui.note(&format!("start it with gsudo: gsudo wsl -d {}", distro()));
                ui.note(&format!(
                    "or run: {}",
                    fix_command(on_path("anix").is_some())
                ));
            } else {
                ui.note("start this distro from an elevated Windows terminal, or use gsudo:");
                ui.note(&format!("  gsudo wsl -d {}", distro()));
                ui.note(&format!(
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
                ui.note("it is not on PATH, and no /mnt/<drive>/Windows/System32/WindowsPowerShell/v1.0 has it");
                ui.note("check that Windows is mounted at /mnt/c, and set this in");
                ui.note("%USERPROFILE%\\.wslconfig, then run `wsl --shutdown`:");
                ui.note("  [interop]");
                ui.note("  enabled=true");
                ui.note("  appendWindowsPath=false");
                ui.note("`anix interop --fix` cannot repair a lookup failure");
            } else {
                ui.fail("off; powershell.exe did not run");
                if fix {
                    apply_fix(ui)?;
                } else {
                    ui.note("in Windows, add this to %USERPROFILE%\\.wslconfig:");
                    ui.note("  [interop]");
                    ui.note("  enabled=true");
                    ui.note("  appendWindowsPath=false");
                    ui.note("then run `wsl --shutdown` and start the distro again");
                    ui.note("or run: anix interop --fix");
                }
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
    if ui.dry_run {
        ui.info("would cache one Windows elevation and restart the distro under gsudo");
        ui.note("  gsudo cache on");
        ui.note(&format!("  gsudo wsl -d {}", distro()));
        return Ok(());
    }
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
    let existing = read_existing(&path)?;
    let updated = ensure_interop(&existing);
    if updated == existing {
        ui.info(&format!("{} already enables interop", path.display()));
    } else if ui.dry_run {
        ui.info(&format!(
            "would write the [interop] block to {}",
            path.display()
        ));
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
        write_atomic(&path, &updated)?;
        ui.ok(&format!("wrote {}", path.display()));
    }
    ui.note("in Windows, run this, then start the distro again:");
    ui.note("  wsl --shutdown");
    ui.note(&format!("  wsl -d {}", distro()));
    Ok(())
}

/// Write `contents` to a sibling temp, flush it, then rename over `path`, so a
/// crash cannot leave a truncated `.wslconfig`. The temp is removed on error.
fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let mut temp_name = path.as_os_str().to_owned();
    temp_name.push(".tmp");
    let temp = PathBuf::from(temp_name);
    let written = (|| -> Result<()> {
        let mut file = fs::File::create(&temp)
            .with_context(|| format!("could not write {}", temp.display()))?;
        file.write_all(contents.as_bytes())
            .with_context(|| format!("could not write {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("could not write {}", temp.display()))?;
        fs::rename(&temp, path)
            .with_context(|| format!("could not replace {}", path.display()))?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// Read the config file, where a missing file is an empty one.
///
/// Any other error bails: a UTF-16 or unreadable file must never be rewritten
/// as if it were empty, which would drop its settings.
fn read_existing(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err).with_context(|| format!("could not read {}", path.display())),
    }
}

fn wslconfig_path(ui: &Ui) -> Result<PathBuf> {
    let powershell = powershell().context(
        "powershell.exe is not on PATH or under /mnt/<drive>; cannot find %USERPROFILE%",
    )?;
    let profile = ui.capture(&powershell, &["-NoProfile", "-Command", "$env:USERPROFILE"])?;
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
///
/// `appendWindowsPath` stays `false`, matching `install.ps1`: the Windows PATH
/// is not on the NixOS PATH by design, and `powershell()` falls back to the
/// mounted drives when the lookup fails.
fn ensure_interop(text: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| line.trim_end_matches('\r').to_string())
        .collect();
    match lines
        .iter()
        .position(|line| line.trim().eq_ignore_ascii_case("[interop]"))
    {
        Some(_) => {
            set_interop_key(&mut lines, "enabled", "true");
            set_interop_key(&mut lines, "appendWindowsPath", "false");
        }
        None => {
            if lines.last().is_some_and(|line| !line.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push("[interop]".to_string());
            lines.push("enabled=true".to_string());
            lines.push("appendWindowsPath=false".to_string());
        }
    }

    let mut out = lines.join(newline);
    out.push_str(newline);
    out
}

/// Set one `key=value` line inside the existing `[interop]` section, replacing
/// a value in place or adding the line after the section's last setting.
fn set_interop_key(lines: &mut Vec<String>, key: &str, value: &str) {
    let Some(start) = lines
        .iter()
        .position(|line| line.trim().eq_ignore_ascii_case("[interop]"))
    else {
        return;
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.trim().starts_with('['))
        .map(|offset| start + 1 + offset)
        .unwrap_or(lines.len());
    let setting = format!("{key}={value}");
    let found = lines[start + 1..end].iter().position(|line| {
        line.split('=')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case(key)
    });
    if let Some(offset) = found {
        lines[start + 1 + offset] = setting;
        return;
    }
    let last_setting = lines[start + 1..end]
        .iter()
        .rposition(|line| line.contains('=') && !line.trim_start().starts_with('#'))
        .map(|offset| start + 1 + offset);
    let at = last_setting.map(|index| index + 1).unwrap_or(start + 1);
    lines.insert(at, setting);
}

#[cfg(test)]
mod tests {
    use super::{ensure_interop, parse, read_existing};
    use std::fs;
    use std::path::PathBuf;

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
        assert!(text.contains(
            "[wsl2]\nmemory=24GB\n\n[interop]\nenabled=true\nappendWindowsPath=false\n"
        ));
    }

    #[test]
    fn repairs_an_existing_section() {
        let text = ensure_interop("[interop]\nenabled=false\nappendWindowsPath=true\n");
        assert_eq!(
            text,
            "[interop]\nenabled=true\nappendWindowsPath=false\n"
        );
    }

    #[test]
    fn the_emitted_block_matches_the_installer() {
        let text = ensure_interop("");
        assert_eq!(text, "[interop]\nenabled=true\nappendWindowsPath=false\n");
        // A second pass changes nothing.
        assert_eq!(ensure_interop(&text), text);
        assert!(!text.contains("appendWindowsPath=true"));
    }

    #[test]
    fn adds_enabled_inside_the_section() {
        let text = ensure_interop("[wsl2]\n[interop]\n# local\n[general]\n");
        assert!(
            text.contains("[interop]\nenabled=true\nappendWindowsPath=false\n# local\n"),
            "{text}"
        );
    }

    #[test]
    fn keeps_an_existing_section_order_and_comments() {
        let text = ensure_interop("[interop]\n# note\nenabled=true\nappendWindowsPath=true\n");
        assert_eq!(
            text,
            "[interop]\n# note\nenabled=true\nappendWindowsPath=false\n"
        );
    }

    #[test]
    fn keeps_crlf() {
        let text = ensure_interop("[wsl2]\r\nmemory=24GB\r\n");
        assert!(text.contains("\r\n[interop]\r\nenabled=true\r\nappendWindowsPath=false\r\n"));
    }

    #[test]
    fn a_missing_file_reads_as_empty() {
        let path = tempdir().join(".wslconfig");
        assert_eq!(read_existing(&path).unwrap(), "");
    }

    #[test]
    fn writes_the_config_through_a_temp() {
        let dir = tempdir();
        let path = dir.join(".wslconfig");
        fs::write(&path, "[wsl2]\nmemory=24GB\n").unwrap();
        super::write_atomic(&path, "[interop]\nenabled=true\n").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[interop]\nenabled=true\n"
        );
        assert!(!dir.join(".wslconfig.tmp").exists());
    }

    #[test]
    fn a_failed_write_removes_the_temp() {
        let dir = tempdir();
        let path = dir.join(".wslconfig");
        // A non-empty directory cannot be replaced by a file rename.
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), "x").unwrap();
        assert!(super::write_atomic(&path, "[interop]\n").is_err());
        assert!(!dir.join(".wslconfig.tmp").exists());
        assert!(path.is_dir());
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
    fn an_unreadable_encoding_is_an_error() {
        let dir = tempdir();
        let path = dir.join(".wslconfig");
        // UTF-16LE with a BOM, as Windows editors write it.
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "[wsl2]\nmemory=24GB\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&path, bytes).unwrap();
        let error = read_existing(&path).unwrap_err();
        assert!(format!("{error:#}").contains(".wslconfig"), "{error:#}");
    }

    fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("anix-cli-interop-{}-{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}
