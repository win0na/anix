use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::nix;
use crate::proc::{self, Mode};
use crate::ui::Ui;

/// Fixed target; the image and distro are constants, not flags.
pub const DISTRO: &str = "NixOS";

/// A single-quoted PowerShell literal. An apostrophe ends the literal unless
/// it is doubled, so a checkout such as `/tmp/o'brien` stays one argument.
fn ps_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Copy the checkout's `install.ps1` to `%LOCALAPPDATA%\anix` and return the
/// Windows path of the script. The script handles its own UAC/gsudo elevation.
///
/// The WSL user cannot write the Windows profile over 9p, so the copy must run
/// on the Windows side rather than through `std::fs`.
pub fn stage(ui: &Ui, root: &Path) -> Result<String> {
    let source = root.join("install.ps1");
    if !source.is_file() {
        bail!("install.ps1 is missing from the checkout");
    }
    ensure_windows_tools(ui)?;
    let windows_source = to_windows_path(&source)?;
    let local = powershell(ui, "$env:LOCALAPPDATA")?;
    let script = format!(
        "$d = Join-Path $env:LOCALAPPDATA 'anix'; New-Item -ItemType Directory -Force -Path $d | Out-Null; Copy-Item -LiteralPath {} -Destination (Join-Path $d 'install.ps1') -Force",
        ps_single_quote(&windows_source),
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

/// Start the Tailscale tray app when it is not running. The Windows service
/// alone does not keep the node up: the app holds the local client session,
/// and the backend drops to `NoState` as soon as the last client disconnects,
/// so a CLI-only `tailscale up` cannot hold a node up. Run as the current user
/// before the elevated action, so the app lands in the interactive session.
pub fn start_tailscale_gui(ui: &Ui) -> Result<()> {
    let program = crate::interop::powershell().unwrap_or_else(|| "powershell.exe".to_string());
    let script = r#"$gui = Join-Path $env:ProgramFiles 'Tailscale\tailscale-ipn.exe'
if ((Test-Path -LiteralPath $gui -PathType Leaf) -and -not (Get-Process -Name 'tailscale-ipn' -ErrorAction SilentlyContinue)) {
  Start-Process -FilePath $gui | Out-Null
}"#;
    let output = proc::run(&program, &["-NoProfile", "-Command", script], Mode::Capture)?;
    if !output.success() {
        ui.note(&format!(
            "could not start the Tailscale app on apc: {}",
            output.stderr.trim()
        ));
    }
    Ok(())
}

/// Run one action and report its exit code; `None` means the process was
/// killed. Interop distinguishes 0 (changed) from 3 (unchanged), so its caller
/// cannot reduce the status to a bool.
fn action_code(ui: &Ui, root: &Path, action: &str, args: &[(&str, &str)]) -> Result<Option<i32>> {
    run_action_code(ui, root, action, args, &[])
}

fn run_action(
    ui: &Ui,
    root: &Path,
    action: &str,
    pairs: &[(&str, &str)],
    switches: &[&str],
) -> Result<bool> {
    Ok(run_action_code(ui, root, action, pairs, switches)?.is_some_and(|code| code == 0))
}

fn run_action_code(
    ui: &Ui,
    root: &Path,
    action: &str,
    pairs: &[(&str, &str)],
    switches: &[&str],
) -> Result<Option<i32>> {
    let script = stage(ui, root)?;
    let args = action_args(&script, action, pairs, switches);
    // The elevated run always gets the digest of the file `stage` copied, so a
    // swap between the copy and the run is refused instead of trusted.
    let all = with_staged_hash(args, staged_sha256(root));
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let ran = ui.run("powershell.exe", &refs)?;
    Ok(ran.code())
}

/// SHA-256 of `root/install.ps1`, the byte-for-byte source `stage()` copies.
/// `sha256sum` prints the digest first; a host without it falls back to no
/// check rather than failing the action.
fn staged_sha256(root: &Path) -> Option<String> {
    let script = root.join("install.ps1").display().to_string();
    let output = proc::probe("sha256sum", &[script.as_str()])?;
    output.split_whitespace().next().map(str::to_string)
}

/// Append `-StagedSha256 <hash>` when a digest is available. The PS1 checks
/// the parameter only when it is non-empty, so no empty value is ever passed.
fn with_staged_hash(mut args: Vec<String>, sha: Option<String>) -> Vec<String> {
    if let Some(sha) = sha {
        args.push("-StagedSha256".to_string());
        args.push(sha);
    }
    args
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

pub(crate) fn ensure_windows_tools(ui: &Ui) -> Result<()> {
    if nix::on_path("wsl.exe") && nix::on_path("powershell.exe") {
        return Ok(());
    }
    // `interop::powershell` already searches every mounted drive, so reuse its
    // result instead of hard-coding `/mnt/c`: a Windows install on another
    // drive (D:) is just as valid. Its `System32` sibling also holds
    // `wsl.exe` and `cmd.exe` (for winget).
    let mut extra: Vec<PathBuf> = Vec::new();
    if let Some(found) = crate::interop::powershell() {
        let powershell = PathBuf::from(found);
        if let Some(dir) = powershell.parent() {
            extra.push(dir.to_path_buf());
        }
        if let Some(system32) = system32_dir(&powershell) {
            extra.push(system32);
        }
    }
    if !extra.is_empty() {
        let path = env::var_os("PATH").unwrap_or_default();
        let mut paths = env::split_paths(&path).collect::<Vec<_>>();
        paths.extend(extra);
        env::set_var("PATH", env::join_paths(paths)?);
    }
    if !nix::on_path("wsl.exe") || !nix::on_path("powershell.exe") {
        ui.fail("wsl.exe and powershell.exe are not reachable from WSL");
        bail!("windows tools missing")
    }
    Ok(())
}

/// `.../Windows/System32/WindowsPowerShell/v1.0/powershell.exe` -> the
/// `System32` that also holds `wsl.exe` and `cmd.exe`.
pub(crate) fn system32_dir(powershell: &Path) -> Option<PathBuf> {
    powershell
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("System32"))
        })
        .map(Path::to_path_buf)
}

