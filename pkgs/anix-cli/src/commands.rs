use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::config::Config;
use crate::nix;
use crate::proc::{self, Mode};
use crate::secrets::Secrets;
use crate::ssh::Remote;
use crate::ui::{quote, Ui};

pub fn hooks(root: &Path) -> Result<()> {
    let output = proc::run(
        "git",
        &[
            "-C",
            &root.display().to_string(),
            "config",
            "core.hooksPath",
            ".githooks",
        ],
        Mode::Capture,
    )?;
    if !output.success() {
        bail!("could not install the git hooks");
    }
    Ok(())
}

pub fn rebuild(
    ui: &Ui,
    root: &Path,
    host: Option<&str>,
    update: bool,
    cfg: &Config,
) -> Result<u8> {
    let host = host.unwrap_or(if env::consts::OS == "macos" {
        "amac"
    } else {
        "anix"
    });
    // The flake imports the sops module only when the file exists, so a
    // missing file switches the host without secrets and without an error.
    // `anix install` lets the user decline secret creation, so this warns
    // rather than fails: a hard error would leave that user able to install
    // but unable to rebuild afterwards.
    let secrets = root.join("local/secrets/secrets.yaml");
    let secrets_len = secrets.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    if secrets_len == 0 && root.join(crate::config::CONFIG_RELATIVE).exists() {
        ui.warn(&format!(
            "{} is missing or empty; the switch will omit sops (mac-builder key, auto-login). Run anix install to create it.",
            secrets.display()
        ));
    }
    let nix = nix::Nix::new(ui, root, if host == "amac" { "amac" } else { "anix" });

    match host {
        "anix" => {
            if env::consts::OS != "linux" {
                bail!("anix is the NixOS-WSL host; rebuild it on Linux");
            }
            if !nix::on_path("nixos-rebuild") {
                bail!("nixos-rebuild is not on PATH (is this NixOS?)");
            }
            // Move every input to its latest revision before anything
            // switches. A failure aborts here, so a stale or broken lock
            // never reaches a switch.
            if update {
                update_lock(ui, root)?;
            }
            // `anix rebuild` is a switch too. Keep the host sops recipient
            // current before sops-nix activation, after every check that can
            // still abort and immediately before the switch.
            if !ui.dry_run {
                let secrets = crate::secrets::Secrets::new(&nix);
                crate::install::ensure_host_recipient(ui, &secrets)?;
            }
            // A rebuild is also a switch: rename Windows first, then repair
            // the Linux node's DNS label afterwards.
            let windows_named = crate::tailscale::prepare_host_switch(ui, root)?;
            let flake = format!("{}#anix", nix.flake());
            // `/tmp` is a tmpfs and a from-source build fills it, which
            // shows up as SIGBUS or EIO. `/var/lib/anix-build` and
            // `/var/lib/anix-tmp` are on the root disk, and their parent
            // `/var/lib` is 0755, not world-writable: Nix refuses a build
            // directory whose parent is world-writable, which is why this
            // lives under /var/lib and not `/var/tmp`.
            let tmp = ui.run("sudo", &["install", "-d", "-m", "700", "/var/lib/anix-tmp"])?;
            if !tmp.ok() {
                bail!("could not create /var/lib/anix-tmp for the Nix build TMPDIR");
            }
            let made =
                ui.run("sudo", &["install", "-d", "-m", "755", "/var/lib/anix-build"])?;
            if !made.ok() {
                bail!("could not create /var/lib/anix-build for the Nix build directory");
            }
            let ran = ui.run(
                "sudo",
                &[
                    "env",
                    "TMPDIR=/var/lib/anix-tmp",
                    "nixos-rebuild",
                    "switch",
                    "--flake",
                    &flake,
                    "--option",
                    "build-dir",
                    "/var/lib/anix-build",
                ],
            )?;
            if ran.ok() {
                // The switch already applied, so the post-switch steps only
                // warn. Retry a failed pre-switch Windows pass before the
                // Linux rename so it can release `anix`; a successful pass
                // needs no second elevated action.
                if !windows_named
                    && crate::host::HostFlags::load(root)
                        .unwrap_or_default()
                        .tailscale
                {
                    let _ = crate::tailscale::ensure_windows_node(ui, root);
                }
                crate::tailscale::repair_host_name(ui, root);
                Ok(0)
            } else {
                // A status 4 (applied with failed units) or a real failure
                // returns 1 and deliberately skips the post-switch hooks.
                Ok(1)
            }
        }
        "amac" => {
            if env::consts::OS == "macos" {
                if !nix::on_path("darwin-rebuild") {
                    bail!("darwin-rebuild is not on PATH (is nix-darwin installed?)");
                }
                if update {
                    update_lock(ui, root)?;
                }
                return rebuild_mac_local(ui, &nix);
            }
            if ui.dry_run {
                if update {
                    update_lock(ui, root)?;
                }
                ui.info(&format!(
                    "would check the architecture of {} and sync the checkout",
                    cfg.mac_host
                ));
                ui.info("would run sudo darwin-rebuild switch on the Mac");
                return Ok(0);
            }
            let arch = remote(
                ui,
                &[
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=5",
                    cfg.mac_host.as_str(),
                    "uname -m",
                ],
            )?;
            let attr = match arch.trim() {
                "arm64" => "amac",
                "x86_64" => {
                    ui.warn("amac is Intel; nixpkgs 26.05 is the last release for x86_64-darwin");
                    "amac-intel"
                }
                other => bail!("unsupported Mac architecture: {other}"),
            };
            if update {
                update_lock(ui, root)?;
            }
            // `anix rebuild amac` is a switch too; keep the Mac's host-local
            // flags and enrolment record, and make sure its host key is a
            // recipient before the synced checkout activates sops.
            if !ui.dry_run {
                add_remote_mac_recipient(ui, root, cfg)?;
            }
            ui.step(&format!("syncing the checkout to {}", cfg.mac_host));
            let tar = format!(
                "tar -C {} --exclude=.git --exclude='./pkgs/*/target' --exclude='./result*' --exclude=./local/host.toml --exclude=./local/rex-enrol.json --exclude=./local/rex-enrol.lock -cf - .",
                quote(&root.display().to_string())
            );
            let ssh = ui.command(
                "ssh",
                &[
                    cfg.mac_host.as_str(),
                    "set -e; mkdir -p \"$HOME/.config/anix\"; tar -xf - -C \"$HOME/.config/anix\"",
                ],
            );
            let ran = ui.run("sh", &["-c", &format!("{tar} | {ssh}")])?;
            if !ran.ok() {
                bail!("could not sync the checkout to amac");
            }
            let command = format!(
                "set -euo pipefail; cd ~/.config/anix; sudo darwin-rebuild switch --flake \"path:$HOME/.config/anix#{attr}\""
            );
            let ran = ui.run("ssh", &["-t", cfg.mac_host.as_str(), &command])?;
            Ok(if ran.ok() { 0 } else { 1 })
        }
        other => bail!("unknown host: {other}"),
    }
}

