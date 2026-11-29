# anix

Two machines, one flake. `anix` is NixOS-WSL on Windows; `amac` is nix-darwin on a Mac. The `anix` CLI installs either host, keeps their keys and secrets, and runs the daily commands.

## Install

Ubuntu WSL or macOS:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/win0na/anix/main/scripts/install)
```

Windows, from an elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex
```

The shim installs Nix, clones the repository to `~/.config/anix`, and runs `anix install`. On Windows it enables WSL, imports the pinned NixOS image, and runs the same line inside NixOS.

## What you can do

- Install or migrate: `anix install`, `anix migrate`
- Check the machine: `anix doctor`, `anix doctor --json`
- Rebuild a host: `anix rebuild`, `anix rebuild amac`
- Share the project root: `anix mount-src`
- Move home directories under it: `anix projects`
- Build an iOS app on the Mac: `anix ios`

Every command takes `--yes` (no prompts) and `--dry-run` (print the plan).

## Requirements

- Windows 11 with WSL2, or Ubuntu 26.04 on WSL2, or NixOS
- macOS 26, Apple silicon or Intel; Intel support ends with nixpkgs 26.05
- About 5 GB of disk for Nix and the image
- No Nix install needed; the shim adds it

## Use

```sh
anix install      # first run; one confirm screen
anix doctor       # what is missing on this machine
anix rebuild      # switch the current host
```

`anix install` writes `local/anix.toml`, `local/.sops.yaml`, `local/secrets/secrets.yaml` and `local/mac-builder.pub`. All four are gitignored. Back up `~/.config/sops/age/keys.txt`; without it the secrets cannot be decrypted.

Remote Mac preparation, Apple Passwords backup and the Herdr/ttt editor hooks still run from `scripts/`; see the reference.

## Docs

- [Install](docs/install.md)
- [Reference](docs/reference.md)
- [Operate](docs/operate.md)
- [Troubleshooting](docs/troubleshooting.md)
- [Editor](docs/editor.md)

## License

MIT
