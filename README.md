# anix

One flake installs and runs a NixOS-WSL machine on Windows and a nix-darwin
Mac. One CLI keeps their keys and secrets and runs the daily commands.

## Install

On Ubuntu WSL, NixOS-WSL, or macOS:

```sh
bash -o pipefail -c 'f=$(mktemp); trap "rm -f $f" EXIT; curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh" -o "$f" && bash "$f"'
```

On Windows, in PowerShell:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
```

The shell script adds Nix when missing, then runs `anix install` from the
public flake; the CLI clones or fast-forwards `~/.config/anix`. The Windows
script enables WSL, imports the pinned image, provisions your user, and hands
off to that install. Every path, SSH included, is in [Install](docs/install.md).

## First run

`anix install` asks for both logins, the Mac SSH host, the project root, and
the time zone. It writes `local/anix.toml`, `local/.sops.yaml`,
`local/secrets/secrets.yaml`, and `local/mac-builder.pub`, all gitignored.
Back up `~/.config/sops/age/keys.txt`; without it secrets do not decrypt.

## Command line

```sh
anix doctor        # what is missing on this machine
anix rebuild       # switch the current host
anix rebuild amac  # build the Mac from the NixOS machine
anix mac           # prepare the Mac over SSH
anix ios           # build an iOS app on the Mac
```

`anix install` owns the checkout, imports NixOS beside Ubuntu on WSL, and
`--migrate` encrypts the backup `install.ps1 -Migrate` exports from Windows; a
manual export goes in `ANIX_BACKUP_TAR`. `anix mount-src` and `anix projects`
share the project root, `anix apw` backs up secrets, and `anix herdr` and
`anix ttt` wire the editor. Every command takes `--yes` and `--dry-run`.

## Requirements

Windows 11 with WSL2, Ubuntu 24.04 or newer on WSL2, NixOS-WSL, or macOS 15 or
newer; an Apple silicon or Intel Mac, with Intel support ending at nixpkgs
26.05; about 5 GB of disk. The script adds Nix.

## Docs

[Install](docs/install.md) · [Migration](docs/migration.md) · [Reference](docs/reference.md) · [Operate](docs/operate.md) · [Troubleshooting](docs/troubleshooting.md) · [Editor](docs/editor.md)

## License

MIT
