use std::env;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::config;
use crate::nix::{self, Nix};
use crate::proc::{self, Mode};
use crate::secrets::{self, Secrets};
use crate::ssh::{Askpass, Remote};
use crate::ui::Ui;

pub struct Options {
    pub no_first_switch: bool,
    pub disable_filevault: bool,
    pub minimal: bool,
}

/// Re-load the old Rex agents if `anix mac` stops after booting them out but
/// before the first switch finishes. Without this, a copy/SSH/swap failure
/// leaves the Rex LaunchAgents unloaded until someone notices.
struct RexAgentsGuard<'a, 'b> {
    remote: &'a Remote<'b>,
    armed: bool,
}

impl Drop for RexAgentsGuard<'_, '_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = self.remote.key_run(&[
            "for label in anix-rex-login anix-rex-retry; do plist=\"$HOME/Library/LaunchAgents/$label.plist\"; if [ -f \"$plist\" ]; then launchctl bootstrap \"gui/$(id -u)\" \"$plist\" >/dev/null 2>&1 || true; fi; done",
        ]);
    }
}

const NIX_MAC: &str = "/nix/var/nix/profiles/default/bin/nix";

const AUTHORIZE_KEY: &str = r#"set -e; mkdir -p "$HOME/.ssh"; chmod 700 "$HOME/.ssh"; touch "$HOME/.ssh/authorized_keys"; chmod 600 "$HOME/.ssh/authorized_keys"; key=$(cat); if ! grep -qxF "$key" "$HOME/.ssh/authorized_keys"; then [ -z "$(tail -c 1 "$HOME/.ssh/authorized_keys")" ] || printf "\n" >> "$HOME/.ssh/authorized_keys"; printf "%s\n" "$key" >> "$HOME/.ssh/authorized_keys"; fi"#;

const PMSET: &str = r#"set -eu
if ! sudo pmset -a disablesleep 1 sleep 0 hibernatemode 0 standby 0 autopoweroff 0; then
  echo "warning: pmset rejected disablesleep (common on Intel Macs); applying the rest" >&2
  sudo pmset -a sleep 0 hibernatemode 0 standby 0 autopoweroff 0 || true
fi
# A previous install may have armed wake-on-LAN or restart-after-power-failure.
# Clear both so a thermal shutdown cannot become a reboot loop.
sudo pmset -a womp 0 autorestart 0 2>/dev/null || true
"#;

const SCREEN_SHARING: &str = r#"set -eu
sudo launchctl enable system/com.apple.screensharing
sudo launchctl bootstrap system /System/Library/LaunchDaemons/com.apple.screensharing.plist 2>/dev/null || true
sudo launchctl kickstart -k system/com.apple.screensharing 2>/dev/null || true
"#;

const INSTALL_NIX: &str = r#"set +e
arch=$(uname -m)
if [ "$arch" = x86_64 ]; then
  # Nix 2.36 dropped x86_64-darwin. Pin the last Intel build instead of the
  # rolling installer, which now has no binary for this platform.
  version=2.35.0
  tarball="$HOME/anix-nix-$version.tar.xz"
  dir="$HOME/anix-nix-$version"
  url="https://releases.nixos.org/nix/nix-$version/nix-$version-x86_64-darwin.tar.xz"
  curl --proto '=https' --tlsv1.2 -fsSL "$url" -o "$tarball"
  if [ $? -ne 0 ]; then
    echo "could not download Nix $version for x86_64-darwin" >&2
    exit 1
  fi
  actual=$(shasum -a 256 "$tarball" | awk '{print $1}')
  if [ "$actual" != "26b3056254c95fc818c55a9d1c998048ae8f98968eda4ded7d91bba8392e1fe5" ]; then
    echo "Nix $version checksum mismatch" >&2
    rm -rf "$tarball" "$dir"
    exit 1
  fi
  rm -rf "$dir"
  mkdir -p "$dir"
  tar -xf "$tarball" -C "$dir"
  if [ $? -ne 0 ]; then
    echo "could not extract Nix $version" >&2
    rm -rf "$tarball" "$dir"
    exit 1
  fi
  sudo "$dir/nix-$version-x86_64-darwin/install" --daemon
  status=$?
  rm -rf "$dir" "$tarball"
else
  sh "$HOME/anix-nix-install.sh" --daemon
  status=$?
  rm -f "$HOME/anix-nix-install.sh"
fi
set -e
exit "$status"
"#;

const DISABLE_FILEVAULT: &str = r#"set -eu
user="@MAC_USER@"
if fdesetup status 2>/dev/null | grep -qi "filevault is off"; then
  echo "FileVault is already off"
  exit 0
fi
uuid=$(printf '%s\n' "$ANIX_MAC_SUDO_PASSWORD" \
  | command sudo -S -p '' fdesetup list 2>/dev/null \
  | awk -F'[, ]+' -v user="$user" '$1 == user {print $2; exit}')
if [ -z "$uuid" ]; then
  echo "no FileVault user named $user" >&2
  exit 1
fi
device=$(diskutil info /System/Volumes/Data 2>/dev/null | awk -F': *' '/Device Identifier/ {print $2; exit}')
if [ -z "$device" ]; then
  echo "cannot find the Data volume" >&2
  exit 1
fi
# fdesetup has no non-interactive disable flag. diskutil takes the passphrase
# on stdin; sudo reads the first line and diskutil reads the second.
printf '%s\n%s\n' "$ANIX_MAC_SUDO_PASSWORD" "$ANIX_MAC_SUDO_PASSWORD" \
  | command sudo -S -p '' diskutil apfs decryptVolume "/dev/$device" -user "$uuid" -stdinpassphrase
"#;

const INSTALL_CLT: &str = r#"set -eu
marker=/tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress
sudo() { printf '%s\n' "$ANIX_MAC_SUDO_PASSWORD" | command sudo -S -p '' "$@"; }
cleanup() { sudo rm -f "$marker"; }
trap cleanup EXIT
sudo touch "$marker"
label=$(sudo softwareupdate -l 2>&1 \
  | awk -F'Label: ' '/^\* Label: .*Command Line Tools/ {print $2; exit}' \
  | sed 's/[[:space:]]*$//')
if [ -z "$label" ]; then
  echo "no Command Line Tools update found" >&2
  exit 1
fi
sudo softwareupdate -i "$label" --verbose --agree-to-license
"#;

/// Install the Command Line Tools without the GUI installer. `softwareupdate`
/// blocks until the tools are installed, so a `--yes` run has no dialog to
/// click.
pub fn install_clt_local(ui: &Ui, password: &str) -> Result<()> {
    let status = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(INSTALL_CLT)
        .env("ANIX_MAC_SUDO_PASSWORD", password)
        .status()
        .context("could not start softwareupdate")?;
    if !status.success() {
        let installed = std::process::Command::new("xcode-select")
            .arg("-p")
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !installed {
            bail!("softwareupdate could not install the Command Line Tools");
        }
    }
    ui.ok("the Command Line Tools are installed");
    Ok(())
}

/// Disable FileVault on the machine this process runs on. The remote path uses
/// the same script over SSH; this keeps a local `anix install` from leaving
/// auto-login broken.
pub fn disable_filevault_local(ui: &Ui, password: &str, user: &str) -> Result<()> {
    let script = DISABLE_FILEVAULT.replace("@MAC_USER@", user);
    let mut child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .env("ANIX_MAC_SUDO_PASSWORD", password)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("could not start FileVault decryption")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(format!("{password}\n{password}\n").as_bytes())?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!(
            "FileVault disable failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    ui.ok("FileVault decryption started");
    wait_filevault_off(ui)
}

/// Verify that the Mac will come back to a GUI session after a reboot. Used
/// before the app -> daemon transition reboots a remote Mac: FileVault must be
/// off, and auto-login must actually be configured for `user`.
pub(crate) fn ensure_autologin_local(ui: &Ui, user: &str, password: &str) -> Result<()> {
    let filevault = std::process::Command::new("fdesetup")
        .arg("status")
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).to_lowercase())
        .unwrap_or_default();
    if !filevault.contains("filevault is off.") {
        bail!(
            "FileVault is on; disable it and verify auto-login before rebooting a remote Mac"
        );
    }
    let verify = VERIFY_AUTOLOGIN.replace("@MAC_USER@", user);
    let verified = || {
        std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&verify)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    };
    if verified() {
        ui.ok("auto-login verified");
        return Ok(());
    }
    let sudo = std::process::Command::new("sudo")
        .arg("-v")
        .status()
        .context("could not run sudo to enable auto-login")?;
    if !sudo.success() {
        bail!("sudo authentication failed while enabling auto-login");
    }
    let script = format!(
        "IFS= read -r pw; printf '%s\n' \"$pw\" | /usr/sbin/sysadminctl -autologin set -userName {} -password -",
        crate::ssh::shell_word(user)
    );
    let mut child = std::process::Command::new("sudo")
        .args(["/bin/sh", "-c", &script])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .context("could not run sysadminctl for auto-login")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(format!("{password}\n").as_bytes())?;
    }
    let status = child.wait()?;
    if !status.success() || !verified() {
        bail!(
            "auto-login verification failed; refusing to reboot until {} can log in automatically",
            user
        );
    }
    ui.ok("auto-login verified");
    Ok(())
}

/// Wait for FileVault to finish decrypting, whether this run started it or
/// found it already in progress.
pub fn wait_filevault_off(ui: &Ui) -> Result<()> {
    for _ in 0..2160 {
        let status = std::process::Command::new("fdesetup")
            .arg("status")
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).to_lowercase())
            .unwrap_or_default();
        if status.contains("filevault is off.") {
            ui.ok("FileVault is off");
            return Ok(());
        }
        sleep(Duration::from_secs(5));
    }
    bail!("FileVault decryption is still running")
}

