# Install

Installs anix on Windows, Ubuntu WSL, NixOS-WSL, or macOS, locally or over SSH.
Needs Ubuntu 24.04 on WSL2, Windows 11 with WSL2, NixOS-WSL, or macOS 15, admin
rights on Windows, and 5 GB of disk; Nix is not required.

## Local

On Ubuntu WSL, NixOS-WSL, or macOS:

```sh
bash -o pipefail -c 'f=$(mktemp); trap "rm -f $f" EXIT; curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh" -o "$f" && bash "$f"'
```

The script refuses root and installs Nix when missing, with the anix Cachix keys
in its config. On WSL1 without Nix it stops with `wsl --set-version <distro> 2`.
It then runs `anix install` from `${ANIX_FLAKE:-github:win0na/anix}#anix`, which
clones `ANIX_REPO_URL` to `~/.config/anix`, fast-forwards a clean checkout, and
ignores one under `/mnt`. A pinned `ANIX_FLAKE` (`github:owner/repo/ref#anix`)
wins, and `ANIX_REPO_REF` overrides it; CI pins a revision that way.
`--yes` takes defaults, `--dry-run` prints the plan, `--no-mac` skips the Mac.

On Ubuntu WSL, start the distro from an elevated Windows terminal or with
`gsudo wsl -d Ubuntu`; the install needs that elevated Windows token. It stops
when systemd is off, prints the `/etc/wsl.conf` block, then `wsl --shutdown`.
It imports NixOS beside Ubuntu and copies the checkout, `local/`, and keys, not
`~/src`; `--migrate` exports an encrypted backup first ([Migration](migration.md)).

On a fresh Mac, run `anix install` on anix first or copy the age key and
`local/` across, then `./install.sh`; `--dry-run [--yes]` needs neither.

On Windows:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
```

The script self-elevates through gsudo, enables WSL, writes `[interop]` with
`appendWindowsPath=false`, shuts WSL down once, imports the pinned,
SHA-256-checked image as `NixOS` under `%LOCALAPPDATA%\anix`, provisions your
login as root, then runs `anix install` as that user. A reused distro skips the
import but provisions a missing login, so `-Action Import` then `-Action
Install`, or a rerun after a failed provision, repair it. Actions are
`Install`, `Import`, `Firewall`, `KeepAlive`, `Tssh`, and `Interop`; flags are
`-Distro`, `-Destination`, `-ImageUrl`, `-ImageSha256`, `-User`, `-Yes`,
`-Migrate`, `-NoMac`, `-Flake`. Failures warn and name the action to rerun as
administrator; `-Yes` needs the saved file form.

`anix install` asks for both logins, the Mac host, the project root, the time
zone, and pasted keys, writes the keys and secrets, then switches and offers to
prepare the Mac; `--yes` skips its prompts, and the PowerShell script prints the
Windows `.pub`. Without a tty, prompts print and exit 1; use `--yes` or `ssh -t`.

## Over SSH

The commands are the same; an SSH session cannot answer a UAC prompt. Install
gsudo (`winget install gerardog.gsudo`), run `gsudo cache on`, then the saved
script with `-Yes`. From elevated PowerShell, run `wsl --shutdown` and
`wsl -d Ubuntu`, then reconnect; `anix interop` repeats it. `local/` stays
gitignored; back up `~/.config/sops/age/keys.txt`. Run `anix doctor` next.
