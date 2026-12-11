# Troubleshooting

[Reference](reference.md) has flags and exit codes, [How it works](how-it-works.md)
has the mechanism, and [Rex](rex.md) covers login and endpoint errors.

## `nix is not on PATH`

Nix is missing from this shell. Run `install.sh`, or add `~/.nix-profile/bin` to
`PATH`.

## `error: enabled, not elevated (USER)`

`anix interop` exits 3 when interop is on but this Windows session is not
elevated. Run `anix interop --fix`. Locally it asks before it restarts the
distro. Over SSH, run `gsudo cache on` on Windows and rerun, or run
`gsudo wsl -d <DISTRO>`.

## `error: interop is enabled, but powershell.exe is not reachable`

Windows interop is on, but the distro cannot run PowerShell. Add this block to
`%USERPROFILE%\.wslconfig`:

```ini
[interop]
enabled=true
appendWindowsPath=false
```

Run `wsl --shutdown`, then start the distro. `appendWindowsPath=false` is
deliberate. `anix interop --fix` prints this block and exits 1. The error
`off; powershell.exe did not run` takes the same fix.

## `Tailscale did not start`

The Windows Tailscale node is down. Open the Tailscale app on `apc` and sign in,
then rerun `anix tailscale enable`. The service alone is not enough: the tray
app holds the local client session, and the node returns to `NoState` when the
app stops.

When the warning says `Tailscale is running as <name>`, open **Machines** in the
admin console, choose **Edit machine name**, and set `apc`.

## Install is still running

The Ubuntu-WSL install runs its first switch in the tmux session `anix-install`
and writes `~/.config/anix/install.status`. The file holds `0` on success, another
number on failure, and `started` while the switch runs. Attach with
`tmux attach -t anix-install`, or from Windows with
`wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`.

## `error: the user NAME already exists; run anix install as that user`

Provisioning found a login it cannot replace. Log in as that user and run
`anix install`.

## `anix: a NixOS distro exists but is not the anix disk`

The existing `NixOS` distro sits outside the anix destination. Run
`wsl --unregister NixOS`, then rerun. `-Distro` names another distro only on a
fresh Windows install.

## C: is too small for the distro

The image imports under `%LOCALAPPDATA%\anix\<Distro>`. Link that path to
`D:\anix` with
`New-Item -ItemType Junction -Path "$env:LOCALAPPDATA\anix" -Target D:\anix`.

## `cannot decrypt local/secrets/secrets.yaml`

The personal age key does not match the recipients in `local/.sops.yaml`. Run
`sops --config local/.sops.yaml updatekeys -y local/secrets/secrets.yaml`.

## `secrets exist but ~/.config/sops/age/keys.txt is missing`

The age key is gone. On a Mac, rerun `anix install`; it asks `apw`, then the
keychain, then `~/.config/anix/sops-bootstrap.json` or
`ANIX_SOPS_BOOTSTRAP_FILE`. If none has it, run `anix apw bootstrap` on anix
and `apw export anix-sops-bootstrap --out ~/.config/anix/sops-bootstrap.json`;
keep that file 0600. It creates a missing builder key; `No Mac builder key at ~/.ssh/mac-builder` takes the same
fix. Back up the age key, builder key, and `local/`.

## `projectsDir` must not be …

The value points at `/`, a home directory, a hidden segment, an empty segment, a
bare `/mnt/<drive>`, `/mnt/wsl*`, or a protected name. Set `projectsDir` to
`src`, a home path, or `/mnt/<drive>/<path>`, then rebuild.

## `the privileged commands failed`

`anix mac screen-sharing` runs `sudo` on the Mac and prints this when sudo
rejects the password. `anix install` prints
`error: sudo rejected mac-login-password`. Retype it at the prompt, or replace
it with
`sops --config local/.sops.yaml set --value-stdin local/secrets/secrets.yaml '["mac-login-password"]'`,
feeding the password on stdin.

## `anix mac` stopped

The command exits 3 when you have to act first.

- Screen Sharing: turn on Sharing in System Settings.
- Command Line Tools: run `xcode-select --install`.
- FileVault: connect through Screen Sharing and run `sudo fdesetup disable`.
- Auto-login: run `sysadminctl -secureTokenStatus <MAC_USER>`. FileVault must be
  off and the account needs a secure token.
- First switch: read `/Users/<MAC_USER>/anix-first-switch/first-switch.log` and
  approve App Management.
- SSH: `reached the Mac, but SSH authentication was refused` means Remote Login
  is off or `mac-login-password` is wrong.

## The NFS mount is missing

On anix, run `sudo systemctl start nfs-server`. On the Mac, run
`sudo "$(command -v anix)" mount-src` from the checkout and read
`/var/log/anix-nfs.log`.
