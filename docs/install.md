# Install

Installs anix on Windows, Ubuntu WSL, NixOS-WSL, or macOS, locally or over SSH.
Needs Ubuntu 24.04 or newer on WSL2, Windows 11 with WSL2, NixOS-WSL, or macOS
15 or newer, plus administrator rights on Windows and 5 GB of disk. Nix is not required.

## Local

On Ubuntu WSL, NixOS-WSL, or macOS:

```sh
bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
```

The script installs Nix when missing, then runs `anix install` from the public
flake, which clones or fast-forwards `~/.config/anix`, writes the config, and
switches the host. On Ubuntu WSL, installing Nix stops when systemd is off and
prints the `/etc/wsl.conf` line to add. `--yes` accepts the defaults,
`--dry-run` prints the plan, and `--no-mac` skips the Mac phase.

On Ubuntu WSL it imports NixOS beside Ubuntu by default and copies the
checkout, `local/`, and your keys; `~/src` is not copied. `--migrate` exports
Ubuntu to an encrypted backup first; see [Migration](migration.md).

On Windows:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
```

The script enables WSL, imports the checksum-verified image (550 MB) as
`NixOS`, provisions your Linux user as root, then runs `anix install` as that
user; the first switch can take 20 minutes. When it needs to restart elevated,
it saves a file copy of itself and hands that to gsudo, so the piped form
works. `-Action` runs one step, `-Yes` skips prompts, and `-Migrate` exports
an existing Ubuntu WSL first; use the file form (`iwr ... -OutFile ...; & ...
-Yes`) when you need to pass those switches. Without `-Yes`, it asks before
reusing an existing distro and `anix install` asks its own questions.

`anix install` asks for the two logins, the Mac SSH host, the project root,
and the time zone, offers to authorize pasted keys (blank finishes), writes
the keys and secrets, switches, and offers to prepare the Mac. `--yes` skips
the prompts and tunnel login; a missing Windows SSH key is created and printed.

## Over SSH

The commands are the same; an SSH session cannot answer a UAC prompt. Install
gsudo (`winget install gerardog.gsudo`), cache one elevation with
`gsudo cache on`, and run the saved script with `-Yes`. From an elevated
PowerShell, run `wsl --shutdown` and `wsl -d Ubuntu`, then reconnect; the
installer checks interop, and `anix interop` repeats it.

Without a tty the prompts print their values and exit 1; use `--yes` or
`ssh -t`. `local/` stays gitignored; back up `~/.config/sops/age/keys.txt`.
Run `anix doctor` next.
