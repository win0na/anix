# Troubleshooting

Failures with a known fix.

## Nix is missing

`anix: nix is not on PATH`. Run `install.sh`, or add `~/.nix-profile/bin` to `PATH`.

## Windows interop

`anix: Windows interop is not elevated`. `anix interop --fix` restarts the distro
under gsudo when the Windows token is not elevated. Or run `wsl --shutdown` then
`wsl -d NixOS` from an elevated PowerShell, or `gsudo wsl -d NixOS` over SSH; the installer self-elevates through gsudo, installing it with winget.

`off; powershell.exe did not run`, or `powershell.exe is not reachable`. Set
`enabled=true` and `appendWindowsPath=false` under `[interop]` in `%USERPROFILE%\.wslconfig`, then run `wsl --shutdown` and start the distro.
`appendWindowsPath=false` is deliberate. When PowerShell cannot run,
`anix interop --fix` prints this block and exits 1 instead of writing; it cannot
repair a missing mount.

## The install is still running

`anix install` runs the first switch in tmux `anix-install` with `--yes` and
writes its exit status to `~/.config/anix/install.status`. `cat` it: `0`
means success, another number a failed exit, and `started` means running.
Attach with `tmux attach -t anix-install`, or from Windows `wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`.

## The Windows SSH key

`install.ps1` writes `%USERPROFILE%\.ssh\id_ed25519`, prints the matching `.pub`, and never overwrites it. Delete both files and rerun to regenerate; `anix install` merges the key into NixOS.

## The install failed

- **No terminal for the config prompts.** The values are printed; rerun with `--yes`, or connect with `ssh -t`.
- **Nix on Ubuntu WSL.** `install.sh` exits 1 when systemd is off and prints the
  `/etc/wsl.conf` block; add it, `wsl --shutdown`, rerun.
- **The Windows import or an extra.** `install.ps1` checks the image SHA-256 and
  imports; a warning names the action to rerun as administrator.
- **The first NixOS switch.** Usually DNS or a missing `local/anix.toml`; rerun `anix install`.

## The NixOS user is missing

`install.ps1` provisions the login on import with `anix install --provision-user
NAME` as root; a reused distro checks and provisions when missing, so
`-Action Import` then `-Action Install` repairs it. Provisioning refuses a
checkout with secrets; an existing login fails with `the user NAME already exists; run anix install as that user`.

## NixOS is not the anix disk

An existing `NixOS` elsewhere is never reused: "not the anix disk; unregister it
or choose another name". An unbootable one says "could not start ... run
`wsl -d NixOS`"; unregister it or pass another `-Distro`.

## C: is too small for the distro

The image imports under `%LOCALAPPDATA%\anix\<Distro>`. Create `D:\anix`, then
link it with `New-Item -ItemType Junction -Path "$env:LOCALAPPDATA\anix" -Target D:\anix`
before the import; `-Destination` must stay under `%LOCALAPPDATA%\anix` and end
with the distro name.

## Secrets do not decrypt

`cannot decrypt ... with the personal age key`. Check `local/.sops.yaml`, then
run `sops --config local/.sops.yaml updatekeys -y local/secrets/secrets.yaml`.

## Missing keys

`missing ~/.ssh/mac-builder`, or a zero-byte key. Run `anix install`; it creates
the key and writes `local/mac-builder.pub`, and derives a missing `~/.ssh/mac-builder.pub`.
`Permission denied` when attaching to anix means the device key is not in `~/.ssh/authorized_keys`.

Back up `~/.config/sops/age/keys.txt`, `~/.ssh/mac-builder`, its `.pub`, and `local/`; on a fresh Mac, copy them from anix or run `anix install` on anix first. `./install.sh --dry-run` works without them.

## Invalid project directory

`invalid project directory`. `projectsDir` rejects `/`, `..`, hidden segments,
names like `Documents`, a bare `/mnt/<drive>` or `/mnt/<drive>/`, and
`/mnt/wsl*`; use `src`, a path under home, or `/mnt/<drive>/<path>`.

## sudo rejected mac-login-password

The stored value is not the Mac login password. Replace it with
`sops --config local/.sops.yaml set --value-stdin local/secrets/secrets.yaml
'["mac-login-password"]'`, feeding the password on stdin and
`SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt"` in its environment.

## anix mac stopped

- **Screen Sharing, Command Line Tools, or FileVault.** Enable Sharing or run
  `xcode-select --install`; `sudo fdesetup disable` in a Screen Sharing session.
- **Auto-login is not verified.** `sysadminctl -secureTokenStatus <MAC_USER>`;
  FileVault must be off and the account needs a secure token.
- **The first Mac switch fails.** Read `/Users/<MAC_USER>/anix-first-switch/first-switch.log`;
  approve App Management, and over SSH allow full disk access for remote users.
- **SSH is refused.** `reached the Mac, but SSH authentication was refused`: turn
  on Remote Login and check the Mac host resolves on the tailnet.

## The NFS mount is missing

On anix, `sudo systemctl start nfs-server`. On the Mac, `sudo anix mount-src` and check `/var/log/anix-nfs.log`.
