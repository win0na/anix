# anix

One flake installs and runs a NixOS-WSL machine on Windows and a nix-darwin
Mac. One CLI, `anix`, keeps their keys and secrets and runs the daily commands.

## Install

On Ubuntu WSL, NixOS-WSL, or macOS:

```sh
bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/install.sh")
```

On Windows:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" | iex
```

[Install](docs/install.md) has the steps for every platform, SSH included.
[How it works](docs/how-it-works.md) explains what each script does.

## First run

`anix install` asks for the Linux user, the macOS short name, the Mac SSH
host, the project root, and the time zone. It writes `local/anix.toml`,
`local/.sops.yaml`, `local/secrets/secrets.yaml`, `local/host.toml`, and
`local/mac-builder.pub`, all gitignored. A fresh `--yes` install with Tailscale
on and no key writes no secrets file. Run `anix tailscale key` or an interactive
install to add it.

Back up `~/.config/sops/age/keys.txt`. Without it, secrets do not decrypt.

## Command line

```sh
anix doctor        # what is missing on this machine
anix rebuild       # switch the current host
anix rebuild amac  # build the Mac from the NixOS machine
anix rebuild anix  # build anix from the Mac
anix mac           # prepare the Mac over SSH
anix ios           # build an iOS app on the Mac
```

Run `anix install` again to update a host. `anix mount-src` and `anix projects`
share the project root, `anix apw` backs up secrets, and `anix herdr` and
`anix ttt` wire the editor. Most commands take `--yes` and `--dry-run`.
Commands that ask for a new secret still prompt.
[Reference](docs/reference.md) lists every command.

## Requirements

anix runs on Windows 11 with WSL2, Ubuntu 24.04 or newer on WSL2, NixOS-WSL,
or macOS 15 or newer. An Apple silicon or Intel Mac works. Intel support ends
at nixpkgs 26.05. Allow about 5 GB of disk, plus twice the Ubuntu size to
migrate.

## Docs

[Install](docs/install.md) · [Migration](docs/migration.md) · [How it works](docs/how-it-works.md) · [Rex](docs/rex.md) · [Reference](docs/reference.md) · [Operate](docs/operate.md) · [Troubleshooting](docs/troubleshooting.md) · [Herdr](docs/herdr.md)

## License

MIT
