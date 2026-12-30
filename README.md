# anix

One flake installs a NixOS-WSL machine on Windows and a nix-darwin Mac. One
CLI, `anix`, manages the keys, secrets, and daily commands for both.

## Install

Windows is the default. In PowerShell:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
```

macOS and Ubuntu WSL:

```sh
bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
```

[Install](docs/install.md) covers every path, SSH included.
[How it works](docs/how-it-works.md) explains the scripts.

## First run

`anix install` detects your user and time zone, defaults the project root and
Mac identity, asks you to confirm them, and shows one plan before the switch.
It writes `local/anix.toml`, `local/.sops.yaml`, `local/secrets/secrets.yaml`,
`local/host.toml`, and `local/mac-builder.pub`, all gitignored.

`anix install` generates the keys and secrets on any host. `anix apw install`
and `anix apw bootstrap` optionally back them up in Apple Passwords. A Mac
restores that item, or a 0600 `ANIX_SOPS_BOOTSTRAP_FILE`, when present; an
unsigned build cannot read the item itself.

## Command line

```sh
anix doctor        # what this machine is missing
anix rebuild       # switch this host
anix rebuild amac  # build the Mac from the NixOS machine
anix mac           # prepare the Mac over SSH
anix ios run       # build and launch a simulator app on macOS
```

Run `anix install` again to update a host. Commands that change a host accept
`--yes` and `--dry-run`. [Reference](docs/reference.md) lists every command.

## Requirements

anix runs on Windows 11 with WSL2, Ubuntu 24.04 or newer on WSL2, NixOS-WSL,
or macOS 15 or newer. Apple silicon and Intel Macs both work. Intel builds
track nixpkgs 26.05 and stop when that channel does. Allow about 5 GB of disk.

## Docs

[Install](docs/install.md) · [How it works](docs/how-it-works.md) · [Rex](docs/rex.md) · [Reference](docs/reference.md) · [Operate](docs/operate.md) · [Troubleshooting](docs/troubleshooting.md) · [Herdr](docs/herdr.md) · [iOS](docs/ios.md) · [REA](docs/rea.md) · [Blood](docs/blood.md)

## License

MIT
