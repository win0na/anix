# Install

anix installs on Windows 11 with WSL2, Ubuntu 24.04 or newer on WSL2,
NixOS-WSL, or macOS 15 or newer. Windows needs virtualization and admin rights;
Ubuntu WSL needs systemd and elevated interop. Run as your user; allow about
5 GB of disk.

The shell installer adds Nix if missing. `anix install` detects your
user and time zone, defaults the project root and Mac identity, and shows one
plan before switching.

## Bare metal
Build the generic installer for hands-on installs or a sealed image for remote conversion. See [Bare metal](bare-metal.md).

## Windows

1. Open PowerShell.
2. Run `irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex`.
3. Approve the elevation prompt. The run installs WSL and NixOS-WSL and
   provisions your user.
4. Answer the prompts. If WSL is missing, restart Windows and rerun.
5. Run `wsl -d NixOS`, then `anix doctor`. It exits 0 when the host is ready.

With Tailscale on, the installer also installs it and names the Windows node
`apc`. `-NoTailscale` leaves Tailscale and Rex off and implies `-NoMac`.
`-AuthKeyFile PATH -Yes` runs unattended.

## macOS

An unsigned build cannot read the Apple Passwords item. The installer reads
`ANIX_SOPS_BOOTSTRAP_FILE` first, then asks `apw`, the keychain, and the default
0600 file. On anix, run `anix apw bootstrap` once.

1. Run `nix run github:win0na/anix#anix -- apw install`, then
   `~/.local/bin/apw login`, `~/.local/bin/apw join` if needed, and
   `~/.local/bin/apw sync`.
2. Run `bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")`.
3. Answer the prompts, wait for the switch. If `apw` cannot open the vault,
   export on another host; [Troubleshooting](troubleshooting.md) has the path.

FileVault is off by default; `--keep-filevault` breaks auto-login. Standalone
Tailscale.app is the default Mac backend and logs in through its GUI. For the
daemon, remove it and reboot. The first SSH switch opens Terminal for App
Management.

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

The installer stops on WSL1 and WSL2 without systemd, and names the fix. It
returns 3 when `.wslconfig` needs a change: run `wsl --shutdown`, restart the
distro, and rerun.

## Updates and SSH

Run `anix install` again inside an existing host. `anix rebuild` switches the
current host. `anix rebuild amac` builds the Mac from anix.

anix accepts keys only on 4597; the Mac uses 22. From Windows, run
`ssh -p 4597 USER@localhost`. From another tailnet machine, run
`ssh -p 4597 USER@anix`, or `ssh USER@amac` for the Mac.

To install over SSH, save the script, run `gsudo cache on`, then run
`powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Yes`.
An SSH session cannot answer a UAC prompt.
