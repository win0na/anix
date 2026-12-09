# Install

These steps install anix on Ubuntu WSL, NixOS-WSL, macOS, or Windows. You need Windows 11 with WSL2, Ubuntu 24.04 on WSL2, NixOS-WSL, or macOS 15, plus Windows admin rights and 5 GB of disk. Migration needs twice the Ubuntu size.

Run commands as your user, not root. [How it works](how-it-works.md) explains the installers. Flags and paths are in [Reference](reference.md), and Rex and host Tailscale are in [Rex](rex.md). A fork can set `ANIX_REPO_URL`, `ANIX_REPO_REF`, or `ANIX_FLAKE`. `USER` is your Linux user. `anix install` asks for the Linux user, macOS short name, Mac SSH host, project root, and time zone.

## Ubuntu WSL

Windows interop must be elevated. Start Ubuntu elevated, or run `gsudo wsl -d Ubuntu` first.

WSL1 stops the installer. Run `wsl --set-version <distro> 2` from Windows and rerun. WSL2 without systemd also stops. Add `[boot]` with `systemd=true` to `/etc/wsl.conf`, run `wsl --shutdown` from Windows, and start Ubuntu again. To keep this install, run the Windows command with `-Migrate`, as [Migration](migration.md) describes.

1. Run the installer.
   ```sh
   bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
   ```
   The `anix install` prompts appear.
2. Answer them.
3. Wait for the switch. The host is ready when `anix doctor` exits 0. A fresh host can exit 3 until both nodes enroll.

A `.wslconfig` change exits 3. Run `wsl --shutdown`, restart, and rerun.

## NixOS-WSL

1. Run the installer.
   ```sh
   bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
   ```
   The `anix install` prompts appear.
2. Answer them.
3. Wait for the switch. The host is ready when `anix doctor` exits 0. A fresh host can exit 3 until both nodes enroll. Follow the action lines.

A `.wslconfig` change exits 3. Run `wsl --shutdown`, restart, and rerun.

## macOS

Copy `~/.config/sops/age/keys.txt`, `local/`, and `~/.ssh/mac-builder` with its `.pub` from anix first. Without the personal key or `local/`, `anix install` stops. A Mac with no `~/.config/anix/local` is fresh, and `anix mac` seeds both flags true. A copied `local/` keeps its flags. A copy without `host.toml` leaves both off. Before the first daemon switch, remove the old macOS Tailscale app and delete or rename its `amac` node in the Tailscale admin console. `tailscaled` otherwise enrolls as `amac-1`, and the switch installs the daemon, drops the cask, but does not remove the app.

1. Run the installer.
   ```sh
   bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
   ```
   If Command Line Tools are missing, the run starts their installer and exits. Finish it and run again.
2. Answer them.
3. Wait for the switch. The host is ready when `anix doctor` exits 0. A fresh host can exit 3 until both nodes enroll. Follow the action lines.

## Windows

1. Run the installer in PowerShell.
   ```powershell
   irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
   ```
2. Approve the elevation prompt. The run continues as administrator.
3. Wait for the import and the first switch. The host answers when `wsl -d NixOS -u USER` opens a shell.
4. Run `anix doctor` in that shell. The host is ready when it exits 0.

With `tailscale` on, the installer also installs Tailscale and names the Windows node `apc`. Windows asks for UAC. Pass `-NoTailscale` to skip both (it implies `--no-mac`), or `-AuthKeyFile PATH -Yes` for an unattended run.

To keep an existing Ubuntu install, save the script and add `-Migrate`, as [Migration](migration.md) describes. A custom image needs `-ImageUrl` with its own `-ImageSha256`.

## SSH

1. On WSL from the Windows installer, use the key `install.ps1` wrote at `%USERPROFILE%\.ssh\id_ed25519`. Its `.pub` is in the host's `~/.ssh/authorized_keys` after `anix install`.
2. Connect on port 4597. From Windows, run `ssh -p 4597 USER@localhost`. From another tailnet machine, run `ssh -p 4597 USER@anix`. The host accepts keys only.
3. To install over SSH, save the script with `iwr "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" -OutFile install.ps1`, run `gsudo cache on`, then `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Yes`. An SSH session cannot answer a UAC prompt.
