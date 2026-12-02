# Install

Installs anix on Windows, Ubuntu WSL, NixOS-WSL, or macOS, locally or over SSH.
Needs Ubuntu 24.04 or newer on WSL2, Windows 11 with WSL2, NixOS-WSL, or macOS
15 or newer, plus administrator rights on Windows and 5 GB of disk. Nix is not
required.

## Local

On Ubuntu WSL, NixOS-WSL, or macOS:

```sh
bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
```

The script refuses root and installs Nix when missing: the upstream daemon with
the anix Cachix keys in its config. It then hands every argument to
`anix install` from `${ANIX_FLAKE:-github:win0na/anix}#anix`. That command
clones `ANIX_REPO_URL` to `~/.config/anix` when absent, fast-forwards it when
clean, and ignores a checkout under `/mnt`. `--yes` accepts defaults,
`--dry-run` prints the plan, and `--no-mac` skips the Mac phase.

On Ubuntu WSL, installing Nix stops when systemd is off and prints the
`/etc/wsl.conf` block to add, then `wsl --shutdown` from Windows. It imports
NixOS beside Ubuntu by default and copies the checkout, `local/`, and your
keys; `~/src` is not copied. `--migrate` exports Ubuntu to an encrypted backup
first; see [Migration](migration.md).

On Windows:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
```

The script self-elevates through gsudo, enables WSL, writes `[interop]` with
`appendWindowsPath=false`, shuts WSL down once, imports the pinned,
SHA-256-checked image as `NixOS` under `%LOCALAPPDATA%\anix`, provisions your
login as root, then runs `anix install` as that user. A reused distro skips the
import and provisioning. Actions are `Install`, `Import`, `Firewall`,
`KeepAlive`, `Tssh`, and `Interop`; flags are `-Distro`, `-Destination`,
`-ImageUrl`, `-ImageSha256`, `-User`, `-Yes`, `-Migrate`, `-NoMac`, and
`-Flake`. `-Yes` is not the default: pass it with the file form,
`iwr ... -OutFile install.ps1; & .\install.ps1 -Yes`.

`anix install` asks for the two logins, the Mac SSH host, the project root,
and the time zone, offers to authorize pasted keys (blank finishes), writes
the keys and secrets, switches, and offers to prepare the Mac. `--yes` skips
the prompts; the Windows `.ssh\id_ed25519.pub` is printed.

## Over SSH

The commands are the same; an SSH session cannot answer a UAC prompt. Install
gsudo (`winget install gerardog.gsudo`), cache one elevation with
`gsudo cache on`, and run the saved script with `-Yes`. From an elevated
PowerShell, run `wsl --shutdown` and `wsl -d Ubuntu`, then reconnect; the
installer checks interop, and `anix interop` repeats it.

Without a tty the prompts print their values and exit 1; use `--yes` or
`ssh -t`. `local/` stays gitignored; back up `~/.config/sops/age/keys.txt`.
Run `anix doctor` next.