const VERIFY_AUTOLOGIN: &str = r#"set -eu
fail=0
size=$(stat -f%z /etc/kcpassword 2>/dev/null || echo 0)
if [ "${size:-0}" -le 0 ]; then
  echo "/etc/kcpassword is missing or empty"
  fail=1
fi
auto_user=$(defaults read /Library/Preferences/com.apple.loginwindow autoLoginUser 2>/dev/null || true)
if [ "$auto_user" != "@MAC_USER@" ]; then
  echo "autoLoginUser is '${auto_user:-unset}', expected @MAC_USER@"
  fail=1
fi
token=$(sysadminctl -secureTokenStatus @MAC_USER@ 2>&1 || true)
case "$token" in
  *ENABLED*|*enabled*) ;;
  *) echo "secure token is not enabled for @MAC_USER@: $token"; fail=1 ;;
esac
[ "$fail" -eq 0 ]
"#;

/// The first nix-darwin switch runs in a GUI Terminal so macOS can show the
/// App Management prompt. Shared by `anix mac` (terminal opened over SSH) and
/// local `anix install` running in an SSH session.
pub(crate) fn first_switch_script(root: &str) -> String {
    let root = crate::ssh::shell_word(root);
    [
        r#"#!/bin/zsh
set -euo pipefail
export PATH=/nix/var/nix/profiles/default/bin:$PATH
root="#,
        &root,
        r#"
dir="$HOME/anix-first-switch"
mkdir -p "$dir"
rm -f "$dir/post.ok" "$dir/post.fail"
password_file="$dir/.password"
if [ ! -s "$password_file" ]; then
  echo "missing first-switch password; rerun anix install or anix mac" >&2
  date > "$dir/post.fail"
  exit 1
fi
cleanup() { rm -f "$password_file"; }
trap cleanup EXIT
# Terminal opens a new tty, so the install's sudo timestamp is gone. Feed the
# password on stdin once; sudo caches it for this tty and darwin-rebuild's own
# sudo calls then run without a prompt.
sudo() { printf '%s\n' "$(cat "$password_file")" | command sudo -S "$@"; }
exec > >(tee -a "$dir/first-switch.log") 2>&1
if command -v caffeinate >/dev/null 2>&1; then
  caffeinate -dimsu -w $$ &
fi
trap 'date > "$dir/post.fail"' ZERR
for f in /etc/nix/nix.conf /etc/nix/nix.custom.conf /etc/bashrc /etc/zshrc /etc/zprofile /etc/shells; do
  if [ -e "$f" ] && [ ! -e "$f.before-nix-darwin" ]; then
    sudo mv "$f" "$f.before-nix-darwin"
  fi
done
case "$(uname -m)" in
  arm64) flake_attr=amac ;;
  x86_64)
    flake_attr=amac-intel
    echo "warning: this Mac is Intel; nixpkgs 26.05 is the last release that supports x86_64-darwin" >&2
    ;;
  *)
    echo "error: unsupported Mac architecture: $(uname -m)" >&2
    exit 1
    ;;
esac
sudo mkdir -p /etc/nix
sudo env PATH="/nix/var/nix/profiles/default/bin:$PATH" \
  NIX_CONFIG='experimental-features = nix-command flakes' \
  nix run github:LnL7/nix-darwin/nix-darwin-26.05#darwin-rebuild -- \
  switch --flake "path:$root#$flake_attr"
date > "$dir/post.ok"
"#,
    ]
    .concat()
}

/// Run the first switch from an SSH session by opening Terminal on the Mac's
/// logged-in desktop. `sshd` cannot own the App Management prompt; a script
/// hosted by Terminal can. The CLI waits for the same `post.ok`/`post.fail`
/// markers `anix mac` uses.
pub(crate) fn first_switch_via_terminal(ui: &Ui, root: &Path) -> Result<()> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")?;
    let user = crate::config::current_user();
    let uid = proc::probe("id", &["-u"]).unwrap_or_default();
    let console = proc::probe("stat", &["-f%u", "/dev/console"]).unwrap_or_default();
    if uid.trim().is_empty() || console.trim() != uid.trim() {
        bail!(
            "no GUI session for {user} on /dev/console; log in at the Mac desktop or enable auto-login, then rerun"
        );
    }
    let nix = Nix::new(ui, root, "amac");
    let secrets = Secrets::new(&nix);
    let password = secrets
        .get("mac-login-password")
        .unwrap_or_default()
        .trim_end_matches('\n')
        .to_string();
    if password.is_empty() {
        bail!(
            "mac-login-password is empty; store the Mac login password so the SSH first switch can run sudo in Terminal"
        );
    }
    let dir = home.join("anix-first-switch");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)
        .with_context(|| format!("could not create {}", dir.display()))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let script_path = dir.join("first-switch.command");
    fs::write(
        &script_path,
        first_switch_script(&root.display().to_string()),
    )
    .with_context(|| format!("could not write {}", script_path.display()))?;
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))?;
    let password_path = dir.join(".password");
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&password_path)
            .with_context(|| format!("could not write {}", password_path.display()))?;
        file.write_all(format!("{password}\n").as_bytes())?;
        file.sync_all()?;
    }
    let _ = fs::remove_file(dir.join("post.ok"));
    let _ = fs::remove_file(dir.join("post.fail"));

    ui.step("Opening Terminal for the first switch");
    ui.detail("approve App Management for Terminal in the Mac desktop session");
    let script_arg = script_path.display().to_string();
    let opened = ui.run("/usr/bin/open", &["-a", "Terminal", &script_arg])?;
    if !opened.ok() {
        let _ = fs::remove_file(&password_path);
        bail!(
            "could not open Terminal.app; log in at the Mac desktop or run `anix install` from Terminal there"
        );
    }

    ui.step("Waiting for the Mac first switch");
    let log = dir.join("first-switch.log");
    for attempt in 1..=540 {
        if dir.join("post.ok").exists() {
            ui.ok("Mac first switch finished");
            return Ok(());
        }
        if dir.join("post.fail").exists() {
            let _ = fs::remove_file(&password_path);
            if let Ok(text) = fs::read_to_string(&log) {
                let lines: Vec<&str> = text
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .collect();
                for line in lines.iter().rev().take(8).rev() {
                    ui.hint(line);
                }
            }
            bail!("the first switch failed; read {}", log.display());
        }
        if attempt % 60 == 0 {
            ui.detail(&format!(
                "still running after {} minutes; the first switch compiles Herdr from source",
                attempt / 6
            ));
        }
        sleep(Duration::from_secs(10));
    }
    let _ = fs::remove_file(&password_path);
    bail!("timed out waiting for the first switch; read {}", log.display());
}

