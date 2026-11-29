# Install

Covers a first install on Ubuntu WSL, Windows, NixOS or macOS, and what the installer writes.

## Before you start

- Ubuntu 26.04 on WSL2, Windows 11 with WSL2, or macOS 26
- About 5 GB of disk
- No Nix install; the shim adds it

## Ubuntu WSL or macOS

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/win0na/anix/main/scripts/install)
```

The shim installs Nix, clones the repository to `~/.config/anix`, and runs `anix install`. Add `--yes` to accept defaults, or `--dry-run` to see the plan.

`anix install` shows one screen with the Linux user, the macOS short name, the Mac SSH host and the project root. Press Enter to accept a default. It then writes `local/anix.toml`, creates the personal age key and `~/.ssh/mac-builder`, builds `local/secrets/secrets.yaml`, and switches the host with `nixos-rebuild` or `darwin-rebuild`.

On NixOS the first switch installs sops and the builder key at `/etc/nix/mac-builder`.

## Windows

Run this in an elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex
```

It enables the WSL features, writes `.wslconfig`, imports the pinned NixOS-WSL image, opens TCP 2049, and runs the same `curl` line inside NixOS under tmux.

## Migrating Ubuntu

```sh
anix migrate
```

It exports Ubuntu to `%USERPROFILE%\anix-ubuntu-backup.tar.age`, imports NixOS, copies the checkout, keys and project directories, and starts `anix install` inside NixOS. Run it as your user, not root. Ubuntu is kept; unregister it after the install finishes.

## What stays local

`local/anix.toml`, `local/.sops.yaml`, `local/secrets/secrets.yaml` and `local/mac-builder.pub` are gitignored. `flake.nix` reads them through a `path:` ref, so evaluate with `nix build path:.#anix` when the local config must apply.

Back up `~/.config/sops/age/keys.txt`. Without it the secrets cannot be decrypted.

## Next

```sh
anix doctor
```