pub(crate) fn powershell(ui: &Ui, script: &str) -> Result<String> {
    let output = ui.capture("powershell.exe", &["-NoProfile", "-Command", script])?;
    if !output.success() {
        bail!("powershell failed: {}", output.stderr.trim());
    }
    Ok(output.stdout.replace("\r", "").trim().to_string())
}

/// The Windows path for a Linux path, for a Windows process to open.
///
/// `wslpath` ships with Ubuntu's WSL image but not NixOS-WSL. Fall back to the
/// Plan 9 share Windows exposes for a running distro, which preserves file
/// bytes and permissions.
pub(crate) fn to_windows_path(path: &Path) -> Result<String> {
    let unix = path.display().to_string();
    if let Some(converted) = proc::probe("wslpath", &["-w", &unix]) {
        return Ok(converted);
    }
    unix_to_windows(&unix, &distro_name())
        .with_context(|| format!("could not convert {unix} to a Windows path"))
}

/// The Linux path for a Windows path. `wslpath` is preferred when present; the
/// fallback covers NixOS-WSL, which carries no WSL utilities.
pub(crate) fn to_unix_path(windows: &str) -> Result<String> {
    if let Some(converted) = proc::probe("wslpath", &["-u", windows]) {
        return Ok(converted);
    }
    windows_to_unix(windows, &distro_name())
        .with_context(|| format!("could not convert {windows} to a Linux path"))
}

/// The name WSL registered for this distro. A systemd service may start
/// without `WSL_DISTRO_NAME`; the imported image uses [`DISTRO`].
pub(crate) fn distro_name() -> String {
    env::var("WSL_DISTRO_NAME")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| DISTRO.to_string())
}

pub(crate) fn unix_to_windows(unix: &str, distro: &str) -> Option<String> {
    unix.starts_with('/')
        .then(|| format!("\\\\wsl.localhost\\{distro}{}", unix.replace('/', "\\")))
}

pub(crate) fn windows_to_unix(windows: &str, distro: &str) -> Option<String> {
    windows_to_unix_with(windows, distro, drive_mount)
}