/// Move the flake inputs to their latest revisions. The lock is written in the
/// checkout, so the switch (and, for amac, the synced copy) uses it.
fn update_lock(ui: &Ui, root: &Path) -> Result<()> {
    let checkout = root.display().to_string();
    let args = ["flake", "update", "--flake", checkout.as_str()];
    if ui.dry_run {
        ui.info(&format!("would run {}", ui.command("nix", &args)));
        return Ok(());
    }
    let ran = ui.run("nix", &args)?;
    if !ran.ok() {
        bail!("nix flake update failed; no switch ran");
    }
    Ok(())
}

fn rebuild_mac_local(ui: &Ui, nix: &nix::Nix) -> Result<u8> {
    if !nix::on_path("darwin-rebuild") {
        bail!("darwin-rebuild is not on PATH (is nix-darwin installed?)");
    }
    crate::install::ensure_mac_recipient(ui, nix)?;
    let attr = match std::env::consts::ARCH {
        "aarch64" => "amac",
        "x86_64" => {
            ui.warn("this Mac is Intel; nixpkgs 26.05 is the last release for x86_64-darwin");
            "amac-intel"
        }
        other => bail!("unsupported Mac architecture: {other}"),
    };
    let flake = format!("{}#{attr}", nix.flake());
    let ran = ui.run("sudo", &["darwin-rebuild", "switch", "--flake", &flake])?;
    Ok(if ran.ok() { 0 } else { 1 })
}

fn remote(ui: &Ui, args: &[&str]) -> Result<String> {
    let output = ui.capture("ssh", args)?;
    if !output.success() {
        bail!("ssh failed: {}", output.stderr.trim());
    }
    Ok(output.stdout)
}

