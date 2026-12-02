# Install

Installs anix on Windows, Ubuntu WSL, NixOS-WSL, or macOS, locally or over SSH.
Needs Ubuntu 24.04 on WSL2, Windows 11 with WSL2, NixOS-WSL, or macOS 15, admin
rights on Windows, and 5 GB of disk, plus twice the Ubuntu size to migrate.

## Local

On Ubuntu WSL, NixOS-WSL, or macOS:

```sh
bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
```

The script refuses root and plain Linux (no WSL, no `/etc/NIXOS`) before Nix; a WSL1 distro (`/dev/vsock` absent)
stops with `wsl --set-version <distro> 2`. It then runs `anix install` from `${ANIX_FLAKE:-github:win0na/anix}#anix`:
clones `ANIX_REPO_URL` to `~/.config/anix`, fast-forwards a clean checkout, ignores one under `/mnt`. A pinned
`ANIX_FLAKE` (`github:owner/repo/ref#anix`) wins; `ANIX_REPO_REF` overrides it. `--yes` takes defaults, `--dry-run`
prints the plan, `--no-mac` skips the Mac.

On Ubuntu WSL, start elevated or with `gsudo wsl -d Ubuntu`. It
stops when systemd is off, prints the `/etc/wsl.conf` block, then `wsl --shutdown`. It imports
NixOS beside Ubuntu and copies the checkout, `local/`, and keys, not `~/src`; `--migrate`
encrypts the tar `install.ps1 -Migrate` exported, or refuses with the manual `wsl --terminate`
and `wsl --export` steps ([Migration](migration.md)); a supplied tar defaults yes and is never deleted except its own kept export.

On a fresh Mac, run `anix install` first, or copy the age key and `local/`, then `./install.sh`; `--dry-run` needs neither, takes defaults, and never prompts.

On Windows:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
```

The script self-elevates through gsudo, enables WSL, writes `[interop]` with `appendWindowsPath=false`,
imports the pinned, SHA-256-checked image as `NixOS` under `%LOCALAPPDATA%\anix`, provisions your
login, then runs `anix install`. A custom `-ImageUrl` needs its own `-ImageSha256`. An existing
`NixOS` is reused only at the anix destination, else fails "not the anix disk; unregister it or choose
another name"; an unbootable one says `wsl -d NixOS`. A reused distro skips the import; `-Action
Install` provisions a missing login, `-Action Import` does not. When `[interop]` changes it asks
before `wsl --shutdown`; `-Yes` consents. `-Migrate` uses the first Ubuntu distro with a login among
`-User`, its sanitized form, and the distro default (never root), else fails naming each distro and
login tried. A `path:`, `https:`, or PR-ref `-Flake` without `-SelfUrl` needs the
saved script: `irm | iex` refuses and prints the `iwr ... -OutFile install.ps1` form.
Actions are `Install`, `Import`, `Firewall`, `KeepAlive`, `Tssh`, `Interop`; flags are `-Distro`,
`-Destination`, `-ImageUrl`, `-ImageSha256`, `-User`, `-Yes`, `-Migrate`, `-NoMac`, `-Flake`.
Failures warn.

`anix install` asks for both logins, the Mac host, the project root, time zone, and pasted keys,
writes the keys and secrets, then switches and offers to prepare the Mac; `--yes` skips
its prompts, and the PowerShell script prints the Windows `.pub`. Without a tty, prompts
print and exit 1; use `--yes` or `ssh -t`.

## Over SSH

The commands are the same; an SSH session cannot answer a UAC prompt. Install
gsudo (`winget install gerardog.gsudo`), run `gsudo cache on`, then the saved
script with `-Yes`. From elevated PowerShell, `wsl --shutdown` and `wsl -d Ubuntu`;
`anix interop` repeats it. Back up `local/`, the age key, and
`~/.ssh/mac-builder` with its `.pub`; run `anix doctor` next.