pub fn run(ui: &Ui, options: &Options) -> Result<u8> {
    let cwd = env::current_dir()?;
    let root = config::checkout_root(&cwd).context("anix checkout not found")?;
    let loaded = config::load_from(&root);
    if let Some(error) = &loaded.error {
        bail!("local/anix.toml: {error}");
    }
    let config = loaded.config.clone();
    validate(&config.mac_host, "mac host")?;
    validate(&config.amac, "mac user")?;

    // A dry run must not need keys or tools; a fresh Mac inspects the plan
    // before it has either.
    if ui.dry_run {
        ui.detail(&format!(
            "Mac host {}, user {}",
            config.mac_host, config.amac
        ));
        ui.hint("check SSH, install Nix if missing, copy ~/.config/anix, add the amac recipient,");
        ui.hint("keep the Mac awake, enable Screen Sharing, and verify 5900 locally and remotely");
        if options.disable_filevault {
            ui.hint("disable FileVault and wait for decryption");
        } else {
            ui.hint("keep FileVault on (--keep-filevault); auto-login will not work");
        }
        if options.minimal {
            ui.hint("seed Tailscale and Rex off for the first switch");
        }
        ui.hint("set auto-login from mac-login-password, verify it, then open the first switch");
        return Ok(0);
    }

    let personal = secrets::personal_key()?;
    if !is_nonempty(&personal) {
        bail!("missing personal age key; run anix install to restore it from Apple Passwords");
    }
    if !is_nonempty(&secrets::secrets_file(&root)) {
        bail!(
            "missing {}; run anix install first",
            secrets::secrets_file(&root).display()
        );
    }
    let builder = secrets::builder_key()?;
    let builder_pub = builder.with_extension("pub");
    if !is_nonempty(&builder) || !is_nonempty(&builder_pub) {
        bail!("missing {}; run anix install first", builder.display());
    }

    nix::require(ui)?;
    let nix = Nix::new(ui, &root, crate::probe::host());
    let secrets = Secrets::new(&nix);
    let remote = Remote::new(ui, &config.mac_host, &config.amac)?;

    let (password, prompted) = read_password(ui, &secrets)?;

    if let Some(code) = nfs_gate(ui)? {
        return Ok(code);
    }

    ui.step(&format!("Connecting to {}", remote.target()));
    connect(ui, &remote, &password)?;

    ui.step(&format!("Authorizing the builder key for {}", config.amac));
    let pubkey = fs::read_to_string(&builder_pub)
        .with_context(|| format!("cannot read {}", builder_pub.display()))?;
    authorize_key(ui, &remote, &password, &pubkey)?;
    let mut key_ok = false;
    for _ in 0..3 {
        if remote.key_ok() {
            key_ok = true;
            break;
        }
        sleep(Duration::from_secs(2));
    }
    if !key_ok {
        bail!(
            "the builder key is not authorized for {}; check ~/.ssh/authorized_keys on the Mac",
            remote.target()
        );
    }
    ui.ok("key-only SSH works");

    let remote_has_app = remote
        .key_capture(&["test", "-d", "/Applications/Tailscale.app"])
        .map(|output| output.success())
        .unwrap_or(false);

    let arch = remote
        .key_capture(&["uname", "-m"])
        .ok()
        .map(|output| output.stdout.trim().to_string())
        .unwrap_or_default();
    match arch.as_str() {
        "arm64" => ui.detail("Mac architecture: arm64"),
        "x86_64" => {
            ui.warn("this Mac is Intel (x86_64). nixpkgs 26.05 is the last release that");
            ui.warn("supports x86_64-darwin, so Nix security updates stop after 2026.");
        }
        _ => bail!("unsupported Mac architecture: {arch}"),
    }

    if !ui.assume_yes
        && !ui.ask(
            &format!("Enable Screen Sharing and keep {} awake now?", config.mac_host),
            true,
        )?
    {
        bail!("the Mac was not prepared; rerun when ready");
    }

    ui.step(&format!("Keeping {} awake", config.mac_host));
    let ran = remote.sudo(&password, PMSET)?;
    if !ran.ok() {
        ui.warn("pmset failed; the Mac may sleep during the first switch");
    }

    if prompted {
        ui.step("Storing mac-login-password in sops");
        secrets.set_value("mac-login-password", &password)?;
        let stored = secrets.get("mac-login-password").unwrap_or_default();
        if stored != password {
            bail!("mac-login-password was not stored correctly; rerun without --yes to be prompted again");
        }
        ui.ok("mac-login-password stored");
    }

    if let Some(code) = enable_screen_sharing(ui, &remote, &password, &config.mac_host)? {
        return Ok(code);
    }

    ui.step("Checking the Command Line Tools on the Mac");
    if !has_clt(&remote) {
        ui.detail("The Command Line Tools are missing on the Mac");
        if ui.assume_yes {
            ui.step("Installing the Command Line Tools on the Mac");
            let ran = remote.sudo(&password, INSTALL_CLT)?;
            if !ran.ok() && !has_clt(&remote) {
                ui.fail("softwareupdate could not install the Command Line Tools");
                ui.hint("Connect through Screen Sharing and install them manually");
                return Ok(3);
            }
            ui.detail("softwareupdate finished; waiting for xcode-select");
            let polls = std::env::var("ANIX_E2E_CLT_POLLS")
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(180);
            let mut installed = has_clt(&remote);
            if !installed {
                for _ in 0..polls {
                    if has_clt(&remote) {
                        installed = true;
                        break;
                    }
                    sleep(Duration::from_secs(5));
                }
            }
            if !installed {
                bail!(
                    "the Command Line Tools are still missing; Connect through Screen Sharing and finish the installer"
                );
            }
            ui.ok("the Command Line Tools are installed");
        } else {
            if !ui.ask("Continue once the installer is finished?", true)? {
                return Ok(3);
            }
            if !has_clt(&remote) {
                bail!("the Command Line Tools are still missing on the Mac");
            }
        }
    }

    ui.step("Checking the builder key in the Mac host config");
    let local_pub = root.join(secrets::BUILDER_PUB_REL);
    if !is_nonempty(&local_pub) {
        bail!("{} is missing; run anix install first", local_pub.display());
    }
    if fs::read_to_string(&local_pub)?.trim() != pubkey.trim() {
        bail!(
            "{} does not hold the current builder key; run anix install first",
            local_pub.display()
        );
    }

    ui.step("Checking Nix on the Mac");
    if !remote
        .key_capture(&["test", "-x", NIX_MAC])
        .map(|output| output.success())
        .unwrap_or(false)
    {
        if !ui.assume_yes && !ui.ask("Install Nix on the Mac now?", true)? {
            return Ok(3);
        }
        let ran = remote.key_run(&[
            "curl --proto '=https' --tlsv1.2 -sSfL https://nixos.org/nix/install -o \"$HOME/anix-nix-install.sh\"",
        ])?;
        if !ran.ok() {
            bail!("could not download the Nix installer on the Mac");
        }
        if !remote.sudo(&password, INSTALL_NIX)?.ok() {
            let _ = remote.key_run(&["rm -f \"$HOME/anix-nix-install.sh\""]);
            bail!("the Nix installer failed on the Mac");
        }
        if !remote
            .key_capture(&["test", "-x", NIX_MAC])
            .map(|output| output.success())
            .unwrap_or(false)
        {
            bail!("Nix was not installed on the Mac");
        }
    }

    if remote
        .key_capture(&["test", "-e", "$HOME/.config/anix/.git"])
        .map(|output| output.success())
        .unwrap_or(false)
        && !ui.ask("Replace the existing ~/.config/anix checkout on the Mac?", true)?
    {
        return Ok(3);
    }

    // Preserve the Mac's own flags and enrolment record, and keep them out of
    // the copy so anix's flags never overwrite the Mac's. A fresh Mac gets both
    // features on; an upgrade with no flags stays off rather than silently
    // re-enabling them.
    // An empty ~/.config/anix left by an interrupted run is not an installed
    // checkout. A `local/` directory is the durable marker an existing
    // checkout has, even when it has no host.toml yet.
    let checkout_existed = remote
        .key_capture(&["test", "-e", "$HOME/.config/anix/local"])
        .map(|output| output.success())
        .unwrap_or(false);

    // Stop the old agents before reading or copying. A running retry agent can
    // write an attempt after a snapshot, and it holds the old lock inode while
    // the checkout moves aside. The switch loads them again. Arm the guard
    // before the bootout: a partial unload or a failed stop must reload what
    // the loop already booted out.
    let mut rex_agents = RexAgentsGuard {
        remote: &remote,
        armed: true,
    };
    let stopped = remote.key_run(&[
        "for label in anix-rex-login anix-rex-retry; do launchctl bootout \"gui/$(id -u)/$label\" >/dev/null 2>&1 || true; done; i=0; while [ \"$i\" -lt 40 ]; do loaded=0; for label in anix-rex-login anix-rex-retry; do if launchctl print \"gui/$(id -u)/$label\" >/dev/null 2>&1; then loaded=1; fi; done; [ \"$loaded\" -eq 0 ] && exit 0; sleep 0.25; i=$((i+1)); done; echo 'could not stop the Rex LaunchAgents' >&2; exit 1",
    ])?;
    if !stopped.ok() {
        bail!("could not stop the Rex LaunchAgents before replacing the checkout");
    }

    // Read and validate the stopped checkout before the full copy: an invalid
    // host.toml should stop the run before it spends minutes over SSH.
    let old_host = read_mac_local(ui, &remote, "host.toml")?;
    let old_enrol = read_mac_local(ui, &remote, "rex-enrol.json")?;
    if let Some(text) = old_host.as_deref() {
        crate::host::HostFlags::parse(text).with_context(|| {
            "the Mac's local/host.toml is invalid; fix it before replacing the checkout"
        })?;
    }
    let mut mac_flags = if options.minimal {
        crate::host::HostFlags {
            tailscale: false,
            rex: false,
            tailscale_backend: None
        }
    } else {
        old_host
            .as_deref()
            .and_then(|text| crate::host::HostFlags::parse(text).ok())
            .or_else(|| {
                (!checkout_existed).then_some(crate::host::HostFlags {
                    tailscale: true,
                    rex: true,
                    tailscale_backend: remote_has_app
                        .then_some(crate::host::TailscaleBackend::App),
                })
            })
            .unwrap_or_default()
    };
    if mac_flags.tailscale
        && mac_flags.tailscale_backend.is_none()
        && remote_has_app
        && !options.minimal
    {
        mac_flags.tailscale_backend = Some(crate::host::TailscaleBackend::App);
    }
    if mac_flags.uses_tailscale_app() && !remote_has_app {
        ui.fail("Tailscale.app is not installed on the Mac");
        ui.hint("install the standalone Tailscale.app from https://tailscale.com/download/mac, then rerun");
        return Ok(3);
    }
    let transition_to_daemon = mac_flags.uses_tailscale_daemon() && remote_has_app;
    if transition_to_daemon && secrets.tailscale_key().is_err() {
        ui.fail("cannot switch the Mac to the daemon backend without tailscale-authkey");
        ui.hint("run `anix tailscale key` on anix, then rerun; the remote Mac must enroll on boot");
        return Ok(3);
    }
    if mac_flags.uses_tailscale_daemon() && secrets.tailscale_key().is_err() {
        ui.warn("tailscale-authkey is missing on anix; the Mac switch will fail");
        ui.hint("run `anix tailscale key` on anix, then rerun");
    }

    ui.step("Copying the repository to ~/.config/anix");
    remote.copy_excluding(
        &root,
        &["."],
        &[
            "./.git",
            "./local/host.toml",
            "./local/rex-enrol.json",
            "./local/rex-enrol.lock",
            "./node_modules",
            "./pkgs/*/target",
            "./result*",
        ],
        "set -euo pipefail; rm -rf \"$HOME/.config/anix.new\"; mkdir -p \"$HOME/.config/anix.new\"; tar -xf - -C \"$HOME/.config/anix.new\"",
    )?;

    let seeded_host = if options.minimal {
        ui.warn("minimal first switch: Tailscale and Rex stay off; overriding the Mac's host flags");
        Some(host_flags_toml(mac_flags))
    } else if !checkout_existed {
        Some(host_flags_toml(mac_flags))
    } else {
        None
    };
    // Put the preserved files into the new checkout before the swap. If the
    // copy or the swap fails, the old checkout still has its flags and
    // enrolment record; a successful swap must never depend on a second SSH
    // transfer. When detection adds a backend the old host.toml lacked (or a
    // forced transition changes one), write the updated flags instead.
    let old_flags = old_host
        .as_deref()
        .and_then(|text| crate::host::HostFlags::parse(text).ok());
    let host_changed = old_flags.is_some_and(|flags| flags != mac_flags);
    let host_seeded =
        options.minimal || host_changed || (old_host.is_none() && seeded_host.is_some());
    let host_text = if options.minimal {
        seeded_host.clone()
    } else if host_changed {
        Some(host_flags_toml(mac_flags))
    } else {
        old_host.clone().or(seeded_host)
    };
    restore_mac_local(
        ui,
        &remote,
        host_text.as_deref(),
        host_seeded,
        old_enrol.as_deref(),
        "$HOME/.config/anix.new",
    )?;

    let swap = remote.key_run(&[
        "set -euo pipefail; if [ -e \"$HOME/.config/anix\" ]; then mv \"$HOME/.config/anix\" \"$HOME/.config/anix.bak.$(date +%Y%m%d%H%M%S).$$\"; fi; mv \"$HOME/.config/anix.new\" \"$HOME/.config/anix\"",
    ])?;
    if !swap.ok() {
        bail!("could not move the new checkout into place on the Mac");
    }

    ui.step("Generating the Mac host key");
    if !remote.sudo(&password, "set -eu\nsudo ssh-keygen -A\n")?.ok() {
        bail!("could not generate the Mac host key");
    }
    let host_key = remote
        .key_capture(&["cat", "/etc/ssh/ssh_host_ed25519_key.pub"])
        .map(|output| output.stdout.trim().to_string())
        .unwrap_or_default();
    if host_key.is_empty() {
        bail!("could not read the Mac host key");
    }
    let recipient = secrets.ssh_to_age(&host_key)?;
    if !recipient.starts_with("age1") {
        bail!("could not convert the Mac host key");
    }
    // A restored checkout can be missing .sops.yaml or leave a zero-byte one;
    // recreate it before adding the Mac recipient, not after the swap.
    let public = secrets.ensure_personal_key(false)?;
    secrets.ensure_sops_personal(&public)?;
    secrets.add_recipient("amac", &recipient)?;
    remote.copy(
        &root,
        &[
            secrets::SOPS_REL,
            secrets::SECRETS_REL,
        ],
        "tar -xf - -C \"$HOME/.config/anix\"",
    )?;
    // sops-nix on Darwin runs as root and reads the key file. Keep the host
    // key as the normal recipient; the personal key is the fallback for a Mac
    // whose host key changed after the secrets file was encrypted.
    let personal_key = secrets::personal_key()?;
    if is_nonempty(&personal_key) {
        let key = fs::read(&personal_key)?;
        let made_dir =
            remote.key_run(&["install -d -m 700 \"$HOME/.config/sops/age\""])?;
        if !made_dir.ok() {
            bail!("could not create ~/.config/sops/age on the Mac");
        }
        let copied = remote.key_run_stdin(
            "umask 077; cat > \"$HOME/.config/sops/age/keys.txt\"",
            &key,
        )?;
        if !copied.ok() {
            bail!("could not copy the personal age key to ~/.config/sops/age/keys.txt");
        }
        ui.ok("copied the personal age key");
    }
    ui.ok("amac recipient added");

    let mut filevault_off = false;
    let mut decrypting = false;
    let status = remote
        .key_capture(&["fdesetup", "status"])
        .map(|output| output.stdout.to_lowercase())
        .unwrap_or_default();
    if status.contains("filevault is off.") {
        ui.detail("FileVault is already off");
        filevault_off = true;
    } else if status.contains("decryption in progress") {
        ui.detail("FileVault decryption is already running; waiting for it to finish");
        decrypting = true;
    } else if options.disable_filevault {
        ui.step("Disabling FileVault");
        let script = DISABLE_FILEVAULT.replace("@MAC_USER@", &config.amac);
        let _ = remote.sudo(&password, &script)?;
        let mut started = false;
        for _ in 0..12 {
            let text = remote
                .key_capture(&["fdesetup", "status"])
                .map(|output| output.stdout.to_lowercase())
                .unwrap_or_default();
            if text.contains("filevault is off.") || text.contains("decryption in progress") {
                started = true;
                break;
            }
            sleep(Duration::from_secs(5));
        }
        if !started {
            ui.fail(&format!(
                "diskutil could not start FileVault decryption on {}",
                config.mac_host
            ));
            ui.warn("connect through Screen Sharing and run `sudo diskutil apfs decryptVolume /System/Volumes/Data -user <uuid> -stdinpassphrase`");
            ui.hint("then rerun this script; it resumes and skips the disabled-by-default step");
            return Ok(3);
        }
        decrypting = true;
    } else {
        ui.warn("FileVault stays on (--keep-filevault); auto-login will not start a session after a reboot");
    }

    if decrypting {
        ui.step("Waiting for FileVault decryption");
        let mut done = false;
        for i in 1..=2160 {
            let text = remote
                .key_capture(&["fdesetup", "status"])
                .map(|output| output.stdout.to_lowercase())
                .unwrap_or_default();
            if text.contains("filevault is off.") {
                done = true;
                break;
            }
            if i % 60 == 0 {
                ui.detail(&format!("decryption still running after {} minutes", i * 5 / 60));
            }
            sleep(Duration::from_secs(5));
        }
        if !done {
            ui.warn("FileVault decryption is still running on the Mac");
            ui.warn("it continues without this script; rerun to resume and skip the consent prompt");
            return Ok(3);
        }
        ui.ok("FileVault decryption finished");
        filevault_off = true;
    }

    ui.step(&format!("Setting auto-login for {}", config.amac));
    let mut autologin_verified = false;
    if remote.autologin(&password)?.ok() {
        let verify = VERIFY_AUTOLOGIN.replace("@MAC_USER@", &config.amac);
        match remote.sudo_capture(&password, &verify) {
            Ok(output) if output.success() => {
                autologin_verified = true;
                ui.ok("auto-login verified");
            }
            Ok(output) => {
                ui.warn("auto-login verification failed:");
                for line in output.stderr.lines().chain(output.stdout.lines()) {
                    if !line.trim().is_empty() {
                        ui.hint(line);
                    }
                }
            }
            Err(error) => ui.warn(&format!("auto-login verification failed: {error:#}")),
        }
    } else {
        ui.warn("sysadminctl could not set auto-login; the sops password may not match the Mac login password");
    }

    if transition_to_daemon {
        if !autologin_verified || !filevault_off {
            ui.fail("cannot switch Tailscale to the daemon backend: auto-login is not verified or FileVault is on");
            ui.hint("fix auto-login and FileVault first; the Mac is remote and must log in unattended after the reboot");
            return Ok(3);
        }
        match remote_switch_to_daemon(ui, &remote, &password, &config.amac, &arch) {
            Ok(()) => {
                return finish_remote_after_switch(
                    ui,
                    &remote,
                    &password,
                    &config.amac,
                    mac_flags,
                    &mut rex_agents,
                );
            }
            Err(error) => {
                ui.fail(&format!("could not switch Tailscale to the daemon backend: {error:#}"));
                return Ok(1);
            }
        }
    }

    ui.step("Checking the console user");
    let console_uid = remote
        .key_capture(&["stat", "-f%u", "/dev/console"])
        .map(|output| output.stdout.trim().to_string())
        .unwrap_or_default();
    let mac_uid = remote
        .key_capture(&["id", "-u", &config.amac])
        .map(|output| output.stdout.trim().to_string())
        .unwrap_or_default();
    if console_uid.is_empty() || mac_uid.is_empty() {
        bail!("could not read /dev/console and the uid for {}", config.amac);
    }
    if console_uid == mac_uid {
        ui.detail(&format!("{} is logged in at the console", config.amac));
    } else if console_uid == "0" {
        if !autologin_verified || !filevault_off {
            ui.fail("the Mac is at the login window and auto-login is not verified");
            ui.warn("Do not reboot it; connect with Screen Sharing, log in, then rerun");
            return Ok(3);
        }
        ui.step("The Mac is at the login window; rebooting so auto-login starts");
        if !remote
            .sudo(
                &password,
                "set -eu\nsudo shutdown -r now \"anix: starting the auto-login session\"\n",
            )?
            .ok()
        {
            bail!("could not request a reboot; reboot the Mac through Screen Sharing, then rerun");
        }

        ui.detail("Waiting for the Mac to reboot");
        let mut down = false;
        for _ in 0..24 {
            if !remote.key_ok() {
                down = true;
                break;
            }
            sleep(Duration::from_secs(5));
        }
        if !down {
            bail!("the Mac stayed reachable after the reboot request; check it through Screen Sharing");
        }
        let mut up = false;
        for _ in 0..72 {
            if remote.key_ok() {
                up = true;
                break;
            }
            sleep(Duration::from_secs(5));
        }
        if !up {
            bail!("the Mac did not come back over SSH; connect through Screen Sharing, then rerun");
        }
        let new_console = remote
            .key_capture(&["stat", "-f%u", "/dev/console"])
            .map(|output| output.stdout.trim().to_string())
            .unwrap_or_default();
        if new_console != mac_uid {
            ui.fail(&format!(
                "auto-login did not start {} after the reboot",
                config.amac
            ));
            ui.hint("connect with Screen Sharing, log in, check FileVault and the secure token, then rerun");
            return Ok(3);
        }
        ui.ok("auto-login started the session");
    } else {
        ui.fail(&format!(
            "uid {console_uid} is logged in at the console, not {} (uid {mac_uid})",
            config.amac
        ));
        ui.hint("connect with Screen Sharing, log the other user out, then rerun");
        return Ok(3);
    }

    record_host_key(ui, &remote, &root, &config.mac_host)?;

    if options.no_first_switch {
        ui.ok("Mac prepared and host key added; first switch skipped");
        return Ok(0);
    }

    ui.step("Writing the first switch command");
    remote.key_run(&["mkdir -p \"$HOME/anix-first-switch\""])?;
    remote.key_run(&[
        "rm -f \"$HOME/anix-first-switch/post.ok\" \"$HOME/anix-first-switch/post.fail\"",
    ])?;
    let first_switch = first_switch_script(&format!("/Users/{}/.config/anix", config.amac));
    remote.key_run_stdin(
        "cat > \"$HOME/anix-first-switch/first-switch.command\"",
        first_switch.as_bytes(),
    )?;
    remote.key_run(&["chmod +x \"$HOME/anix-first-switch/first-switch.command\""])?;

    ui.step("Waiting for the Mac first switch");
    write_first_switch_password(&remote, &password)?;
    launch_first_switch(ui, &remote, &config.amac);
    let mut wait = wait_first_switch(ui, &remote);
    if wait == 1 {
        ui.warn(&format!(
            "the first switch stopped; read /Users/{}/anix-first-switch/first-switch.log",
            config.amac
        ));
        ui.detail("approve the App Management prompt in the Screen Sharing session, then this retries once");
        let retry = if ui.assume_yes {
            sleep(Duration::from_secs(5));
            true
        } else {
            ui.ask("Retry the first switch?", true)?
        };
        if !retry {
            ui.fail("the first switch stopped, and the retry was declined");
            ui.hint(&format!(
                "read /Users/{}/anix-first-switch/first-switch.log",
                config.amac
            ));
            return Ok(1);
        }
        write_first_switch_password(&remote, &password)?;
        launch_first_switch(ui, &remote, &config.amac);
        wait = wait_first_switch(ui, &remote);
    }

    if wait == 0 {
        ui.ok("Mac first switch finished");
        return finish_remote_after_switch(
            ui,
            &remote,
            &password,
            &config.amac,
            mac_flags,
            &mut rex_agents,
        );
    }

    if wait == 1 {
        ui.fail("the first switch stopped again");
        ui.hint(&format!(
            "read /Users/{}/anix-first-switch/first-switch.log",
            config.amac
        ));
        ui.hint(&format!(
            "approve the App Management prompt, then run /Users/{}/anix-first-switch/first-switch.command on the Mac",
            config.amac
        ));
        return Ok(1);
    }

    // The switch may still be running; reloading the old agents now would
    // race it. Leave them booted out and let the switch (or the next login)
    // load the plists.
    rex_agents.armed = false;
    ui.warn("no post.ok yet; inspect the first-switch log");
    ui.warn("the switch may still be running; wait for post.ok before rerunning, or two switches will race");
    Ok(1)
}

