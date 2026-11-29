# Install

Covers a first install on Ubuntu WSL, Windows, NixOS or macOS, and what the installer writes.

## Before you start

- Ubuntu 26.04 on WSL2, Windows 11 with WSL2, NixOS, or macOS 26
- About 5 GB of disk
- No Nix install; the shim adds it

## Ubuntu WSL, NixOS or macOS

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/win0na/anix/main/scripts/install)
```

The shim installs Nix, clones the repository to `~/.config/anix`, and runs `anix install`. Add `--yes` to accept defaults, or `--dry-run` to see the plan.

`anix install` shows one screen with the Linux user, macOS short name, Mac SSH host, and project root. Press Enter to accept a default. It writes `local/anix.toml`, creates the personal age key and `~/.ssh/mac-builder`, builds `local/secrets/secrets.yaml`, and switches the host with `nixos-rebuild` or `darwin-rebuild`.

On the Mac, `anix mac` prepares the machine over SSH: Screen Sharing, power settings, the host recipient, auto-login, and the first switch in Terminal.

## Windows

Run this in an elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex
```

It enables the WSL features, writes `.wslconfig`, imports the pinned NixOS-WSL image, then runs the same install path inside NixOS.

## Migrating Ubuntu

`anix migrate` exports Ubuntu, imports NixOS, copies the checkout, keys and projects, and starts `anix install`. See [Migration](migration.md).

## What stays local

`local/` is gitignored. `flake.nix` reads it through a `path:` ref, so use `anix rebuild`; a plain `nix build .` sees placeholder users.

Back up `~/.config/sops/age/keys.txt`. Without it the secrets cannot be decrypted.

## Next

```sh
anix doctor
```
