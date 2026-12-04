# Install

These steps install anix on Ubuntu WSL, NixOS-WSL, macOS, or Windows. It needs Windows 11 WSL2, Ubuntu 24.04 on WSL2, NixOS-WSL, or macOS 15, Windows admin rights, and 5 GB disk, plus twice the Ubuntu size. Run every command as your user, never as root.

What the installers do internally is in [How it works](how-it-works.md), and the flags and paths are in [Reference](reference.md). Rex and host Tailscale are in [Rex](rex.md). A fork can set `ANIX_REPO_URL`, `ANIX_REPO_REF`, or `ANIX_FLAKE`. `USER` below is the Linux user you chose. `anix install` asks for the Linux user, macOS short name, Mac SSH host, project root, and time zone.

## Ubuntu WSL

Windows interop must be elevated. Start Ubuntu from an elevated terminal, or run `gsudo wsl -d Ubuntu` first.

A WSL1 distro stops the installer, so run `wsl --set-version <distro> 2` from Windows and rerun. WSL2 without systemd also stops. Add `[boot]` with `systemd=true` to `/etc/wsl.conf`, run `wsl --shutdown` from Windows, and start Ubuntu again. To keep this install, run the Windows command with `-Migrate` instead, as [Migration](migration.md) describes.

1. Run the installer.
   ```sh
   bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
   ```
   The `anix install` prompts appear.
2. Answer its prompts.
3. Wait for the switch. The host is ready when `anix doctor` exits 0; a fresh host can exit 3 until both nodes enroll.

On WSL, a `.wslconfig` change exits 3: run `wsl --shutdown`, restart the distro, and rerun.

## NixOS-WSL

1. Run the installer.
   ```sh
   bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
   ```
   The `anix install` prompts appear.
2. Answer its prompts.
3. Wait for the switch. The host is ready when `anix doctor` exits 0; a fresh host can exit 3 until both nodes enroll. Follow the action lines.

On WSL, a `.wslconfig` change exits 3: run `wsl --shutdown`, restart, and rerun.

## macOS

Copy `~/.config/sops/age/keys.txt`, `local/`, and `~/.ssh/mac-builder` with its `.pub` from anix first: without the personal key or `local/`, `anix install` stops. A Mac with no `~/.config/anix/local` is fresh, and `anix mac` seeds both flags true. A copied `local/` keeps its flags; a copy without `host.toml` leaves both off.

1. Run the installer.
   ```sh
   bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
   ```
   If Command Line Tools are missing, the run starts their installer and exits. Finish it and run the command again.
2. Answer its prompts.
3. Wait for the switch. The host is ready when `anix doctor` exits 0; a fresh host can exit 3 until both nodes enroll. Follow the action lines.

## Windows

1. Run the installer in PowerShell.
   ```powershell
   irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
   ```
2. Approve the elevation prompt. The run continues as administrator.
3. Wait for the import and the first switch. The host answers when `wsl -d NixOS -u USER` opens a shell.
4. Run `anix doctor` in that shell. The host is ready when it exits 0.

With `tailscale` on, the installer also installs Tailscale and names the Windows node `apc`; Windows asks for UAC for this step. Pass `-NoTailscale` to skip both (it implies `--no-mac`), or `-AuthKeyFile PATH -Yes` to supply the key for an unattended run.

To keep an existing Ubuntu install, save the script and add `-Migrate`, as [Migration](migration.md) describes. A custom image needs `-ImageUrl` with its own `-ImageSha256`.

## SSH

1. On WSL from the Windows installer, use the key `install.ps1` wrote at `%USERPROFILE%\.ssh\id_ed25519`. Its `.pub` is in the host's `~/.ssh/authorized_keys` after `anix install`.
2. Connect on port 4597. From Windows, run `ssh -p 4597 USER@localhost`. From another machine on the Tailscale network, run `ssh -p 4597 USER@anix`. The host accepts keys only.
3. To install over SSH, save the script with `iwr "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" -OutFile install.ps1`, run `gsudo cache on`, then `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Yes`. An SSH session cannot answer a UAC prompt.
