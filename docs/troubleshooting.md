# Troubleshooting

Failures with a known fix.

## Nix is missing

`anix: nix is not on PATH`. Run `install.sh`, or add `~/.nix-profile/bin` to `PATH`.

## Windows interop

`anix: Windows interop is not elevated`. `anix interop --fix` restarts the distro
under gsudo when the Windows token is not elevated. Or run `wsl --shutdown` then
`wsl -d NixOS` from an elevated PowerShell, or `gsudo wsl -d NixOS` over SSH; the installer adds gsudo with winget.

`off; powershell.exe did not run`, or `powershell.exe is not reachable`. Set
`enabled=true` and `appendWindowsPath=false` under `[interop]` in `%USERPROFILE%\.wslconfig`, then run `wsl --shutdown` and start the distro.
`appendWindowsPath=false` is deliberate. `-Action Interop` and the CLI extras print
`run wsl --shutdown from Windows to apply [interop]` when the block changes; the
install asks before shutting down (`-Yes` consents, redirected input fails). When
PowerShell cannot run, `anix interop --fix` prints this block and exits 1; it cannot repair a mount.

## Install is still running

`anix install` runs the first switch in tmux `anix-install` and writes its status
to `~/.config/anix/install.status`. `cat` it: `0` means success, another number
failure, `started` running.
Attach with `tmux attach -t anix-install`, or from Windows `wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`.

## Windows SSH key

`install.ps1` writes `%USERPROFILE%\.ssh\id_ed25519`, derives the matching `.pub` with `ssh-keygen -y`, prints it, and never overwrites it. Delete both files and rerun to regenerate; `anix install` merges the key into NixOS.

## The install failed

- **No terminal for the config prompts.** Values are printed; rerun with `--yes`, or connect with `ssh -t`.
- **Nix on Ubuntu WSL.** `install.sh` exits 1 when systemd is off and prints the
  `/etc/wsl.conf` block; add it, `wsl --shutdown`, rerun.
- **The Windows import or an extra.** `install.ps1` checks the image SHA-256;
  a warning names the action to rerun as administrator.
- **First NixOS switch.** Usually DNS or a missing `local/anix.toml`; rerun `anix install`.

## NixOS user is missing

`install.ps1` provisions the login with `anix install --provision-user
NAME` as root; a reused distro checks and provisions on `-Action
Install`; `-Action Import` only reuses or imports the distro and does not repair.
Provisioning refuses a checkout with secrets; an existing login fails with `the user NAME already exists; run anix install as that user`.

## NixOS is not the anix disk

An existing `NixOS` elsewhere is never reused: "not the anix disk; unregister it
or choose another name". An unbootable one says `run wsl -d NixOS`; unregister it
or pass another `-Distro`.

## C: is too small for the distro

The image imports under `%LOCALAPPDATA%\anix\<Distro>`. Create `D:\anix`, then
link it with `New-Item -ItemType Junction -Path "$env:LOCALAPPDATA\anix" -Target D:\anix`
before the import; `-Destination` must stay under `%LOCALAPPDATA%\anix` and end with the distro name.

## Secrets do not decrypt

`cannot decrypt ... with the personal age key`. Check `local/.sops.yaml`, then
run `sops --config local/.sops.yaml updatekeys -y local/secrets/secrets.yaml`.

## Missing keys

`missing ~/.ssh/mac-builder`, or a zero-byte key. Run `anix install`; it creates
the key, writes `local/mac-builder.pub`, and derives a missing `~/.ssh/mac-builder.pub`.
`Permission denied` attaching to anix means the device key is missing from `~/.ssh/authorized_keys`.

Back up `~/.config/sops/age/keys.txt`, `~/.ssh/mac-builder`, its `.pub`, and `local/`; on a fresh Mac, copy them from anix. `./install.sh --dry-run` works without them.

## Invalid project directory

`invalid project directory`. `projectsDir` rejects `/`, `..`, hidden segments,
names like `Documents`, a bare `/mnt/<drive>` or `/mnt/<drive>/`, and
`/mnt/wsl*`; use `src`, a home path, or `/mnt/<drive>/<path>`.

## sudo rejected mac-login-password

The value is not the Mac login password. Replace it with
`sops --config local/.sops.yaml set --value-stdin local/secrets/secrets.yaml
'["mac-login-password"]'`, feeding the password on stdin with `SOPS_AGE_KEY_FILE` set.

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