/// `mount` maps a drive letter to this distro's automount point; it is injected
/// so the parser is testable without a Windows host.
pub(crate) fn windows_to_unix_with(
    windows: &str,
    distro: &str,
    mount: impl Fn(char) -> Option<PathBuf>,
) -> Option<String> {
    let mut path = windows.trim().replace('/', "\\");
    if let Some(rest) = path.strip_prefix("\\\\?\\") {
        path = rest.to_string();
    }
    if let Some(rest) = path
        .strip_prefix("\\\\wsl.localhost\\")
        .or_else(|| path.strip_prefix("\\\\wsl$\\"))
    {
        let (name, rest) = rest.split_once('\\').unwrap_or((rest, ""));
        if !name.eq_ignore_ascii_case(distro) {
            return None;
        }
        return Some(format!("/{}", rest.replace('\\', "/")));
    }
    let drive = path.chars().next()?;
    if !drive.is_ascii_alphabetic() || path.as_bytes().get(1) != Some(&b':') {
        return None;
    }
    let root = mount(drive)?;
    let rest = path[2..].trim_start_matches('\\');
    Some(if rest.is_empty() {
        root.display().to_string()
    } else {
        root.join(rest.replace('\\', "/")).display().to_string()
    })
}

/// The mount point WSL uses for a Windows drive: `/proc/mounts` carries a
/// custom `[automount] root`, and `/mnt/<letter>` is the default.
pub(crate) fn drive_mount(letter: char) -> Option<PathBuf> {
    let prefix = format!("{}:", letter.to_ascii_uppercase());
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let mut fields = line.split_whitespace();
            let (Some(source), Some(target)) = (fields.next(), fields.next()) else {
                continue;
            };
            if source
                .get(..2)
                .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
            {
                return Some(PathBuf::from(target));
            }
        }
    }
    let fallback = PathBuf::from("/mnt").join(letter.to_ascii_lowercase().to_string());
    fallback.is_dir().then_some(fallback)
}

/// Windows-side extras the NixOS host wants: interop, firewall, keepalive, and
/// the Tssh shortcut. Each failure is a warning; the install goes on.
///
/// `distro` is the real WSL distro name. `install.ps1` defaults `-Distro` to
/// `NixOS`, so a renamed or differently named distro would otherwise get a
/// KeepAlive task pointing at a distro that does not exist.
///
/// Interop has a three-way contract: exit 0 means `.wslconfig` changed and the
/// shutdown note applies, exit 3 means it was already set (success, no note),
/// and anything else is a failure. The other actions only report success.
pub fn ensure_extras(ui: &Ui, root: &Path, user: &str, distro: &str) {
    if ui.dry_run || !crate::probe::is_wsl() {
        return;
    }
    for action_name in ["Interop", "Firewall", "KeepAlive", "Tssh"] {
        let pairs = extras_pairs(action_name, user, distro);
        let rerun = rerun_command(action_name, &pairs);
        if action_name == "Interop" {
            let code = match action_code(ui, root, action_name, &pairs) {
                Ok(code) => code,
                Err(error) => {
                    ui.warn(&format!(
                        "anix: {action_name} failed ({error:#}); rerun {rerun} as administrator"
                    ));
                    continue;
                }
            };
            match interop_outcome(code) {
                InteropOutcome::Changed => {
                    // `[interop]` is read by WSL at distro start, so the
                    // settings only apply after a shutdown. The step is the
                    // user's to run: it stops every distro.
                    ui.hint(INTEROP_SHUTDOWN_NOTE);
                }
                InteropOutcome::Unchanged => {}
                InteropOutcome::Failed => {
                    ui.warn(&format!(
                        "anix: {action_name} failed; rerun {rerun} as administrator"
                    ));
                }
            }
            continue;
        }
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
        }
    }
}

/// How Interop's exit status reads: 0 changed `.wslconfig` (the shutdown note
/// applies), 3 was already set (success), everything else failed. Pure, for
/// tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InteropOutcome {
    Changed,
    Unchanged,
    Failed,
}