/// Shared post-switch work for the normal first switch and the app -> daemon
/// resume path: verify sops secrets, bring the host node up, repair Rex, and
/// link the Herdr plugins.
fn finish_remote_after_switch(
    ui: &Ui,
    remote: &Remote,
    password: &str,
    user: &str,
    mac_flags: crate::host::HostFlags,
    rex_agents: &mut RexAgentsGuard<'_, '_>,
) -> Result<u8> {
    // A switch can finish while sops-install-secrets is still starting or
    // has failed silently. Do not call the install complete without the
    // secrets every later step reads.
    let secrets_dir = std::env::var("ANIX_E2E_SECRETS_DIR")
        .unwrap_or_else(|_| "/run/secrets".to_string());
    let secrets_check = |remote: &Remote| {
        let mut names = vec!["mac-login-password", "mac-builder-key"];
        if mac_flags.uses_tailscale_daemon() {
            names.push("tailscale-authkey");
        }
        names.iter().all(|name| {
            remote
                .key_capture(&["test", "-s", &format!("{secrets_dir}/{name}")])
                .map(|output| output.success())
                .unwrap_or(false)
        })
    };
    let mut secrets_ok = secrets_check(remote);
    if !secrets_ok {
        ui.warn("sops secrets are not installed yet; restarting sops-install-secrets");
        let _ = remote.sudo(
            password,
            "set -eu\nsudo launchctl kickstart -k system/org.nixos.sops-install-secrets\n",
        )?;
        sleep(Duration::from_secs(10));
        secrets_ok = secrets_check(remote);
    }
    if !secrets_ok {
        ui.fail(&format!("sops did not install {secrets_dir} on the Mac"));
        ui.hint("read /var/log/sops-install-secrets.log and the first-switch log");
        ui.hint("check that the Mac host key is an age recipient in local/secrets/secrets.yaml");
        return Ok(1);
    }
    // The switch has loaded the new agents; a later failure must not
    // re-bootstrap stale plists behind its back.
    rex_agents.armed = false;
    remote.key_run(&[
        "uname -m; mount | grep \" on /Users/\" || true; herdr plugin list 2>/dev/null || true",
    ])?;
    if mac_flags.tailscale {
        ui.step("Bringing up host Tailscale on the Mac");
        let command = remote_anix(
            user,
            "env ANIX_TAILSCALE_NO_SWITCH=1 \"$cli\" tailscale enable",
        );
        let up = remote.key_run(&[command.as_str()])?;
        if !up.ok() {
            ui.warn("host Tailscale did not finish; run `anix tailscale enable` on the Mac");
        }
    }
    if mac_flags.rex {
        ui.step("Repairing Rex after the first switch");
        let command = remote_anix(user, "\"$cli\" rex repair --login");
        let repair = remote.key_run(&[command.as_str()])?;
        if !repair.ok() {
            ui.warn("Rex repair did not finish; the login LaunchAgent will retry");
        }
    }
    ui.step("Installing the Herdr plugins");
    let command = remote_anix(user, "\"$cli\" herdr plugins");
    let ran = remote.key_run(&[command.as_str()])?;
    if !ran.ok() {
        ui.warn("Herdr plugin install failed; rerun it after the first GUI login");
    }
    Ok(0)
}

