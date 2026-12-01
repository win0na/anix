# anix

One flake installs and runs a NixOS-WSL machine on Windows and a nix-darwin
Mac. One CLI keeps their keys and secrets and runs the daily commands.

## Install

On Ubuntu WSL, NixOS, or macOS:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/win0na/anix/main/scripts/install)
```

On Windows, in an elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex
```

Both scripts install Nix, clone the repository to `~/.config/anix`, and run
`anix install`. The Windows script enables WSL and imports the pinned NixOS
image first. [Install](docs/install.md) covers every path, including SSH.

## First run

`anix install` asks for both logins, the Mac SSH host, and the project root,
each defaulted from this machine. It writes `local/anix.toml`,
`local/.sops.yaml`, `local/secrets/secrets.yaml`, and `local/mac-builder.pub`;
all four are gitignored. Back up `~/.config/sops/age/keys.txt`; without it the
secrets cannot be decrypted.

## Command line

```sh
anix doctor        # what is missing on this machine
anix rebuild       # switch the current host
anix rebuild amac  # build the Mac from the NixOS machine
anix mac           # prepare the Mac over SSH
anix ios           # build an iOS app on the Mac
```

`anix migrate` moves an Ubuntu WSL install to NixOS-WSL. `anix mount-src` and
`anix projects` share the project root, `anix apw` backs up secrets, and
`anix herdr` and `anix ttt` wire the editor. Every command takes `--yes` and
`--dry-run`.

## Requirements

Windows 11 with WSL2, Ubuntu 24.04 or newer on WSL2, NixOS, or macOS 15 or
newer; an Apple silicon or Intel Mac, with Intel support ending at nixpkgs
26.05; about 5 GB of disk. The script adds Nix.

## Docs

[Install](docs/install.md) · [Migration](docs/migration.md) · [Reference](docs/reference.md) · [Operate](docs/operate.md) · [Troubleshooting](docs/troubleshooting.md) · [Editor](docs/editor.md)

## License

MIT
