# anix

One flake installs a NixOS-WSL machine on Windows and a nix-darwin Mac. One
CLI, `anix`, manages the keys, secrets, and daily commands for both.

## Install

On Ubuntu WSL, NixOS-WSL, or macOS:

```sh
bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
```

On Windows:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
```

[Install](docs/install.md) covers every platform, SSH included.
[How it works](docs/how-it-works.md) explains what the scripts do.

## First run

`anix install` asks for the Linux user, the macOS short name, the Mac SSH
host, the project root, and the time zone. It writes `local/anix.toml`,
`local/.sops.yaml`, `local/secrets/secrets.yaml`, `local/host.toml`, and
`local/mac-builder.pub`, all gitignored. A fresh `--yes` install with Tailscale
on and no key writes no secrets file. Run `anix tailscale key` or an
interactive install to add one.

Back up `~/.config/sops/age/keys.txt`. Without it, secrets do not decrypt.

## Command line

```sh
anix doctor        # what this machine is missing
anix rebuild       # switch this host
anix rebuild amac  # build the Mac from the NixOS machine
anix mac           # prepare the Mac over SSH
anix ios           # build an iOS app on the Mac
```

Run `anix install` again to update a host. `anix mount-src` and `anix projects`
share the project root, `anix apw` backs up secrets, and `anix herdr` and
`anix ttt` wire the editor. Every command takes `--yes` and `--dry-run`.
[Reference](docs/reference.md) lists every command.

## Requirements

anix runs on Windows 11 with WSL2, Ubuntu 24.04 or newer on WSL2, NixOS-WSL,
or macOS 15 or newer. Apple silicon and Intel Macs both work. Intel builds
track nixpkgs 26.05 and stop when that channel does. Allow about 5 GB of disk,
plus twice the Ubuntu size to migrate.

## Docs

[Install](docs/install.md) · [Migration](docs/migration.md) · [How it works](docs/how-it-works.md) · [Rex](docs/rex.md) · [Reference](docs/reference.md) · [Operate](docs/operate.md) · [Troubleshooting](docs/troubleshooting.md) · [Herdr](docs/herdr.md)

## License

MIT