/// Move the currently installed standalone Tailscale.app node out of the way
/// and remove the app, as the first half of the app -> daemon transition.
fn remote_teardown_tailscale_app(ui: &Ui, remote: &Remote, password: &str) -> Result<()> {
    let app = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";
    let status = remote
        .key_capture(&[format!(
            "TAILSCALE_BE_CLI=1 {app} status --json 2>/dev/null || true"
        )])
        .map(|output| output.stdout)
        .unwrap_or_default();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(status.trim()) {
        let backend = value.get("BackendState").and_then(|value| value.as_str());
        let label = value
            .pointer("/Self/DNSName")
            .and_then(|value| value.as_str())
            .and_then(|dns| dns.split('.').next())
            .or_else(|| {
                value
                    .pointer("/Self/HostName")
                    .and_then(|value| value.as_str())
            });
        if backend == Some("Running")
            && !label.is_some_and(|name| name.eq_ignore_ascii_case("amac-app"))
        {
            let renamed = remote.key_run(&[format!(
                "TAILSCALE_BE_CLI=1 {app} set --hostname=amac-app"
            )])?;
            if !renamed.ok() {
                bail!("could not rename the Tailscale.app node to amac-app");
            }
            ui.info("renamed the Tailscale.app node to amac-app");
        }
    }
    let _ = remote.key_run(&[format!(
        "TAILSCALE_BE_CLI=1 {app} configure mac-vpn uninstall 2>/dev/null || true"
    )]);
    let _ = remote.key_run(&[format!(
        "TAILSCALE_BE_CLI=1 {app} configure sysext deactivate 2>/dev/null || true"
    )]);
    // Remove the bundle while the tailnet still carries SSH, then kill the
    // app last: that drops the connection we are talking over.
    let removed = remote.sudo(
        password,
        "set -eu\nsudo /bin/rm -rf /Applications/Tailscale.app\nsudo /usr/bin/pkgutil --forget com.tailscale.ipn.macsys >/dev/null 2>&1 || true\nsudo /bin/rm -f /usr/local/bin/tailscale\n",
    )?;
    if !removed.ok() {
        bail!("could not remove /Applications/Tailscale.app");
    }
    let _ = remote.key_run(&["pkill -x Tailscale 2>/dev/null || true"]);
    let _ = remote.key_run(&["pkill -f io.tailscale.ipn.macsys 2>/dev/null || true"]);
    Ok(())
}

