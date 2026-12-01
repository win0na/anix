# Install

Installs anix on Windows, Ubuntu WSL, NixOS, or macOS, locally or over SSH.
Needs Ubuntu 24.04 or newer on WSL2, Windows 11 with WSL2, NixOS, or macOS
15 or newer, plus administrator rights on Windows and 5 GB of disk. Nix is not required.

## Local

On Ubuntu WSL, NixOS, or macOS:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/win0na/anix/main/scripts/install)
```

The script installs Nix, clones the repository to `~/.config/anix`, and runs
`anix install`. `--yes` accepts the defaults; `--dry-run` prints the plan.

On Ubuntu WSL it passes `--fresh`: NixOS is imported beside Ubuntu, and the
checkout, `local/`, and your keys are copied. `~/src` is not. Run
`anix migrate` first for an encrypted export of the whole distro.

On Windows, in an elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex
```

The script enables WSL, downloads the pinned image (550 MB), creates the Linux
user, writes `local/anix.toml`, and starts the installer in tmux; the first
switch can take 20 minutes. `anix install` asks for the Linux user, macOS short
name, Mac SSH host, project root, and time zone, offers to authorize pasted SSH
keys (blank finishes), then writes the keys and secrets, switches the host, and
offers to prepare the Mac. `--no-mac` skips that; `--yes` skips the prompts and
tunnel login. If Windows has no SSH key, the script creates one and prints it.

## Over SSH

The one-line commands are the same; an SSH session cannot answer a UAC prompt.

### Windows

Cache one elevation, save the script, and run it with `-Yes`:

```powershell
choco install gsudo -y
gsudo config CacheDuration 03:00:00
gsudo cache on
iwr https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 -OutFile "$env:TEMP\anix.ps1"
& "$env:TEMP\anix.ps1" -Yes
```

### Ubuntu WSL

From an elevated PowerShell, run `wsl --shutdown` and `wsl -d Ubuntu`, then
reconnect; the installer checks interop, and `anix interop` repeats it.

Without a tty it prints the four values and exits 1; use `--yes` or `ssh -t`.

`local/` stays gitignored; back up `~/.config/sops/age/keys.txt`. Run
`anix doctor` next.