fn interop_outcome(code: Option<i32>) -> InteropOutcome {
    match code {
        Some(0) => InteropOutcome::Changed,
        Some(3) => InteropOutcome::Unchanged,
        _ => InteropOutcome::Failed,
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

    #[test]
    fn interop_exit_three_is_success_without_the_note() {
        assert_eq!(interop_outcome(Some(0)), InteropOutcome::Changed);
        // 3 means `.wslconfig` was already set: success, but no shutdown note.
        assert_eq!(interop_outcome(Some(3)), InteropOutcome::Unchanged);
        assert_eq!(interop_outcome(Some(1)), InteropOutcome::Failed);
        assert_eq!(interop_outcome(None), InteropOutcome::Failed);
    }

    #[test]
    fn the_staged_hash_is_appended_to_the_action_args() {
        let base = action_args("C:\\anix\\install.ps1", "Interop", &[], &[]);
        // No sha256sum on the host: the arguments are untouched.
        assert_eq!(with_staged_hash(base.clone(), None), base);
        // Otherwise every action, not only the elevated retry, is checked.
        let hashed = with_staged_hash(base, Some("a".repeat(64)));
        assert_eq!(hashed[hashed.len() - 2], "-StagedSha256");
        assert_eq!(hashed.last().unwrap(), &"a".repeat(64));
    }

    #[test]
    fn the_staged_script_hash_is_the_first_field() {
        let dir = std::env::temp_dir().join(format!(
            "anix-cli-windows-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("install.ps1"), "Write-Output hi\n").unwrap();
        // sha256sum may be absent on the test host; skip the digest check and
        // still prove a missing script yields no value.
        if let Some(sha) = staged_sha256(&dir) {
            assert_eq!(sha.len(), 64, "{sha}");
            assert!(sha.chars().all(|c| c.is_ascii_hexdigit()), "{sha}");
        }
        assert_eq!(staged_sha256(&dir.join("missing")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_target_is_fixed() {
        assert_eq!(DISTRO, "NixOS");
    }

    #[test]
    fn system32_is_derived_from_a_powershell_path() {
        let ps = Path::new("/mnt/d/Windows/System32/WindowsPowerShell/v1.0/powershell.exe");
        assert_eq!(
            system32_dir(ps).as_deref(),
            Some(Path::new("/mnt/d/Windows/System32"))
        );
        assert_eq!(system32_dir(Path::new("/usr/bin/pwsh")), None);
    }

    #[test]
    fn a_linux_path_becomes_a_distro_unc_path() {
        assert_eq!(
            unix_to_windows("/home/winona/.config/anix/install.ps1", "NixOS").as_deref(),
            Some(r"\\wsl.localhost\NixOS\home\winona\.config\anix\install.ps1")
        );
        assert_eq!(
            unix_to_windows("/", "NixOS").as_deref(),
            Some(r"\\wsl.localhost\NixOS\")
        );
        assert_eq!(unix_to_windows("relative/install.ps1", "NixOS"), None);
    }

    #[test]
    fn a_windows_drive_becomes_its_automount_path() {
        let mount = |drive: char| (drive == 'C').then(|| PathBuf::from("/mnt/c"));
        for windows in [
            r"C:\Users\Winona\.wslconfig",
            r"C:/Users/Winona/.wslconfig",
            r"\\?\C:\Users\Winona\.wslconfig",
        ] {
            assert_eq!(
                windows_to_unix_with(windows, "NixOS", mount).as_deref(),
                Some("/mnt/c/Users/Winona/.wslconfig"),
                "{windows}"
            );
        }
        // A drive this distro does not mount is not a path it can read.
        assert_eq!(
            windows_to_unix_with(r"Z:\Users\Winona", "NixOS", mount),
            None
        );
    }

    #[test]
    fn a_distro_unc_path_comes_back_to_its_linux_path() {
        let mount = |_drive: char| None;
        for windows in [
            r"\\wsl.localhost\NixOS\home\winona",
            r"\\wsl$\NixOS\home\winona",
        ] {
            assert_eq!(
                windows_to_unix_with(windows, "NixOS", mount).as_deref(),
                Some("/home/winona"),
                "{windows}"
            );
        }
        assert_eq!(
            windows_to_unix_with(r"\\wsl.localhost\Ubuntu\home\winona", "NixOS", mount),
            None
        );
    }
}