/// Automate app -> daemon on a remote Mac: install the boot resume daemon,
/// schedule the reboot, remove Tailscale.app, then wait for the Mac to return
/// on the new daemon node. Auto-login and FileVault have already been checked.
fn remote_switch_to_daemon(
    ui: &Ui,
    remote: &Remote,
    password: &str,
    user: &str,
    arch: &str,
) -> Result<()> {
    ui.step("Switching Tailscale.app to the daemon backend");
    let attr = match arch {
        "arm64" | "aarch64" => "amac",
        "x86_64" => "amac-intel",
        other => bail!("unsupported Mac architecture: {other}"),
    };
    let flake = format!("path:/Users/{user}/.config/anix#{attr}");
    let script = crate::tailscale::mac_resume_script_content(&flake);
    let plist = crate::tailscale::mac_resume_plist_content();
    let uploaded = remote.key_run_stdin(
        "umask 077; cat > \"$HOME/anix-tailscale-resume.sh\"",
        script.as_bytes(),
    )?;
    if !uploaded.ok() {
        bail!("could not upload the Tailscale resume script");
    }
    let uploaded_plist = remote.key_run_stdin(
        "umask 077; cat > \"$HOME/anix-tailscale-resume.plist\"",
        plist.as_bytes(),
    )?;
    if !uploaded_plist.ok() {
        bail!("could not upload the Tailscale resume plist");
    }
    let installed = remote.sudo(
        password,
        "set -eu\nsudo /usr/bin/install -d -m 755 /var/db/anix\nsudo /usr/bin/install -m 755 \"$HOME/anix-tailscale-resume.sh\" /var/db/anix/tailscale-resume.sh\nsudo /usr/bin/install -m 644 -o root -g wheel \"$HOME/anix-tailscale-resume.plist\" /Library/LaunchDaemons/io.anix.tailscale-resume.plist\nrm -f \"$HOME/anix-tailscale-resume.sh\" \"$HOME/anix-tailscale-resume.plist\"\nsudo /bin/rm -f /var/db/anix/tailscale-resume.status\n",
    )?;
    if !installed.ok() {
        bail!("could not install the Tailscale resume daemon");
    }
    let scheduled = remote.sudo(
        password,
        "set -eu\nsudo /sbin/shutdown -r +1 \"anix: switching Tailscale to the daemon backend\"\n",
    )?;
    if !scheduled.ok() {
        bail!("could not schedule the reboot; Tailscale.app was left in place");
    }
    if let Err(error) = remote_teardown_tailscale_app(ui, remote, password) {
        let _ = remote.sudo(
            password,
            "set -eu\nsudo /sbin/shutdown -c >/dev/null 2>&1 || sudo /usr/bin/killall shutdown >/dev/null 2>&1 || true\n",
        );
        return Err(error).context("removing Tailscale.app failed; reboot cancelled");
    }
    ui.ok("Tailscale.app removed; waiting for the Mac to reboot into the daemon backend");
    let mut down = false;
    for _ in 0..24 {
        if !remote.key_ok() {
            down = true;
            break;
        }
        sleep(Duration::from_secs(5));
    }
    if !down {
        ui.detail("the old connection did not drop; waiting for the daemon node anyway");
    }
    for attempt in 0..120 {
        if remote.key_ok() {
            ui.ok("the Mac is back over the daemon backend");
            return Ok(());
        }
        if attempt % 12 == 11 {
            ui.detail("still waiting for the Mac to return over Tailscale; the resume daemon runs darwin-rebuild on boot");
        }
        sleep(Duration::from_secs(5));
    }
    bail!("the Mac did not return over the daemon backend; inspect /var/log/anix-tailscale-resume.log on the Mac");
}

fn validate(value: &str, label: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        bail!("invalid {label}: {value}");
    }
    Ok(())
}

fn is_nonempty(path: &Path) -> bool {
    path.metadata().map(|meta| meta.len() > 0).unwrap_or(false)
}

fn host_flags_toml(flags: crate::host::HostFlags) -> String {
    let mut text = format!("tailscale = {}\n", flags.tailscale);
    if let Some(backend) = flags.tailscale_backend {
        text.push_str(&format!("tailscaleBackend = \"{}\"\n", backend.as_str()));
    }
    text.push_str(&format!("rex = {}\n", flags.rex));
    text
}

fn read_password(ui: &Ui, secrets: &Secrets) -> Result<(String, bool)> {
    ui.step("Reading mac-login-password");
    let stored = secrets.get("mac-login-password").unwrap_or_default();
    let stored = stored.trim_end_matches('\n').to_string();
    if !stored.is_empty() {
        return Ok((stored, false));
    }
    if ui.assume_yes {
        ui.fail("mac-login-password is empty in local/secrets/secrets.yaml");
        ui.hint("with --yes this command never prompts for or stores a password");
        ui.hint("rerun without --yes to be prompted, or set it with:");
        ui.hint("printf '%s' 'THE_MAC_PASSWORD' | jq -Rs . | SOPS_AGE_KEY_FILE=\"$HOME/.config/sops/age/keys.txt\" sops set --value-stdin local/secrets/secrets.yaml '[\"mac-login-password\"]'");
        bail!("mac-login-password is empty");
    }
    let password = ui.ask_secret("Mac login password:")?;
    if password.is_empty() {
        bail!("a Mac login password is required; rerun without --yes to be prompted");
    }
    ui.detail("using the password for this run; it is stored after the first sudo phase succeeds");
    Ok((password, true))
}

/// Returns `Some(code)` when the run must stop.
fn nfs_gate(ui: &Ui) -> Result<Option<u8>> {
    ui.step("Checking the NFS export");
    let active = proc::run(
        "systemctl",
        &["is-active", "--quiet", "nfs-server"],
        Mode::Capture,
    )
    .map(|output| output.success())
    .unwrap_or(false);
    if active {
        return Ok(None);
    }
    let filesystems = fs::read_to_string("/proc/filesystems").unwrap_or_default();
    if !filesystems.split_whitespace().any(|name| name == "nfsd") {
        ui.warn("nfs-server is not running and the kernel has not loaded nfsd");
        ui.warn("the 6.6 WSL kernel builds nfsd as a module and WSL loads it only when the VM starts");
        ui.hint("from Windows PowerShell: wsl --shutdown, then: wsl -d NixOS");
        return Ok(Some(3));
    }
    ui.warn("nfs-server is not running; start it, then rerun: sudo systemctl start nfs-server");
    Ok(Some(3))
}

fn connect(ui: &Ui, remote: &Remote, password: &str) -> Result<()> {
    if remote.key_ok() {
        ui.detail("builder key already authorized; using key-only SSH");
        return Ok(());
    }

    let askpass = Askpass::new(password)?;
    let mut error = String::new();
    for attempt in 1..=3 {
        match remote.password_run(&askpass, "true") {
            Ok(output) if output.success() => return Ok(()),
            Ok(output) => error = output.stderr,
            Err(err) => error = format!("{err:#}"),
        }
        if attempt < 3 {
            sleep(Duration::from_secs(3));
        }
    }

    let refused = ["Permission denied", "Authentication failed", "Too many authentication failures"]
        .iter()
        .any(|needle| error.contains(needle));
    if refused {
        ui.fail("reached the Mac, but SSH authentication was refused");
        ui.warn("the builder key is not authorized yet, and mac-login-password was refused");
        ui.hint("update the Mac login password in sops with:");
        ui.hint("printf '%s' 'THE_MAC_PASSWORD' | jq -Rs . | SOPS_AGE_KEY_FILE=\"$HOME/.config/sops/age/keys.txt\" sops set --value-stdin local/secrets/secrets.yaml '[\"mac-login-password\"]'");
        ui.hint("then rerun");
        bail!("SSH authentication was refused");
    }
    ui.fail(&format!("cannot reach {} over SSH", remote.target()));
    if !error.trim().is_empty() {
        ui.hint(error.trim());
    }
    ui.hint("on the Mac, turn on Remote Login for the account, allow it, and connect Tailscale");
    bail!("cannot reach {} over SSH", remote.target())
}

fn authorize_key(ui: &Ui, remote: &Remote, password: &str, pubkey: &str) -> Result<()> {
    if remote.key_ok() {
        return match remote.key_run_stdin(AUTHORIZE_KEY, pubkey.as_bytes()) {
            Ok(ran) if ran.ok() => Ok(()),
            _ => bail!("could not authorize the builder key"),
        };
    }
    let askpass = Askpass::new(password)?;
    ui.detail("authorizing the builder key with the login password");
    let output = remote.password_run_stdin(&askpass, AUTHORIZE_KEY, pubkey.as_bytes())?;
    if !output.success() {
        bail!("could not authorize the builder key: {}", output.stderr.trim());
    }
    Ok(())
}

fn has_clt(remote: &Remote) -> bool {
    remote
        .key_capture(&["xcode-select", "-p"])
        .map(|output| output.success())
        .unwrap_or(false)
}

/// Returns `Some(code)` when Screen Sharing cannot be reached.
fn enable_screen_sharing(
    ui: &Ui,
    remote: &Remote,
    password: &str,
    host: &str,
) -> Result<Option<u8>> {
    ui.step(&format!("Enabling Screen Sharing on {host}"));
    for attempt in 1..=2 {
        if !remote.sudo(password, SCREEN_SHARING)?.ok() {
            ui.warn("could not enable Screen Sharing over SSH");
        }
        for _ in 0..5 {
            let local = remote
                .key_capture(&["nc", "-z", "-w", "2", "127.0.0.1", "5900"])
                .map(|output| output.success())
                .unwrap_or(false);
            if local && port_open(host) {
                ui.ok(&format!("Screen Sharing is reachable on {host}:5900"));
                return Ok(None);
            }
            sleep(Duration::from_secs(2));
        }
        if attempt == 1 {
            ui.warn(&format!("Screen Sharing is not answering on {host}:5900"));
            ui.detail("check the Mac's System Settings > General > Sharing > Screen Sharing");
            if ui.assume_yes {
                sleep(Duration::from_secs(5));
            } else {
                ui.ask("Retry Screen Sharing?", true)?;
            }
        }
    }
    ui.fail(&format!("Screen Sharing did not answer on {host}:5900"));
    ui.hint("enable it on the Mac, then rerun");
    Ok(Some(3))
}

fn port_open(host: &str) -> bool {
    if nix::on_path("nc") {
        return proc::run("nc", &["-z", "-w", "2", host, "5900"], Mode::Capture)
            .map(|output| output.success())
            .unwrap_or(false);
    }
    let script = format!("exec 3<>/dev/tcp/{host}/5900");
    proc::run("timeout", &["3", "bash", "-c", &script], Mode::Capture)
        .map(|output| output.success())
        .unwrap_or(false)
}

