# Install

anix installs on Ubuntu WSL, NixOS-WSL, macOS, or Windows 11 with WSL2. A Mac
needs macOS 15 or newer. Allow 5 GB of disk; migration needs twice the Ubuntu
size.

Run commands as your user, not root. The installer refuses root, because sudo
would put the checkout, keys, and secrets under `/root`. [How it works](how-it-works.md)
explains the installers, [Reference](reference.md) lists flags and paths, and
[Rex](rex.md) covers Rex and host Tailscale.

## Ubuntu WSL

Windows interop needs an elevated token. Start Ubuntu from an elevated Windows
terminal, or run `gsudo wsl -d Ubuntu` first.

The installer stops on WSL1 and on WSL2 without systemd, and names the fix.
For WSL1, run `wsl --set-version <distro> 2` from Windows. With no systemd, add
`[boot]` with `systemd=true` to `/etc/wsl.conf`, run `wsl --shutdown` from
Windows, then start Ubuntu again. The installer returns 3 when a `.wslconfig`
change is pending: run `wsl --shutdown`, restart Ubuntu, and rerun it.

1. Run the installer.
   ```sh
   bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
   ```
2. Answer the prompts.
3. Wait for the switch. `anix doctor` exits 0 when the host is ready. A fresh
   host exits 3 until both nodes enroll; follow its action lines.

## NixOS-WSL

Run the same installer and answer the prompts. The switch and the readiness
check match Ubuntu. A stop on `.wslconfig` takes the same `wsl --shutdown` fix.

## macOS

Copy three things from the anix host first: `~/.config/sops/age/keys.txt`,
`local/`, and `~/.ssh/mac-builder` with its `.pub`. `anix install` stops
without the personal key or `local/`.

A Mac with no `~/.config/anix/local` is fresh, and `anix mac` turns Tailscale
and Rex on. A copied `local/` keeps its flags; one without `host.toml` leaves
both off. `--minimal` seeds both off, and you enable them after boot.

The Mac step disables FileVault by default so auto-login can work.
`--keep-filevault` keeps it on and leaves auto-login broken. Before the switch,
remove the old Tailscale app and delete or rename its `amac` node.

1. Run the installer. Missing Command Line Tools install through
   `softwareupdate`, and the run waits without a GUI click.
2. Answer the prompts.
3. Wait for the switch, as on Ubuntu.

## Windows

1. Run the installer in PowerShell.
   ```powershell
   irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
   ```
2. Approve the elevation prompt. The run continues as administrator.
3. Wait for the import and the first switch. Run `wsl -d NixOS -u USER`, then
   `anix doctor` inside that shell.

With Tailscale on, the installer also installs it, names the Windows node
`apc`, and triggers a UAC prompt. `-NoTailscale` leaves Tailscale and Rex off
and implies `--no-mac`. `-AuthKeyFile PATH -Yes` runs unattended.

To keep an existing Ubuntu install, save the script and add `-Migrate`, as
[Migration](migration.md) describes. A custom image needs `-ImageUrl` with its
own `-ImageSha256`.

## SSH

1. The Windows installer writes `%USERPROFILE%\.ssh\id_ed25519`, and its `.pub`
   reaches the host's `~/.ssh/authorized_keys` during `anix install`.
2. Connect on port 4597. From Windows, `ssh -p 4597 USER@localhost`. From
   another tailnet machine, `ssh -p 4597 USER@anix`. The host accepts keys
   only.
3. To install over SSH, save the script, run `gsudo cache on`, then
   `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Yes`.
   An SSH session cannot answer a UAC prompt.
