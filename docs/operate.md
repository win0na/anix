# Operate

Run these commands on an x86_64 NixOS host. [Reference](reference.md) lists
current commands, flags, and paths. [How it works](how-it-works.md) explains the
host file and commit behavior.

## Check the host

- `anix status` prints the hostname, Nix version, `/etc/anix`, the
  `/etc/nixos` link, `/var/lib/anix`, and configured profiles and features.
  Add `--json` for a machine-readable report.
- `anix doctor` checks Nix, host discovery, directories, systemd, `tailscaled`,
  and `sshd`. Exit 0 means no check failed, warnings are allowed, and exit 1
  means a check failed.

## Change profiles and features

1. Preview with `anix profile add desktop --dry-run`.
2. Apply with `anix profile add desktop --yes`.
3. Switch with `anix switch`.

`anix profile add|remove NAME` and `anix feature enable|disable NAME` edit
`/etc/anix/hosts/<host>.nix`, validate the result, and commit the file. They
require a git repository and configured git identity in `/etc/anix`. `--yes`
skips the prompt; without a TTY, `--yes` is required.

Profiles are `base`, `desktop`, `remote-desktop`, `dev`, and `t2`. Features
are `gaming` and `recovery`. `base` is always required. `gaming` requires
`desktop`. Windows coexistence requires `recovery`.

## Switch and update

- `anix switch` rebuilds and switches the current host.
- `anix boot` builds the next boot generation without switching.
- `anix test` activates the configuration without changing the boot default.
- `anix rollback` returns to the previous system generation.
- `anix update` updates `flake.lock` and switches; `--no-switch` stops after the
  lock update.

These commands call `nixos-rebuild` against `/etc/anix#<host>`. Pass
`--dry-run` to print the command without running it. Commit a lock update with
the change that needs the new input, or use `anix update` to switch it.

## Host discovery

The CLI uses `/etc/anix` unless `ANIX_CONFIG_DIR` names another root. The host
defaults to the system hostname unless `ANIX_HOST` sets it. A host name uses
letters, digits, dot, underscore, and dash.

## Other areas

- [Desktop](desktop.md) covers desktop and Punktfunk remote desktop profiles.
- [Secrets](secrets.md) covers sops, age, and recovery keys.
- [Conversion](conversion.md) covers taking over an existing NixOS host.
- [Windows](windows.md) covers NixOS-WSL and Windows helpers.
- [T2 Mac](t2.md) covers T2 hardware preparation.

`anix secrets` manages the sops store and recovery key. `anix desktop` reports
remote desktop services and manages the Punktfunk web password. `anix hardware
detect` reports CPU, memory, GPU, T2, and disk details on x86_64 Linux.

Commands such as `anix install`, `convert`, `reinstall`, `netboot`, `installer`,
`windows`, and `anix secrets initrd` appear in the CLI help but return exit 2
until their implementation lands. [Troubleshooting](troubleshooting.md) covers
failed commands.
