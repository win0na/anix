# anix

Two machines, one flake. `anix` is NixOS-WSL on Windows; `amac` is nix-darwin on a Mac. One CLI installs either host, keeps their keys and secrets, and runs the daily commands.

## Install

Ubuntu WSL, NixOS or macOS:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/win0na/anix/main/scripts/install)
```

Windows, from an elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex
```

The shim installs Nix, clones the repository to `~/.config/anix`, and runs `anix install`. On Windows it enables WSL, imports the pinned NixOS image, and runs the same path inside NixOS.

## What you can do

- Install or migrate: `anix install`, `anix migrate`
- Prepare the Mac over SSH: `anix mac`
- Check the machine: `anix doctor`, `anix doctor --json`
- Rebuild a host: `anix rebuild`, `anix rebuild amac`
- Share the project root: `anix mount-src`, `anix projects`
- Back up secrets: `anix apw`
- Editor hooks: `anix herdr`, `anix ttt`
- Build an iOS app on the Mac: `anix ios`

Every command takes `--yes` (no prompts) and `--dry-run` (print the plan).

## Requirements

- Windows 11 with WSL2, Ubuntu 26.04 on WSL2, NixOS, or macOS 26
- Apple silicon or Intel Mac; Intel support ends with nixpkgs 26.05
- About 5 GB of disk for Nix and the image
- No Nix install needed; the shim adds it

## Use

```sh
anix install      # first run; one confirm screen
anix doctor       # what is missing on this machine
anix rebuild      # switch the current host
```

`anix install` writes `local/anix.toml`, `local/.sops.yaml`, `local/secrets/secrets.yaml` and `local/mac-builder.pub`. All four are gitignored. Back up `~/.config/sops/age/keys.txt`; without it the secrets cannot be decrypted.

## Docs

- [Install](docs/install.md)
- [Migration](docs/migration.md)
- [Reference](docs/reference.md)
- [Operate](docs/operate.md)
- [Troubleshooting](docs/troubleshooting.md)
- [Editor](docs/editor.md)

## License

MIT
