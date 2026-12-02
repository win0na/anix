use std::path::Path;

use anyhow::{anyhow, bail, Result};

use crate::migrate;
use crate::ui::Ui;

/// Copy the checkout's `install.ps1` to `%LOCALAPPDATA%\anix` and return the
/// Windows path. The script handles its own UAC/gsudo elevation.
///
/// The WSL user cannot write the Windows profile over 9p, so the copy must run
/// on the Windows side rather than through `std::fs`.
pub fn stage(ui: &Ui, root: &Path) -> Result<String> {
    let source = root.join("install.ps1");
    if !source.is_file() {
        bail!("install.ps1 is missing from the checkout");
    }
    migrate::ensure_windows_tools(ui)?;
    let windows_source = crate::proc::probe("wslpath", &["-w", &source.display().to_string()])
        .ok_or_else(|| anyhow!("wslpath could not convert {}", source.display()))?;
    let local = migrate::powershell(ui, "$env:LOCALAPPDATA")?;
    let script = format!(
        "$d = Join-Path $env:LOCALAPPDATA 'anix'; New-Item -ItemType Directory -Force -Path $d | Out-Null; Copy-Item -LiteralPath '{windows_source}' -Destination (Join-Path $d 'install.ps1') -Force"
    );
    let ran = ui.run("powershell.exe", &["-NoProfile", "-Command", &script])?;
    if !ran.ok() {
        bail!("could not stage install.ps1 into %LOCALAPPDATA%");
    }
    Ok(format!("{local}\\anix\\install.ps1"))
}

/// Run one action from the staged `install.ps1`, with `-Key value` pairs.
pub fn action(ui: &Ui, root: &Path, action: &str, args: &[(&str, &str)]) -> Result<bool> {
    run_action(ui, root, action, args, &[])
}

fn run_action(
    ui: &Ui,
    root: &Path,
    action: &str,
    pairs: &[(&str, &str)],
    switches: &[&str],
) -> Result<bool> {
    let script = stage(ui, root)?;
    let all = action_args(&script, action, pairs, switches);
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let ran = ui.run("powershell.exe", &refs)?;
    Ok(ran.ok())
}

/// Import the pinned image as `distro` beside the source distro. The script
/// answers its own prompts; `-Yes` is passed only under `--yes`.
pub fn import_image(
    ui: &Ui,
    root: &Path,
    distro: &str,
    destination: &str,
    url: &str,
    sha: &str,
) -> Result<bool> {
    let switches: &[&str] = if ui.assume_yes { &["Yes"] } else { &[] };
    run_action(
        ui,
        root,
        "Import",
        &[
            ("Distro", distro),
            ("Destination", destination),
            ("ImageUrl", url),
            ("ImageSha256", sha),
        ],
        switches,
    )
}

/// Windows-side extras the NixOS host wants: interop, firewall, keepalive, and
/// the Tssh shortcut. Each failure is a warning; the install goes on.
pub fn ensure_extras(ui: &Ui, root: &Path, user: &str) {
    if ui.dry_run || !crate::probe::is_wsl() {
        return;
    }
    for action_name in ["Interop", "Firewall", "KeepAlive", "Tssh"] {
        let pairs = extras_pairs(action_name, user);
        let ran = match action(ui, root, action_name, &pairs) {
            Ok(ran) => ran,
            Err(error) => {
                ui.warn(&format!(
                    "anix: {action_name} failed ({error:#}); rerun install.ps1 -Action {action_name} as administrator"
                ));
                continue;
            }
        };
        if !ran {
            ui.warn(&format!(
                "anix: {action_name} failed; rerun install.ps1 -Action {action_name} as administrator"
            ));
        }
    }
}

/// The `-Key value` pairs for one action. KeepAlive needs the Linux login so
/// the scheduled task targets a user that exists in the distro.
fn extras_pairs<'a>(action: &str, user: &'a str) -> Vec<(&'a str, &'a str)> {
    if action == "KeepAlive" {
        vec![("User", user)]
    } else {
        Vec::new()
    }
}

/// The `powershell.exe` arguments for one action. Pure, for tests.
fn action_args(
    script: &str,
    action: &str,
    pairs: &[(&str, &str)],
    switches: &[&str],
) -> Vec<String> {
    let mut args = vec![
        "-NoProfile".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        script.to_string(),
        "-Action".to_string(),
        action.to_string(),
    ];
    for (key, value) in pairs {
        args.push(format!("-{key}"));
        args.push((*value).to_string());
    }
    for switch in switches {
        args.push(format!("-{switch}"));
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_an_import_with_key_value_pairs_and_yes() {
        let script = "C:\\Users\\a b\\AppData\\Local\\anix\\install.ps1";
        let destination = "C:\\Users\\a b\\AppData\\Local\\anix\\NixOS";
        let args = action_args(
            script,
            "Import",
            &[
                ("Distro", "NixOS"),
                ("Destination", destination),
                ("ImageUrl", "https://example.invalid/nixos.wsl"),
                ("ImageSha256", "abc123"),
            ],
            &["Yes"],
        );
        assert_eq!(
            &args[..7],
            [
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                script,
                "-Action",
                "Import",
            ]
        );
        // A Windows path with spaces stays one argument.
        assert_eq!(args[7], "-Distro");
        assert_eq!(args[8], "NixOS");
        assert_eq!(args[9], "-Destination");
        assert_eq!(args[10], destination);
        assert_eq!(args[11], "-ImageUrl");
        assert_eq!(args[12], "https://example.invalid/nixos.wsl");
        assert_eq!(args[13], "-ImageSha256");
        assert_eq!(args[14], "abc123");
        // -Yes is a switch at the end, never a key with a value.
        assert_eq!(args[15], "-Yes");
        assert_eq!(args.len(), 16);
    }

    #[test]
    fn an_action_without_switches_ends_with_the_last_value() {
        let args = action_args("C:\\anix\\install.ps1", "Firewall", &[], &[]);
        assert_eq!(args.last().unwrap(), "Firewall");
        assert!(!args.iter().any(|arg| arg == "-Yes"));
    }

    #[test]
    fn keepalive_passes_the_linux_user_and_other_actions_do_not() {
        let pairs = extras_pairs("KeepAlive", "winona");
        assert_eq!(pairs, vec![("User", "winona")]);
        let args = action_args("C:\\anix\\install.ps1", "KeepAlive", &pairs, &[]);
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-User" && pair[1] == "winona"));
        for name in ["Interop", "Firewall", "Tssh"] {
            let args = action_args(
                "C:\\anix\\install.ps1",
                name,
                &extras_pairs(name, "winona"),
                &[],
            );
            assert!(
                !args.iter().any(|arg| arg == "-User"),
                "{name} must not pass -User"
            );
        }
    }

    #[test]
    fn the_script_is_one_argument() {
        let args = action_args("C:\\a b\\install.ps1", "Interop", &[], &[]);
        assert_eq!(args[4], "C:\\a b\\install.ps1");
    }
}
