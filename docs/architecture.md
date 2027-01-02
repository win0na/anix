# Architecture

anix keeps the distribution, host configuration, installer, and CLI in
purpose-specific directories. The upstream flake contains generic CI hosts and
templates. Each real machine keeps its host configuration in `/etc/anix`.

## Repository layout

- `nix/` holds options, features, the NixOS module, Den aspects, the host
  builder, and host templates.
- `pkgs/` holds retained packages and overlays.
- `cli/` is the Rust `anix` crate.
- `installer/` holds bootstrap scripts, live installer scripts, and Windows
  helpers. The ISO and netboot Nix modules live in `nix/iso/`.
- `config/` holds tooling configuration such as Vale, typos, and git hooks.
- `docs/` holds guides, reference, writing rules, and the refactor plan.
- `tests/` holds checks, VM and CLI tests, and end-to-end suites.

## Flake and host builder

`nix/flake.nix` uses flake-parts and Den. It exports
`anix.lib.mkHostFlake`, the NixOS module, and `packages.x86_64-linux.anix`. It
also exports installer and netboot packages `iso`, `t2-iso`, `t2-iso-no-firmware`,
`netboot-ipxe`, `netboot-kernel`, and `netboot-initrd`, and evaluates the CI
hosts `ci-base`, `ci-wsl`, `ci-server`, and `ci-t2`. The CLI installer and
netboot commands are still scaffold.

A host flake has one input, `anix`, and calls `anix.lib.mkHostFlake` with a host
name and host modules. The output contains `nixosConfigurations.<host>` and a
lightweight `anixConfigurations.<host>.json` snapshot. The CLI reads the JSON
snapshot with `nix eval` and calls `nixos-rebuild` against
`/etc/anix#<host>` for switch, boot, test, and rollback. The host builder
validates platform modules before choosing WSL or T2 imports.

## Host state

- `/etc/anix` is the root-owned git repository for the machine. It holds
  `flake.nix`, `flake.lock`, `hosts/<host>.nix`, sops configuration, and
  encrypted secrets.
- `/etc/nixos` links to `/etc/anix`.
- `/var/lib/anix` holds state and secret keys.
- Profile and feature mutations render `hosts/<host>.nix` atomically, validate
  Nix syntax, and commit the change. A commit failure aborts the operation.

## Profiles and features

Profiles live in `nix/options.nix` and the feature modules. Assertions require
`base`, require `desktop` for `gaming`, and require `recovery` for Windows
coexistence. The CLI mirrors those validation rules before writing a host file.

## Checks

`tests/check.sh` runs the repository gate. It evaluates the CI hosts, checks
the shell and PowerShell scripts, runs the Rust and Node tests, and runs docs
and spelling checks. The full gate also runs Vale when it is available. Docs
follow [Writing docs](writing.md).
