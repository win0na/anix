# Install

Installs anix on x86_64 Linux, NixOS-WSL, or a T2 Mac. The bootstrap entry
points exist; the install, media, netboot, and remote commands are still being
implemented in the Rust CLI, so treat those flows as planned.

## Requirements

- x86_64 Linux with UEFI boot, or Windows 11 with WSL2 and systemd for NixOS-WSL.
- A backup of existing disks and a working network connection.
- Root or administrative access for Nix installation and disk changes.
- For T2 Macs, complete the one-time macOS Recovery preparation in [T2 Mac](t2.md).

## Linux

Run the bootstrap from a live installer or an existing NixOS host:

```sh
bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/installer/bootstrap.sh")
```

The bootstrap installs Nix when missing and runs the flake CLI. Confirm the
target disk and keep a backup before any step that writes disks. The interactive
wizard is planned and will write a host configuration for the selected profile.

## NixOS-WSL

In PowerShell on Windows 11:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/installer/windows/bootstrap.ps1" | iex
```

Approve elevation. The bootstrap imports a pinned NixOS-WSL image under
`%LOCALAPPDATA%\anix` and runs anix inside it. It does not convert an existing
Ubuntu WSL distro. [Windows](windows.md) covers interop, firewall, Tailscale,
and troubleshooting.

## Existing NixOS

Conversion takes over an existing x86_64 NixOS host while preserving storage,
boot, and accounts. The `anix convert` command is scaffold in the current CLI.
[Conversion](conversion.md) describes the design and safeguards.

## Installer media

The flake exports installer media packages: `iso`, `t2-iso`, `t2-iso-no-firmware`,
`netboot-ipxe`, `netboot-kernel`, and `netboot-initrd`. CLI flows are scaffold.

- Generic hybrid BIOS and UEFI ISO with the live CLI and console. Remote SSH and
  Tailscale access need `ANIXCFG` SSH keys and a Tailscale auth key; there is no
  LAN-wide SSH by default.
- T2 ISO with the `t2` profile and bundled firmware, plus a no-firmware option.
- Netboot artifacts built by the flake; the netboot CLI is scaffold. The
  planned flow pairs a secret-free store initrd with a mode-0600 secret cpio.
- `ANIXCFG` FAT32 partition with `anix-installer.toml` (host tag, SSH public
  keys, ephemeral Tailscale auth key); live media parse it for SSH and Tailscale
  access and refuse private keys. Planned zero-touch adds network settings and
  waits for a remote operator; never put private keys on `ANIXCFG`.
- `anix installer media`, `anix installer config`, `anix netboot build`, and
  `anix netboot serve` are in the CLI scaffold; see [Bare metal](bare-metal.md).

## Remote installs

`anix install --remote`, `anix convert --remote`, and `anix reinstall --remote`
are planned controller operations. The controller SSHes to the target, runs
preflight checks, and kexecs into the installer with its public key and network
configuration staged in RAM. Destructive operations require typed confirmation
or `--yes`. T2 hosts have no netboot fallback; use media or in-OS conversion.

## Next

Run `anix doctor` after the first boot. [How it works](how-it-works.md) explains
the flake, host configuration, and installation mechanism.
