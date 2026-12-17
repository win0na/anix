# Install

anix installs on Windows 11 with WSL2, Ubuntu 24.04 or newer on WSL2,
NixOS-WSL, or macOS 15 or newer. Windows needs virtualization and admin rights;
Ubuntu WSL needs systemd and elevated interop. Run as your user; allow about 5 GB
disk.

The shell installer adds Nix when it is missing, clones the config repository
(`ANIX_CONFIG_REPO` or `--config-repo`; one is required), and runs `anix install` from it. The
checkout is `~/.config/anix-config` unless `--config-dir` or `ANIX_CONFIG_DIR`
overrides it. `anix install` detects your user and time zone, defaults the
project root and Mac identity, and shows one plan before the first switch.

## Windows

1. Open PowerShell.
2. Run `irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex`.
3. Approve the elevation prompt. The run installs WSL and NixOS-WSL and
   provisions your user.
4. Answer the prompts. If WSL is missing, restart Windows, rerun.
5. Run `wsl -d NixOS`, then `anix doctor`. It exits 0 when the host is ready.

With Tailscale on, the installer installs it and names the Windows node `apc`.
`-NoTailscale` turns Tailscale and Rex off and implies `-NoMac`.
`-AuthKeyFile PATH -Yes` runs unattended.

## macOS

An unsigned build cannot read the Apple Passwords item. The installer reads
`ANIX_SOPS_BOOTSTRAP_FILE` first, then asks `apw` and the keychain, then the
0600 default. On anix, run `anix apw bootstrap` once.

1. Run `nix run github:win0na/anix#anix -- apw install`, then
   `~/.local/bin/apw login`, `~/.local/bin/apw join`, and
   `~/.local/bin/apw sync`.
2. Run `bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")`.
3. Answer the prompts, wait for the switch. If `apw` cannot open the vault,
   export on another host; [Troubleshooting](troubleshooting.md) has the path.

FileVault is off; `--keep-filevault` breaks auto-login. Remove the
old Tailscale `amac` node first.

## Ubuntu WSL

Ubuntu stays installed. The installer imports a fresh NixOS-WSL beside it,
copies the checkout, keys, and project root (a `/mnt/<drive>` root is shared),
and starts the install in tmux.

1. Start Ubuntu from an elevated Windows terminal, or run
   `gsudo wsl -d Ubuntu`.
2. Run `bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")`.
3. Answer the prompts.
4. Attach with `wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`.
5. Run `anix doctor` inside NixOS.

The installer stops on WSL1 or WSL2 without systemd, naming the fix. It
returns 3 when `.wslconfig` changed: run `wsl --shutdown`, then rerun.

## Updates and SSH

Run `anix install` again inside an existing host. `anix rebuild` switches the
current host. `anix rebuild amac` builds the Mac from anix.

anix accepts keys only on 4597; the Mac uses 22. From Windows, run
`ssh -p 4597 USER@localhost`. Elsewhere, run
`ssh -p 4597 USER@anix`, or `ssh USER@amac` for the Mac.

To install over SSH, save the script, run `gsudo cache on`, then
`powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Yes`.
An SSH session cannot answer UAC.