fn write_first_switch_password(remote: &Remote, password: &str) -> Result<()> {
    remote.key_run(&["mkdir -p \"$HOME/anix-first-switch\""])?;
    let ran = remote.key_run_stdin(
        "umask 077; cat > \"$HOME/anix-first-switch/.password\"",
        password.as_bytes(),
    )?;
    if !ran.ok() {
        bail!("could not write the first-switch password file");
    }
    Ok(())
}

fn launch_first_switch(ui: &Ui, remote: &Remote, user: &str) {
    let _ = remote.key_run(&[
        "rm -f \"$HOME/anix-first-switch/post.ok\" \"$HOME/anix-first-switch/post.fail\"",
    ]);
    let command = format!("/Users/{user}/anix-first-switch/first-switch.command");
    for _ in 0..5 {
        if remote
            .key_capture(&["open", "-a", "Terminal", &command])
            .map(|output| output.success())
            .unwrap_or(false)
        {
            return;
        }
        sleep(Duration::from_secs(2));
    }
    let _ = remote.key_run(&["rm -f \"$HOME/anix-first-switch/.password\""]);
    ui.warn("could not open Terminal over SSH");
    ui.hint(&format!(
        "rerun `anix mac`; it recreates /Users/{user}/anix-first-switch/.password and opens Terminal"
    ));
}

/// 0 finished, 1 the command wrote post.fail, 3 timed out.
fn wait_first_switch(ui: &Ui, remote: &Remote) -> u8 {
    for i in 1..=540 {
        if remote
            .key_capture(&["test", "-e", "$HOME/anix-first-switch/post.ok"])
            .map(|output| output.success())
            .unwrap_or(false)
        {
            return 0;
        }
        if remote
            .key_capture(&["test", "-e", "$HOME/anix-first-switch/post.fail"])
            .map(|output| output.success())
            .unwrap_or(false)
        {
            return 1;
        }
        sleep(Duration::from_secs(10));
        if i % 60 == 0 {
            ui.detail(&format!(
                "still building after {} minutes; the first switch compiles Herdr from source",
                i / 6
            ));
        }
    }
    3
}

fn record_host_key(ui: &Ui, remote: &Remote, root: &Path, host: &str) -> Result<()> {
    let b64_file = root.join("local/mac-host-key.b64");
    let public = remote
        .key_capture(&["cat", "/etc/ssh/ssh_host_ed25519_key.pub"])
        .map(|output| output.stdout)
        .unwrap_or_default();
    let fields: Vec<&str> = public.split_whitespace().take(2).collect();
    let key_line = match fields.as_slice() {
        [kind, key] => Some(format!("{kind} {key}")),
        _ => None,
    };
    // nix.conf wants the base64 of the key file itself, not the
    // "ssh-ed25519 ..." line. macOS base64 has no -w0, so fall back to -b 0
    // and then to openssl, which leaves out the line wrapping either way.
    let encoded = remote
        .key_capture(&[
            "/usr/bin/base64 -w0 /etc/ssh/ssh_host_ed25519_key.pub 2>/dev/null || /usr/bin/base64 -b 0 /etc/ssh/ssh_host_ed25519_key.pub 2>/dev/null || openssl base64 -A -in /etc/ssh/ssh_host_ed25519_key.pub",
        ])
        .map(|output| output.stdout)
        .unwrap_or_default();
    let encoded: String = encoded
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    // The flake reads this file, so a host that already trusts the Mac still
    // needs it; an empty fetch never replaces a value that is already there.
    if !encoded.is_empty() {
        if ui.dry_run {
            ui.would(&format!("write {}", b64_file.display()));
        } else {
            write_host_key(&b64_file, &encoded)?;
        }
    } else if !b64_file.exists() {
        bail!("could not read the Mac host key");
    }
    let known = ui
        .run("sudo", &["ssh-keygen", "-F", host])
        .map(|ran| ran.ok())
        .unwrap_or(false);
    if known {
        return Ok(());
    }
    let Some(line) = key_line else {
        bail!("could not read the Mac host key");
    };
    ui.run("sudo", &["install", "-d", "-m", "700", "/root/.ssh"])?;
    let entry = format!("{host} {line}\n");
    let output = proc::run_with_stdin(
        "sudo",
        &["tee", "-a", "/root/.ssh/known_hosts"],
        &[],
        entry.as_bytes(),
    )?;
    if !output.success() {
        bail!("could not record the Mac host key for root");
    }
    ui.ok("recorded the Mac host key for the root builder");
    Ok(())
}

/// Replace `local/mac-host-key.b64` through a temp file, so a torn write never
/// leaves the flake with half a value.
fn write_host_key(path: &Path, line: &str) -> Result<()> {
    let dir = path.parent().context("the host key has no parent")?;
    fs::create_dir_all(dir)?;
    let temp = path.with_extension("b64.tmp");
    fs::write(&temp, format!("{line}\n"))?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o644))?;
    fs::rename(&temp, path)?;
    Ok(())
}

pub struct ScreenSharingOptions {
    pub enable: bool,
    pub disable: bool,
}

const REMOTE_STATE: &str = r#"printf 'system   macOS %s (%s)\n' "$(sw_vers -productVersion)" "$(sysctl -n hw.model)"
if launchctl print system/com.apple.screensharing >/dev/null 2>&1; then
  printf 'service  loaded\n'
else
  printf 'service  not loaded\n'
fi
if /usr/bin/nc -z 127.0.0.1 5900 2>/dev/null; then
  printf 'address  127.0.0.1:5900 listening\n'
else
  printf 'address  127.0.0.1:5900 closed\n'
fi
printf 'filevault %s\n' "$(fdesetup status 2>/dev/null | head -1)"
printf 'power    %s\n' "$(pmset -g batt | head -1 | sed 's/^ *//')"
online=$(/usr/sbin/system_profiler SPDisplaysDataType 2>/dev/null | grep -c 'Online: Yes')
printf 'displays %s online\n' "${online:-0}"
"#;

/// `anix mac screen-sharing`: inspect or toggle the service on the Mac.
pub fn screen_sharing(ui: &Ui, options: &ScreenSharingOptions) -> Result<u8> {
    let cwd = env::current_dir()?;
    let root = config::checkout_root(&cwd).context("anix checkout not found")?;
    let loaded = config::load_from(&root);
    if let Some(error) = &loaded.error {
        bail!("local/anix.toml: {error}");
    }
    let config = loaded.config.clone();
    validate(&config.mac_host, "mac host")?;
    validate(&config.amac, "mac user")?;

    let mut candidates: Vec<Option<std::path::PathBuf>> = Vec::new();
    if let Ok(key) = secrets::builder_key() {
        if is_nonempty(&key) {
            candidates.push(Some(key));
        }
    }
    if let Some(home) = env::var_os("HOME") {
        let alt = std::path::Path::new(&home).join(".ssh/imc_mac");
        if !candidates.iter().any(|c| c.as_deref() == Some(alt.as_path())) && is_nonempty(&alt) {
            candidates.push(Some(alt));
        }
    }
    candidates.push(None);

    let mut remote = None;
    for key in candidates {
        let candidate = Remote::with_key(ui, &config.mac_host, &config.amac, key)?;
        if candidate.key_ok() {
            remote = Some(candidate);
            break;
        }
    }
    let Some(remote) = remote else {
        ui.fail(&format!(
            "could not log in to {} with the builder key, ~/.ssh/imc_mac, or the ssh config",
            remote_target(&config.mac_host, &config.amac)
        ));
        return Ok(3);
    };

    if options.disable {
        if !ui.ask(
            &format!("Stop Screen Sharing on {}?", config.mac_host),
            true,
        )? {
            return Ok(3);
        }
        ui.step(&format!("Disabling Screen Sharing on {}", config.mac_host));
        let ran = remote.key_run_tty(&[
            "set -e\nsudo launchctl bootout system/com.apple.screensharing 2>/dev/null || true\nsudo launchctl disable system/com.apple.screensharing",
        ])?;
        if !ran.ok() {
            ui.fail("the privileged commands failed");
            return Ok(1);
        }
        // The marker is the state: activation re-enables Screen Sharing unless
        // it sees this file, so an explicit disable survives the next switch.
        let marked = remote.key_run_tty(&[
            "set -e\nsudo install -d -m 755 /var/db/anix\nprintf '%s\\n' 'disabled by anix mac screen-sharing' | sudo tee /var/db/anix/screen-sharing-disabled >/dev/null",
        ])?;
        if !marked.ok() {
            ui.fail("Screen Sharing is off, but the disable marker could not be written");
            return Ok(1);
        }
        ui.ok("Screen Sharing is off");
        return Ok(0);
    }

    if options.enable {
        if !ui.ask(
            &format!("Run the privileged commands on {} now?", config.mac_host),
            true,
        )? {
            return Ok(3);
        }
        ui.step(&format!("Enabling Screen Sharing on {}", config.mac_host));
        let ran = remote.key_run_tty(&[
            "set -e\nsudo launchctl enable system/com.apple.screensharing\nsudo launchctl bootstrap system /System/Library/LaunchDaemons/com.apple.screensharing.plist 2>/dev/null || true\nsudo launchctl kickstart -k system/com.apple.screensharing 2>/dev/null || true",
        ])?;
        if !ran.ok() {
            ui.fail("the privileged commands failed");
            return Ok(1);
        }
        // Drop the disable marker so activation keeps the service enabled.
        let cleared = remote.key_run_tty(&["sudo rm -f /var/db/anix/screen-sharing-disabled"])?;
        if !cleared.ok() {
            ui.fail("Screen Sharing is on, but the disable marker could not be removed");
            return Ok(1);
        }
        let mut listening = false;
        for _ in 0..10 {
            if remote
                .key_capture(&["/usr/bin/nc", "-z", "127.0.0.1", "5900"])
                .map(|output| output.success())
                .unwrap_or(false)
            {
                listening = true;
                break;
            }
            sleep(Duration::from_secs(1));
        }
        if listening {
            ui.ok("Screen Sharing is listening on port 5900");
            return check_screen_sharing(ui, &remote, &config.mac_host, &config.amac);
        }
        ui.warn("port 5900 did not open; the launchctl method was refused");
        ui.hint("Enable Remote Management instead, only if launchctl is unavailable:");
        ui.hint("sudo /System/Library/CoreServices/RemoteManagement/ARDAgent.app/Contents/Resources/kickstart -activate -configure -access -on -restart -agent -privs -all -allowAccessFor -allUsers");
        return Ok(1);
    }

    check_screen_sharing(ui, &remote, &config.mac_host, &config.amac)
}

