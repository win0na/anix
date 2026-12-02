# Troubleshooting

Failures with a known fix.

## Nix is missing

`anix: nix is not on PATH`. Run `install.sh`, or add `~/.nix-profile/bin` to `PATH`.

## Windows interop

`anix: Windows interop is not elevated`. `anix interop --fix` caches one
elevation and restarts the distro; from an elevated PowerShell, run
`wsl --shutdown` and `wsl -d NixOS`, or `gsudo wsl -d NixOS` over SSH. The
installer restarts itself as administrator through gsudo, installing it with
winget when missing.

`off; powershell.exe did not run`, or `powershell.exe is not reachable`. Set
`enabled=true` and `appendWindowsPath=false` under `[interop]` in
`%USERPROFILE%\.wslconfig`, then run `wsl --shutdown` from Windows and start the
distro. `appendWindowsPath=false` is deliberate: the Windows PATH is not on the
NixOS PATH. `anix interop --fix` writes the block; it cannot repair a missing
mount.

## The install is still running

`anix install` runs the first switch in tmux `anix-install` with `--yes` and
writes its exit status to `~/.config/anix/install.status`. `cat` it: `0`
means success, another number a failed exit, and `started` means running.
Attach with `tmux attach -t anix-install`, or from Windows
`wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`.

## The Windows SSH key

`install.ps1` writes `%USERPROFILE%\.ssh\id_ed25519`, prints the matching `.pub`, and never overwrites it. Delete both files and rerun to regenerate; `anix install` merges the key into NixOS.

## The install failed

- **No terminal for the config prompts.** `anix: no terminal for the config prompts`: the values are printed above the error; rerun with `--yes`, or connect with `ssh -t`.
- **Nix on Ubuntu WSL.** `install.sh` exits 1 when systemd is off, printing the
  `/etc/wsl.conf` block; add it, run `wsl --shutdown`, rerun.
- **The Windows import.** `install.ps1` checks the image SHA-256, then imports.
  Read the console or SSH output, then rerun.
- **A Windows extra.** It warns and names the action; rerun as administrator
  with `install.ps1 -Action KeepAlive -User <linux login>`.
- **The first NixOS switch.** Usually DNS or a missing `local/anix.toml`. Rerun
  `anix install`; the switch is idempotent.

## The NixOS user is missing

`install.ps1` provisions the login on import with `anix install --provision-user
NAME` as root. A reused distro checks for it and provisions when missing, so
`-Action Import` then `-Action Install`, or a rerun after a failed provision,
repairs it. Provisioning refuses a checkout with secrets; an existing login
fails with `the user NAME already exists; run anix install as that user`.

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
the key and writes `local/mac-builder.pub`. `Permission denied` when attaching
to anix means the device key is not in `~/.ssh/authorized_keys`.

On a fresh Mac, copy `~/.config/sops/age/keys.txt` and `local/` from anix, or run `anix install` on anix first; `./install.sh --dry-run` works without them.

## Invalid project directory

`invalid project directory`. `projectsDir` rejects `/`, `..`, hidden segments, and names like `Documents`; use `src` or an absolute path under your home.

## sudo rejected mac-login-password

The stored value is not the Mac login password. Replace it with
`sops --config local/.sops.yaml set --value-stdin local/secrets/secrets.yaml
'["mac-login-password"]'`, feeding the password on stdin and
`SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt"` in its environment.

## anix mac stopped

- **Screen Sharing did not answer.** Enable it in Sharing settings, then rerun.
- **Command Line Tools are missing.** `xcode-select --install`, then rerun.
- **FileVault did not start decrypting.** Run `sudo fdesetup disable` in a Screen Sharing session, then rerun.
- **Auto-login is not verified.** `sysadminctl -secureTokenStatus <MAC_USER>`; FileVault must be off and the account needs a secure token.
- **The first Mac switch fails.** Read
  `/Users/<MAC_USER>/anix-first-switch/first-switch.log`; approve App Management,
  and over SSH allow full disk access for remote users.
- **SSH is refused.** `reached the Mac, but SSH authentication was refused`: turn on Remote Login and check the Mac host resolves on the tailnet.

## The NFS mount is missing

On anix, `sudo systemctl start nfs-server`. On the Mac, `sudo anix mount-src` and check `/var/log/anix-nfs.log`.