/// A remote `anix rebuild amac` is a switch too. Add the Mac host key as a
/// sops recipient locally before the synced checkout is switched, matching
/// `anix mac` and a local `anix rebuild`.
fn add_remote_mac_recipient(ui: &Ui, root: &Path, cfg: &Config) -> Result<()> {
    let nix = nix::Nix::new(ui, root, "anix");
    let secrets = Secrets::new(&nix);
    let file = secrets.file();
    let text = match fs::read_to_string(&file) {
        Ok(text) if !text.trim().is_empty() => text,
        Ok(_) => {
            let target = crate::host::write_target(&file)?;
            match fs::remove_file(&target) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("could not remove {}", target.display()));
                }
            }
            ui.warn("removed the empty secrets file; sops is not activated");
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", file.display()));
        }
    };
    let public = remote(
        ui,
        &[
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=5",
            cfg.mac_host.as_str(),
            "cat /etc/ssh/ssh_host_ed25519_key.pub",
        ],
    )?;
    let public = public.trim();
    if !public.starts_with("ssh-") {
        bail!(
            "could not read the Mac host key; run `anix mac` first so the host key exists"
        );
    }
    let recipient = secrets.ssh_to_age(public)?;
    // `anix mac` copies the encrypted file and the Mac host key, but not the
    // personal age key. If this Mac is already a recipient, a rebuild must
    // not demand that key or re-encrypt the file.
    if text.contains(&recipient) {
        ui.info(&format!("amac recipient: {recipient}"));
        return Ok(());
    }
    // A restored checkout can be missing .sops.yaml; recreate it before
    // add_recipient reads it.
    let personal = secrets.ensure_personal_key(false)?;
    secrets.ensure_sops_personal(&personal)?;
    ui.info(&format!("amac recipient: {recipient}"));
    secrets.add_recipient("amac", &recipient)?;
    Ok(())
}

