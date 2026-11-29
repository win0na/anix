# Reference

The `anix` command surface, the paths it owns, and the scripts that remain.

## Commands

| Command | Purpose |
| --- | --- |
| `anix install` | Install or update this host |
| `anix migrate` | Migrate Ubuntu WSL to NixOS-WSL |
| `anix doctor [host]` | Check the machine; `--json` for machine output |
| `anix rebuild [host]` | Switch `anix` or `amac` |
| `anix mount-src` | Mount the anix project root over NFS (macOS) |
| `anix projects [NAME...]` | Move home directories under the project root |
| `anix ios PROJECT SCHEME [UDID]` | Build and install an iOS app on the Mac |
| `anix version` | Print the version |

`host` is `anix` or `amac`; without it the command uses the current machine.

## Global flags

| Flag | Effect |
| --- | --- |
| `--yes` | Accept defaults and never prompt |
| `--dry-run` | Print the plan without changing anything |

`anix ios` also takes `--build-only` and `--configuration NAME` (default `Release`).

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Done |
| `1` | Failed |
| `2` | Usage error |
| `3` | A human must act: install Nix, approve a prompt, restore a key |

## Configuration

`local/anix.toml` is the only source of machine settings:

```toml
anix = "winona"
amac = "winona"
macHost = "amac"
projectsDir = "src"
```

`flake.nix` reads the same file with `builtins.fromTOML` and falls back to the anix/amac placeholders. Nix cannot see gitignored files, so use `path:` refs: `nix build path:.#anix`, `nixos-rebuild switch --flake path:$PWD#anix`. `anix` already does this.

## Paths

| Path | Contents |
| --- | --- |
| `local/anix.toml` | Machine settings |
| `local/.sops.yaml` | Public age recipients |
| `local/secrets/secrets.yaml` | Encrypted secrets; gitignored |
| `local/mac-builder.pub` | Mac builder public key |
| `~/.config/sops/age/keys.txt` | Personal age key |
| `~/.ssh/mac-builder` | Mac builder key pair |
| `/etc/nix/mac-builder` | Builder key installed by sops |
| `/etc/ssh/ssh_host_ed25519_key` | Host key and age recipient |

## Secrets

`sops-nix` decrypts `local/secrets/secrets.yaml` at activation. `anix install` creates it from the personal key, then adds the host recipient with `sops updatekeys`. `local/secrets/secrets.yaml` is not committed; back it up with `scripts/apw` or your password manager.

## Still shell

These run from `scripts/` and are not Rust yet:

| Script | Purpose |
| --- | --- |
| `setup-remote-mac` | Prepare the Mac over SSH, enable Screen Sharing, run the first switch |
| `mac-screen-sharing` | Turn Screen Sharing on from anix |
| `apw` | Apple Passwords wrapper for the age-key backup |
| `install-apw` | Build and install the pinned `apw` binary |
| `herdr-action`, `herdr-ide` | Herdr layout shortcuts called by plugins |
| `ttt-handoff` | Open a file in VS Code on the Mac |
| `install-herdr-plugins.sh` | Link the pinned Herdr plugins |
| `bootstrap-windows.ps1` | Windows entry shim |
| `install` | URL entry shim |
| `check.sh` | Repository validation |

## Repository checks

```sh
scripts/check.sh
./tests/e2e/run.sh
```

`check.sh` evaluates both hosts, runs shellcheck and `pwsh` parsing, runs the Rust and Node tests, and checks spelling. The e2e suite runs the Rust CLI and stubbed installers under `bats`.
