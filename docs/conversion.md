# Conversion

`anix convert` takes over an existing NixOS host without reinstalling it. The
command is scaffold in the current CLI; this page describes the design contract
and the safeguards to expect.

## What conversion preserves

Preflight reads the existing system configuration, including flake or channel
sources, `hardware-configuration.nix`, and evaluated filesystems. Conversion
preserves:

- `fileSystems`, `swapDevices`, LUKS, crypttab, initrd, TPM settings, the
  bootloader, kernel parameters, and initrd modules;
- the primary user's groups, wheel membership, and SSH state;
- `stateVersion` and existing accounts through mutable users;
- SSH host keys and authorized keys.

Unsupported storage or boot layouts fail before any write with an actionable
message. Conversion does not rewrite a host to default LUKS, btrfs, or
systemd-boot.

## What conversion writes

- Archives `/etc/nixos` to `/var/lib/anix/backups/<timestamp>` with mode 0700.
- Creates the root-owned `/etc/anix` git repository with a thin host flake and
  `hosts/<host>.nix`.
- Links `/etc/nixos` to `/etc/anix`.
- Sets up sops and age for the host; see [Secrets](secrets.md).
- Reports old services and packages without importing packages into the new host
  configuration.

Review the first switch with `anix switch --dry-run`, then apply it with
`anix switch`. Keep the archived `/etc/nixos` until the host boots and passes
`anix doctor`.

## Remote conversion

`anix convert --remote` is planned. A controller SSHes to the target and runs
preflight checks for root SSH, x86_64, network, and disk safety. Destructive
steps require typed confirmation or `--yes`. Conversion then runs in place.

Install and reinstall over SSH use kexec into the installer with the controller
key and network details staged in RAM. The controller reconnects on the same
address or on an ephemeral Tailscale node. T2 hosts have no netboot fallback.

## Limits

- Non-NixOS Linux is not a conversion target. It can serve as a remote kexec
  install source only.
- Legacy local layouts are not migrated.
- anix does not provide fleet lifecycle management or a native Windows binary.

## Next

[Architecture](architecture.md) explains `/etc/anix` and host evaluation.
[Secrets](secrets.md) covers key enrollment.