fn check_screen_sharing(ui: &Ui, remote: &Remote, host: &str, user: &str) -> Result<u8> {
    ui.step(&format!("Checking {user}@{host}"));
    if !remote.key_run_stdin("bash -s", REMOTE_STATE.as_bytes())?.ok() {
        ui.fail("could not read the Mac state over SSH");
        return Ok(1);
    }
    let open = port_open(host);
    if open {
        ui.ok(&format!("Reachable: {host}:5900 is open"));
    } else {
        ui.warn(&format!("Unreachable: {host}:5900 is closed from here"));
    }
    ui.hint("Rootshell on iOS: New connection > Screen Sharing");
    ui.hint(&format!("Host      {host}"));
    ui.hint(&format!("User      {user}"));
    ui.hint("Password  the macOS login password");
    ui.hint("Mode      High Performance, falling back to Standard");
    Ok(if open { 0 } else { 1 })
}

fn remote_target(host: &str, user: &str) -> String {
    format!("{user}@{host}")
}

fn read_mac_local(ui: &Ui, remote: &Remote, name: &str) -> Result<Option<String>> {
    let command = format!(
        "if [ -e \"$HOME/.config/anix/local/{name}\" ]; then printf '1\\n'; cat \"$HOME/.config/anix/local/{name}\"; else printf '0\\n'; fi"
    );
    let output = remote.key_capture(&[command.as_str()])?;
    if !output.success() {
        bail!(
            "could not read the Mac's local/{name}: {}",
            output.stderr.trim()
        );
    }
    // Distinguish an absent file from a present empty one; an empty
    // host.toml is a valid "both off" document and must survive the swap.
    if output.stdout.starts_with("0\n") {
        return Ok(None);
    }
    let text = output.stdout.strip_prefix("1\n").unwrap_or(&output.stdout);
    ui.detail(&format!("preserving the Mac's local/{name}"));
    Ok(Some(text.to_string()))
}

fn secure_temp_dir() -> Result<PathBuf> {
    use std::io::ErrorKind;
    for _ in 0..100 {
        let dir = env::temp_dir().join(format!("anix-mac-local-{}", crate::ssh::suffix()));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("could not create {}", dir.display()));
            }
        }
    }
    bail!("could not create a temporary directory for the Mac's local files")
}

/// Resolve the CLI on a Mac the way a login shell would. Home Manager with
/// nix-darwin installs into `/etc/profiles/per-user/<user>`; `~/.nix-profile`
/// is the Nix-installer profile, so try both before `PATH`.
fn remote_anix(user: &str, command: &str) -> String {
    // The e2e fake Mac runs on the Linux host, where the real
    // /etc/profiles/per-user path exists. Let the fixture move that prefix so
    // the test exercises the preferred path instead of the fallback. Both
    // variables are set only by the e2e runner.
    let prefix = if std::env::var_os("ANIX_E2E_SOURCE").is_some() {
        std::env::var("ANIX_E2E_PROFILE_ROOT").unwrap_or_default()
    } else {
        String::new()
    };
    format!(
        "cli={}/etc/profiles/per-user/{}/bin/anix; [ -x \"$cli\" ] || cli=\"$HOME/.nix-profile/bin/anix\"; [ -x \"$cli\" ] || cli=$(command -v anix || true); [ -n \"$cli\" ] || {{ echo 'anix CLI not found on the Mac; run anix install' >&2; exit 3; }}; {command}",
        crate::ssh::shell_word(&prefix),
        crate::ssh::shell_word(user)
    )
}

/// Return the link target and whether it resolves inside the old checkout.
/// A link into the old checkout cannot survive the swap (the target moves to
/// `.bak.<timestamp>.<pid>`), so the preserved text must be written as a
/// regular file instead. A dangling link also fails the probe; the caller
/// then writes the text it already read.
fn remote_link(remote: &Remote, name: &str) -> Option<(String, bool)> {
    // macOS readlink has no -f; resolve one level with cd/pwd instead.
    let command = format!(
        "target=$(readlink \"$HOME/.config/anix/local/{name}\") || exit 1; case \"$target\" in /*) resolved=$target ;; *) resolved=\"$HOME/.config/anix/local/$target\" ;; esac; [ -e \"$resolved\" ] || exit 1; dir=$(CDPATH= cd \"$(dirname \"$resolved\")\" && pwd -P) || exit 1; resolved=$dir/$(basename \"$resolved\"); case \"$resolved\" in \"$HOME/.config/anix\"|\"$HOME/.config/anix/\"*) printf '1\\n' ;; *) printf '0\\n' ;; esac; printf '%s\\n' \"$target\""
    );
    let output = remote.key_capture(&[command.as_str()]).ok()?;
    if !output.success() {
        return None;
    }
    let mut lines = output.stdout.lines();
    let inside = lines.next()? == "1";
    let target = lines.next()?.to_string();
    (!target.is_empty()).then_some((target, inside))
}

fn restore_mac_local(
    ui: &Ui,
    remote: &Remote,
    host: Option<&str>,
    host_seeded: bool,
    enrol: Option<&str>,
    checkout: &str,
) -> Result<()> {
    let mut members = Vec::new();
    let mut files = Vec::new();
    let mut links = Vec::new();
    if let Some(text) = host {
        match remote_link(remote, "host.toml") {
            Some((target, false)) => links.push(("host.toml", target)),
            _ => {
                members.push("host.toml");
                files.push(("host.toml", text));
            }
        }
    }
    if let Some(text) = enrol {
        match remote_link(remote, "rex-enrol.json") {
            Some((target, false)) => links.push(("rex-enrol.json", target)),
            _ => {
                members.push("rex-enrol.json");
                files.push(("rex-enrol.json", text));
            }
        }
    }
    if members.is_empty() && links.is_empty() {
        return Ok(());
    }

    if !members.is_empty() {
        let dir = secure_temp_dir()?;
        let write = (|| -> Result<()> {
            for (name, text) in &files {
                let mut handle = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(dir.join(name))?;
                handle.write_all(text.as_bytes())?;
                handle.sync_all()?;
            }
            Ok(())
        })();
        if let Err(error) = write {
            let _ = fs::remove_dir_all(&dir);
            return Err(error);
        }
        let command = format!(
            "set -e; mkdir -p \"{checkout}/local\"; tar -xf - -C \"{checkout}/local\"; [ ! -f \"{checkout}/local/host.toml\" ] || chmod 0600 \"{checkout}/local/host.toml\"; [ ! -f \"{checkout}/local/rex-enrol.json\" ] || chmod 0600 \"{checkout}/local/rex-enrol.json\""
        );
        let copied = remote.copy(&dir, &members, &command);
        let _ = fs::remove_dir_all(&dir);
        copied.with_context(|| "could not restore the Mac's local flags")?;
    }
    if !links.is_empty() {
        let mut command = format!("set -e; mkdir -p \"{checkout}/local\"");
        for (name, target) in &links {
            // `checkout` is the literal `$HOME/.config/anix.new`; quote it
            // with double quotes so the remote shell expands HOME. A
            // single-quoted path created a literal `$HOME` directory and the
            // link was silently lost.
            let path = format!("\"{checkout}/local/{name}\"");
            command.push_str(&format!(
                "; rm -f {path}; ln -s -- {} {path}",
                crate::ssh::shell_word(target)
            ));
        }
        let ran = remote
            .key_run(&[command.as_str()])
            .with_context(|| "could not restore the Mac's local symlinks")?;
        if !ran.ok() {
            bail!("could not restore the Mac's local symlinks");
        }
    }
    if host.is_some() {
        if host_seeded {
            ui.ok("Mac host flags seeded");
        } else {
            ui.ok("Mac host flags preserved");
        }
    }
    if enrol.is_some() {
        ui.ok("Mac Rex enrolment state preserved");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_switch_script_uses_the_checkout_root() {
        let script = first_switch_script("/Users/winona/.config/anix");
        assert!(
            script.contains("root='/Users/winona/.config/anix'"),
            "{script}"
        );
        assert!(
            script.contains("switch --flake \"path:$root#$flake_attr\""),
            "{script}"
        );
        assert!(!script.contains("path:$HOME/.config/anix"), "{script}");
    }

    #[test]
    fn the_first_switch_script_quotes_spaces_in_the_root() {
        let script = first_switch_script("/Users/winona/my anix");
        assert!(
            script.contains("root='/Users/winona/my anix'"),
            "{script}"
        );
    }
}