pub fn mount_src(ui: &Ui, cfg: &Config) -> Result<u8> {
    if env::consts::OS != "macos" {
        bail!("mount-src runs on macOS");
    }
    let name = Path::new(&cfg.projects_dir)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .context("empty project root")?;
    let mount = env::var("ANIX_MOUNT_POINT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(&name)
        });
    let host = env::var("ANIX_NFS_HOST").unwrap_or_else(|_| "anix".to_string());

    if mounted(&mount) {
        ui.info(&format!("already mounted at {}", mount.display()));
        return Ok(0);
    }

    ui.step(&format!("mounting {host}:/ at {}", mount.display()));
    fs::create_dir_all(&mount)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut ready = false;
    while std::time::Instant::now() < deadline {
        if proc::run("nc", &["-z", "-G", "5", &host, "2049"], Mode::Capture)
            .map(|output| output.success())
            .unwrap_or(false)
        {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    if !ready {
        bail!("{host}:2049 is not reachable after 60 seconds");
    }

    let options = "vers=4.1,resvport,rw,noowners,hard,intr,rsize=131072,wsize=131072,bg";
    let ran = ui.run(
        "sudo",
        &[
            "mount_nfs",
            "-o",
            options,
            &format!("{host}:/"),
            &mount.display().to_string(),
        ],
    )?;
    Ok(if ran.ok() { 0 } else { 1 })
}

fn mounted(point: &Path) -> bool {
    proc::run("mount", &[], Mode::Capture)
        .map(|output| {
            output.stdout.lines().any(|line| {
                line.split_whitespace()
                    .nth(2)
                    .map(|seen| Path::new(seen) == point)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

pub fn projects(ui: &Ui, cfg: &Config, names: &[String], dry_run: bool) -> Result<u8> {
    let home = env::var("HOME").context("HOME is not set")?;
    let root = if cfg.projects_dir.starts_with('/') {
        PathBuf::from(&cfg.projects_dir)
    } else {
        Path::new(&home).join(&cfg.projects_dir)
    };
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    if names.is_empty() {
        ui.info(&format!("candidate directories in {home} (contain .git):"));
        let mut found = false;
        for entry in fs::read_dir(&home)? {
            let entry = entry?;
            let path = entry.path();
            let candidate = entry.file_name().to_string_lossy().into_owned();
            if !path.is_dir() || candidate == name || !path.join(".git").exists() {
                continue;
            }
            ui.note(&candidate);
            found = true;
        }
        if !found {
            ui.note("(none)");
        }
        bail!("rerun with one or more names: anix projects name...");
    }

    if dry_run {
        ui.info(&format!("would create {}", root.display()));
    } else {
        fs::create_dir_all(&root)?;
    }

    for candidate in names {
        if candidate.is_empty() || candidate.contains('/') || candidate == "." || candidate == ".."
        {
            ui.warn(&format!("skipping invalid name: {candidate}"));
            continue;
        }
        if candidate == "anix" {
            bail!("refusing to migrate anix; the repo must stay where it is");
        }
        let old = Path::new(&home).join(candidate);
        let new = root.join(candidate);
        if old.is_symlink() {
            ui.note(&format!("skip: {} is already a symlink", old.display()));
            continue;
        }
        if new.exists() && !old.exists() {
            if dry_run {
                ui.info(&format!(
                    "would link {} -> {}",
                    old.display(),
                    new.display()
                ));
            } else {
                std::os::unix::fs::symlink(&new, &old)?;
            }
        } else if old.exists() && !new.exists() {
            if dry_run {
                ui.info(&format!(
                    "would move {} to {} and link",
                    old.display(),
                    new.display()
                ));
            } else {
                fs::rename(&old, &new)?;
                std::os::unix::fs::symlink(&new, &old)?;
            }
        } else if old.exists() && new.exists() {
            ui.warn(&format!(
                "both {} and {} exist; skipping",
                old.display(),
                new.display()
            ));
        } else {
            ui.warn(&format!(
                "neither {} nor {} exists",
                old.display(),
                new.display()
            ));
        }
    }
    Ok(0)
}

#[derive(Debug, clap::Args)]
pub struct IosArgs {
    /// Project path on the Mac, absolute or under the project root.
    pub project: String,
    /// Xcode scheme to build.
    pub scheme: String,
    /// Device UDID; required unless --build-only.
    pub device: Option<String>,
    #[arg(long)]
    pub build_only: bool,
    #[arg(long, default_value = "Release")]
    pub configuration: String,
}

pub fn ios(ui: &Ui, cfg: &Config, args: IosArgs) -> Result<u8> {
    if !args.build_only && args.device.is_none() {
        bail!("a device UDID is required unless --build-only is set");
    }
    let body = format!(
        r#"set -euo pipefail
project={project}
scheme={scheme}
udid={udid}
configuration={configuration}
build_only={build_only}
if [[ "$project" != /* ]]; then
  project="${{ANIX_SRC_ROOT:-$HOME/src}}/$project"
fi
[[ -d "$project" ]] || {{ echo "error: project directory not found: $project" >&2; exit 1; }}
command -v xcodebuild >/dev/null || {{ echo "error: xcodebuild not found" >&2; exit 1; }}
shopt -s nullglob
workspaces=("$project"/*.xcworkspace)
xcodeproj=("$project"/*.xcodeproj)
target_args=()
if (( ${{#workspaces[@]}} > 0 )); then target_args=(-workspace "${{workspaces[0]}}");
elif (( ${{#xcodeproj[@]}} > 0 )); then target_args=(-project "${{xcodeproj[0]}}");
else echo "error: no .xcworkspace or .xcodeproj at the root of $project" >&2; exit 1; fi
derived="$(mktemp -d "${{TMPDIR:-/tmp}}/anix-ios.XXXXXX")"
trap 'rm -rf "$derived"' EXIT
common=("${{target_args[@]}}" -scheme "$scheme" -configuration "$configuration" -destination "generic/platform=iOS" -derivedDataPath "$derived")
xcodebuild "${{common[@]}}" -allowProvisioningUpdates build
settings="$(xcodebuild "${{common[@]}}" -showBuildSettings)"
build_dir="$(printf '%s\n' "$settings" | awk -F' = ' '/ TARGET_BUILD_DIR = / {{ print $2; exit }}')"
product="$(printf '%s\n' "$settings" | awk -F' = ' '/ FULL_PRODUCT_NAME = / {{ print $2; exit }}')"
[[ -n "$build_dir" && -n "$product" ]] || {{ echo "error: could not read the build settings" >&2; exit 1; }}
app="$build_dir/$product"
if [[ $build_only -eq 1 ]]; then
  echo "built $app"; exit 0
fi
xcrun devicectl device install app --device "$udid" "$app"
"#,
        project = quote(&args.project),
        scheme = quote(&args.scheme),
        udid = quote(args.device.as_deref().unwrap_or("")),
        configuration = quote(&args.configuration),
        build_only = if args.build_only { 1 } else { 0 },
    );

    if env::consts::OS == "macos" {
        let ran = ui.run("bash", &["-c", &body])?;
        return Ok(if ran.ok() { 0 } else { 1 });
    }

    // The Mac mounts the shared export at /Users/<amac>/<last segment of
    // projectsDir>; the Linux path does not exist there.
    let remote_root = match env::var("ANIX_SRC_ROOT") {
        Ok(value) if !value.is_empty() => value,
        _ => {
            let name = Path::new(&cfg.projects_dir)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.is_empty())
                .context("empty project root")?;
            format!("/Users/{}/{}", cfg.amac, name)
        }
    };
    // Send the script on stdin to `bash -s`: ssh joins the remaining argv with
    // spaces and the Mac's login shell re-parses it, which would drop
    // `set -euo pipefail` and the failing exit status.
    let script = format!("export ANIX_SRC_ROOT={};\n{body}", quote(&remote_root));
    let remote = Remote::with_key(ui, &cfg.mac_host, &cfg.amac, None)?;
    let ran = remote.key_run_stdin("bash -s", script.as_bytes())?;
    Ok(if ran.ok() { 0 } else { 1 })
}
