use std::path::Path;

use anyhow::{anyhow, bail, Result};

use crate::migrate;
use crate::proc::{self, Mode};
use crate::ui::Ui;

/// A single-quoted PowerShell literal. An apostrophe ends the literal unless
/// it is doubled, so a checkout such as `/tmp/o'brien` stays one argument.
fn ps_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Copy the checkout's `install.ps1` and `install.sh` to `%LOCALAPPDATA%\anix`
/// and return the Windows path of the script. The script handles its own
/// UAC/gsudo elevation, and its `-Migrate` action reads the staged `install.sh`.
///
/// The WSL user cannot write the Windows profile over 9p, so the copy must run
/// on the Windows side rather than through `std::fs`.
pub fn stage(ui: &Ui, root: &Path) -> Result<String> {
    let source = root.join("install.ps1");
    let shell_source = root.join("install.sh");
    if !source.is_file() {
        bail!("install.ps1 is missing from the checkout");
    }
    if !shell_source.is_file() {
        bail!("install.sh is missing from the checkout");
    }
    migrate::ensure_windows_tools(ui)?;
    let windows_source = crate::proc::probe("wslpath", &["-w", &source.display().to_string()])
        .ok_or_else(|| anyhow!("wslpath could not convert {}", source.display()))?;
    let windows_shell =
        crate::proc::probe("wslpath", &["-w", &shell_source.display().to_string()])
            .ok_or_else(|| anyhow!("wslpath could not convert {}", shell_source.display()))?;
    let local = migrate::powershell(ui, "$env:LOCALAPPDATA")?;
    let script = format!(
        "$d = Join-Path $env:LOCALAPPDATA 'anix'; New-Item -ItemType Directory -Force -Path $d | Out-Null; Copy-Item -LiteralPath {} -Destination (Join-Path $d 'install.ps1') -Force; Copy-Item -LiteralPath {} -Destination (Join-Path $d 'install.sh') -Force",
        ps_single_quote(&windows_source),
        ps_single_quote(&windows_shell),
    );
    let ran = ui.run("powershell.exe", &["-NoProfile", "-Command", &script])?;
    if !ran.ok() {
        bail!("could not stage install.ps1 and install.sh into %LOCALAPPDATA%");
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

/// The `BasePath` WSL registered for `distro`, from `HKCU:\...\Lxss`.
///
/// The registry is authoritative: a distro of the same name may live anywhere,
/// and only its `BasePath` says whether it is the anix disk. `None` means no
/// distro of that name is registered; an error means the registry could not be
/// read, for example because Windows interop is off.
///
/// The returned path is normalized with [`normalize_windows_path`], so a direct
/// string comparison against the destination is valid.
pub fn distro_base_path(distro: &str) -> Result<Option<String>> {
    let script = base_path_script(distro);
    let program = crate::interop::powershell().unwrap_or_else(|| "powershell.exe".to_string());
    let output = proc::run(
        &program,
        &["-NoProfile", "-Command", &script],
        Mode::Capture,
    )?;
    if !output.success() {
        bail!("could not read the WSL registry: {}", output.stderr.trim());
    }
    let text = output.stdout.replace(['\0', '\r'], "");
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(normalize_windows_path(text)))
}

/// The PowerShell that prints `DistributionName`'s `BasePath`, or nothing when
/// no distro has that name. Pure, for tests.
fn base_path_script(distro: &str) -> String {
    format!(
        "$root = 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Lxss'; \
         Get-ChildItem -LiteralPath $root -ErrorAction SilentlyContinue | \
           ForEach-Object {{ \
             $entry = Get-ItemProperty -LiteralPath $_.PSPath -ErrorAction SilentlyContinue; \
             if ($entry -and $entry.DistributionName -eq {}) {{ $entry.BasePath }} \
           }} | Select-Object -First 1",
        ps_single_quote(distro)
    )
}

/// Fold a Windows path into one comparable form: no `\\?\` verbatim prefix, no
/// trailing separator, backslashes only, and lowercase (Windows ignores case).
pub(crate) fn normalize_windows_path(value: &str) -> String {
    let mut path = value.trim().replace('/', "\\");
    while path.len() > 1 && path.ends_with('\\') {
        path.pop();
    }
    if let Some(rest) = path.strip_prefix("\\\\?\\") {
        path = rest.to_string();
        while path.len() > 1 && path.ends_with('\\') {
            path.pop();
        }
    }
    path.to_ascii_lowercase()
}

/// Windows-side extras the NixOS host wants: interop, firewall, keepalive, and
/// the Tssh shortcut. Each failure is a warning; the install goes on.
///
/// `distro` is the real WSL distro name. `install.ps1` defaults `-Distro` to
/// `NixOS`, so a renamed or differently named distro would otherwise get a
/// KeepAlive task pointing at a distro that does not exist.
pub fn ensure_extras(ui: &Ui, root: &Path, user: &str, distro: &str) {
    if ui.dry_run || !crate::probe::is_wsl() {
        return;
    }
    for action_name in ["Interop", "Firewall", "KeepAlive", "Tssh"] {
        let pairs = extras_pairs(action_name, user, distro);
        let rerun = rerun_command(action_name, &pairs);
        let ran = match action(ui, root, action_name, &pairs) {
            Ok(ran) => ran,
            Err(error) => {
                ui.warn(&format!(
                    "anix: {action_name} failed ({error:#}); rerun {rerun} as administrator"
                ));
                continue;
            }
        };
        if !ran {
            ui.warn(&format!(
                "anix: {action_name} failed; rerun {rerun} as administrator"
            ));
            continue;
        }
        // `[interop]` is read by WSL at distro start, so the settings only
        // apply after a shutdown. The step is the user's to run: it stops
        // every distro.
        if action_name == "Interop" {
            ui.note(INTEROP_SHUTDOWN_NOTE);
        }
    }
}

/// WSL reads `[interop]` when a distro starts, so the command prints the
/// shutdown guidance after a successful Interop action. It is not run here:
/// `wsl --shutdown` stops every distro.
const INTEROP_SHUTDOWN_NOTE: &str = "run wsl --shutdown from Windows to apply [interop]";

/// The command that reruns one action with the same pairs it was given.
/// KeepAlive carries `-User`, so a case-sensitive Linux login is not replaced
/// by the Windows account name when the task is retried by hand.
fn rerun_command(action: &str, pairs: &[(&str, &str)]) -> String {
    let mut command = format!("install.ps1 -Action {action}");
    for (key, value) in pairs {
        command.push_str(&format!(" -{key} {value}"));
    }
    command
}

/// The `-Key value` pairs for one action. Every action gets the real distro;
/// KeepAlive also needs the Linux login so the scheduled task targets a user
/// that exists in the distro.
fn extras_pairs<'a>(action: &str, user: &'a str, distro: &'a str) -> Vec<(&'a str, &'a str)> {
    let mut pairs = vec![("Distro", distro)];
    if action == "KeepAlive" {
        pairs.push(("User", user));
    }
    pairs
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
    fn a_base_path_is_normalized_for_comparison() {
        let expected = "c:\\users\\winona\\appdata\\local\\anix\\nixos";
        // Lxss writes a verbatim prefix and a trailing separator.
        assert_eq!(
            normalize_windows_path("\\\\?\\C:\\Users\\Winona\\AppData\\Local\\anix\\NixOS\\"),
            expected
        );
        // Case and separator style do not change the disk.
        assert_eq!(
            normalize_windows_path("C:/Users/Winona/AppData/Local/anix/NixOS"),
            expected
        );
        assert_eq!(
            normalize_windows_path("  C:\\Users\\Winona\\AppData\\Local\\anix\\NixOS  "),
            expected
        );
        // A different disk stays different.
        assert_ne!(normalize_windows_path("D:\\WSL\\NixOS"), expected);
    }

    #[test]
    fn the_registry_query_matches_the_distro_name() {
        let script = base_path_script("NixOS");
        assert!(script.contains("DistributionName -eq 'NixOS'"), "{script}");
        assert!(script.contains("BasePath"), "{script}");
        // An apostrophe in a name stays inside the literal.
        assert!(
            base_path_script("o'brien").contains("DistributionName -eq 'o''brien'"),
            "{}",
            base_path_script("o'brien")
        );
    }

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
        let pairs = extras_pairs("KeepAlive", "winona", "NixOS");
        assert_eq!(pairs, vec![("Distro", "NixOS"), ("User", "winona")]);
        let args = action_args("C:\\anix\\install.ps1", "KeepAlive", &pairs, &[]);
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-User" && pair[1] == "winona"));
        for name in ["Interop", "Firewall", "Tssh"] {
            let args = action_args(
                "C:\\anix\\install.ps1",
                name,
                &extras_pairs(name, "winona", "NixOS"),
                &[],
            );
            assert!(
                !args.iter().any(|arg| arg == "-User"),
                "{name} must not pass -User"
            );
        }
    }

    #[test]
    fn every_extra_passes_the_real_distro() {
        for name in ["KeepAlive", "Firewall", "Interop"] {
            let pairs = extras_pairs(name, "winona", "Renamed-WSL");
            assert!(
                pairs.contains(&("Distro", "Renamed-WSL")),
                "{name}: {pairs:?}"
            );
            let args = action_args("C:\\anix\\install.ps1", name, &pairs, &[]);
            assert!(
                args.windows(2)
                    .any(|pair| pair[0] == "-Distro" && pair[1] == "Renamed-WSL"),
                "{name}: {args:?}"
            );
            assert!(
                rerun_command(name, &pairs).contains("-Distro Renamed-WSL"),
                "{name}"
            );
        }
    }

    #[test]
    fn the_script_is_one_argument() {
        let args = action_args("C:\\a b\\install.ps1", "Interop", &[], &[]);
        assert_eq!(args[4], "C:\\a b\\install.ps1");
    }

    #[test]
    fn an_apostrophe_is_doubled_inside_a_single_quoted_literal() {
        assert_eq!(ps_single_quote("/tmp/o'brien"), "'/tmp/o''brien'");
        // A Windows path without a quote is wrapped as-is.
        assert_eq!(
            ps_single_quote("C:\\Users\\a b\\install.ps1"),
            "'C:\\Users\\a b\\install.ps1'"
        );
    }

    #[test]
    fn the_keepalive_rerun_keeps_the_linux_user() {
        let pairs = extras_pairs("KeepAlive", "Winona", "NixOS");
        assert_eq!(
            rerun_command("KeepAlive", &pairs),
            "install.ps1 -Action KeepAlive -Distro NixOS -User Winona"
        );
        assert_eq!(
            rerun_command("Firewall", &extras_pairs("Firewall", "Winona", "NixOS")),
            "install.ps1 -Action Firewall -Distro NixOS"
        );
    }

    #[test]
    fn a_successful_interop_names_the_shutdown_step() {
        assert!(INTEROP_SHUTDOWN_NOTE.contains("wsl --shutdown"));
        assert!(INTEROP_SHUTDOWN_NOTE.contains("[interop]"));
        assert!(INTEROP_SHUTDOWN_NOTE.contains("from Windows"));
    }
}
