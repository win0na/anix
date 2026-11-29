# anix

A NixOS-WSL machine on Windows and a nix-darwin Mac, configured from one flake. One CLI installs either host, keeps their keys and secrets, and runs the daily commands.

## Install

From Ubuntu WSL, NixOS, or macOS:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/win0na/anix/main/scripts/install)
```

From an elevated PowerShell on Windows:

```powershell
irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex
```

The script installs Nix, clones the repository to `~/.config/anix`, and runs `anix install`. The Windows shim enables WSL, imports the pinned NixOS image, and runs the same install inside it.

## First run

`anix install` asks for both logins, the Mac SSH host, and the project root, each defaulted from this machine. It writes `local/anix.toml`, `local/.sops.yaml`, `local/secrets/secrets.yaml` and `local/mac-builder.pub`. All four are gitignored. Back up `~/.config/sops/age/keys.txt`; without it the secrets cannot be decrypted.

## Command line

```sh
anix doctor        # what is missing on this machine
anix rebuild       # switch the current host
anix rebuild amac  # build the Mac from the NixOS machine
anix mac           # prepare the Mac over SSH
anix ios           # build an iOS app on the Mac
```

`anix migrate` moves an Ubuntu WSL install to NixOS-WSL. `anix mount-src` and `anix projects` share the project root, `anix apw` backs up secrets, and `anix herdr` and `anix ttt` wire the editor.

Every command takes `--yes` and `--dry-run`.

## Requirements

- Windows 11 with WSL2, Ubuntu 26.04 on WSL2, NixOS, or macOS 26
- Apple silicon or Intel Mac; Intel support ends with nixpkgs 26.05
- About 5 GB of disk for Nix and the NixOS image
- No Nix install needed; the script adds it

## Docs

[Install](docs/install.md) · [Migration](docs/migration.md) · [Reference](docs/reference.md) · [Operate](docs/operate.md) · [Troubleshooting](docs/troubleshooting.md) · [Editor](docs/editor.md)

## License

MIT
