# How it works

This page explains the flake, host configuration, profiles, installer, and
recovery mechanisms behind the task pages. [Reference](reference.md) carries
flags, paths, and exit codes. The Rust CLI and installer are being rewritten,
so some mechanisms below describe the planned contract.

## Host configuration and flake

Each machine keeps its configuration in `/etc/anix`, a root-owned git
repository. `/etc/nixos` links to `/etc/anix`, and `/var/lib/anix` holds
runtime state and secret keys. The repository contains `flake.nix`,
`flake.lock`, `hosts/<host>.nix`, sops configuration, and encrypted secrets.

A host flake has one input, `anix`, and calls `anix.lib.mkHostFlake` with a host
name and modules. The builder validates the platform modules, then exports
`nixosConfigurations.<host>` and a lightweight
`anixConfigurations.<host>.json` snapshot. The CLI reads that JSON snapshot
with `nix eval` instead of parsing Nix text. It calls `nixos-rebuild` against
`/etc/anix#<host>` for switch, boot, test, and rollback.

Profile and feature changes use the managed host file. The CLI renders
`hosts/<host>.nix` from typed options, validates the Nix syntax, prints a diff,
and commits the file with the repository's git identity. `--dry-run` prints the
diff without writing, and a failed commit aborts the operation. The hostname
resolution prefers `ANIX_HOST` and otherwise uses the system hostname. The
configuration root prefers `ANIX_CONFIG_DIR` and otherwise uses `/etc/anix`.

## Profiles and features

Profiles are bundles in `nix/options.nix`. `base` is required everywhere.
`desktop` and `remote-desktop` share one Hyprland aspect. `dev` enables
home-manager, Rex, OpenCode, REA, and the development packages. `t2` adds T2
hardware support.

Features are separate booleans. `gaming` requires `desktop`, and Windows
coexistence requires `recovery`. Nix assertions fail evaluation with an
actionable message for invalid combinations. The CLI applies the same rules
before it writes a host file.

The `base` module wires current boot and host defaults. It sets systemd-boot
for UEFI with a configuration limit of four, boot counting with three tries, and
kernel parameters `panic=10` and `watchdog_thresh=30`.
Nix settings add the anix cachix substituter, trusted users, automatic store
optimisation, disk-backed build and temp directories, and hourly garbage
collection older than three days. The module enables NetworkManager, key-only
SSH without root login, zram, microcode updates, graphics drivers, and an
always-on Tailscale node. The firewall opens TCP 22 only on `tailscale0`; SSH is
not exposed to the LAN by default.

The storage defaults are installer work. The design uses LUKS2 with btrfs and
the labels `anix-luks` and `ANIXESP`, with subvolumes `@`, `@home`, `@nix`,
`@var`, and `@swap`. A separate passphrase keyslot is always enrolled when TPM2
unlock is used, because PCR7 without Secure Boot has a tampering caveat. The
installation wizard offers ext4, unencrypted storage, and GRUB or BIOS where
supported.

## Secrets and recovery

The sops-nix module sets the host age key path to
`/var/lib/anix/secrets/age.key`. Encrypted secrets and recipient rules live in
`/etc/anix/secrets/secrets.yaml` and `/etc/anix/.sops.yaml`. The CLI creates and
rotates the store and manages recipients without exposing secrets in argv, logs,
or JSON. It edits `.sops.yaml` structurally, refuses unsupported forms, restores
it if `sops` fails, and sets `SOPS_AGE_KEY_FILE` to the host key for `sops`. The
planned optional-secret mechanism records missing secrets in metadata without
Nix decryption.

The recovery key is a separate secret stored at
`/var/lib/anix/secrets/recovery.key`. `anix secrets recovery` generates it,
prints it once, and can export a 0600 copy. Keep an offline copy. Registering it
as a sops recipient is planned. The LUKS passphrase is independent of sops and
is printed or exported once during installation.

The optional `recovery` feature owns boot health and initrd recovery. The
initrd design starts Wi-Fi and Tailscale SSH on port 4597 by default with
bounded retries. It uses an ephemeral initrd SSH host key, a separate
short-lived Tailscale auth key, and the Wi-Fi PSK from feature secrets. The
credentials go to `/boot/efi/anix/recovery.conf` on `ANIXESP` with root-only
permissions. TPM2 sealing is used when available; T2 hosts without usable TPM2
treat that file as plaintext exposure. The current module wires initrd
networking and the Windows boot-health service. Remote unlock and credential
provisioning are still landing.

## Installation and media

`installer/bootstrap.sh` is the minimal Linux entry point. It installs Nix when
missing and runs the flake CLI. `installer/windows/bootstrap.ps1` imports a
pinned NixOS-WSL image under `%LOCALAPPDATA%\anix` and runs anix inside WSL. It
does not convert Ubuntu WSL.

The flake exports installer media packages: the generic hybrid BIOS and UEFI
`iso`, the `t2-iso` and `t2-iso-no-firmware` images, and the `netboot-ipxe`,
`netboot-kernel`, and `netboot-initrd` artifacts. The live image starts the CLI
on tty1 and a rescue shell on tty2; the installer wizard is scaffold. Remote
SSH and Tailscale access require `ANIXCFG` with SSH public keys and an ephemeral
Tailscale auth key; no LAN-wide SSH is on by default.

Live media mount FAT32 `ANIXCFG` read-only and read `anix-installer.toml` for
SSH keys, the Tailscale auth key, and host tag, refusing private key material.
The planned zero-touch pass adds network settings, keeps secrets in RAM, and
waits for a remote operator without disk changes; it is not ported.

The netboot design builds a secret-free kernel and initrd from the Nix store and
writes a separate mode-0600 secret initrd outside the store with embedded
config, not a URL. Remote install, convert, and reinstall design kexec into the
installer with the controller key and network config in RAM; destructive steps
require typed confirmation. Those CLI commands are scaffold.

Windows coexistence uses `installer/windows/stage.ps1`. The helper validates
BitLocker, suspends protection for three reboots when needed, shrinks C: for a
1 GB ESP and 4 GB staging partition, and arms a one-shot `BootNext` entry. It
journals state under `C:\ProgramData\awin` with restricted ACLs. The planned
installer shrinks NTFS offline for the default 300 GB LUKS container. Boot
health waits five minutes for Tailscale and SSH. An unhealthy pending host
returns to Windows; creating `/var/lib/anix/promote` and rebooting promotes
NixOS to first `BootOrder` and stops arming `BootNext`. Installer and netboot
CLI commands are scaffold.

## Desktop and remote desktop

The `desktop` aspect enables Hyprland with UWSM, the Hyprland and GTK desktop
portals, PipeWire, and greetd. A desktop-only host prompts at greetd unless
`anix.desktop.autologin` is true. A remote-desktop host autologins unless that
option is false.

The `remote-desktop` profile enables Punktfunk host, web, and scripting with
GameStream off and `gamescopeHdr = true`. Punktfunk sets `openFirewall = false`.
The firewall allows TCP 47990 (host management API), 47992 (web console,
HTTPS), and 47993 (plugin origin), plus UDP 9777, 9778, and 5353 only on
`tailscale0`, so remote desktop traffic stays on the tailnet. The `gaming`
feature currently enables Steam, GameMode, and Heronite. The wider gaming stack
is planned.

## T2 Macs

The `t2` profile imports `nixos-hardware` Apple T2 support, selects the latest
kernel channel, enables the Touch Bar, and adds the T2 initrd keyboard and
trackpad modules. It enables the iGPU by default. Firmware support is enabled
with the unfree Apple firmware package; `t2-iso` enables it and
`t2-iso-no-firmware` disables it.

T2 installs never wipe macOS. The one-time preparation happens in macOS
Recovery: set Startup Security and create free space in Disk Utility. The
planned installer creates a dedicated `ANIXESP` in that free space and leaves
the Apple ESP intact. If Startup Manager cannot boot the dedicated ESP, an explicit
confirmed fallback uses the Apple ESP after a backup. T2 hosts have no netboot
dependency. On AC power the lid stays awake; on battery the host suspends on lid
close unless `anix.t2.stayAwakeOnBattery` is true.

## NixOS-WSL

The `wsl` module enables NixOS-WSL, sets the default user, and disables
NetworkManager. In the default in-WSL Tailscale mode, it disables WSL-generated
resolv.conf and configures systemd-resolved with DNS `10.255.255.254` and
fallbacks `1.1.1.1` and `8.8.8.8`. The firewall accepts the WSL localhost relay
source on `127.0.0.1`. The `windows-host` Tailscale mode disables in-WSL
Tailscale and leaves the tailnet to Windows. The planned `.wslconfig` editor
preserves comments and stops for a `wsl --shutdown` checkpoint. The
`anix windows` helpers are still scaffold and call PowerShell through WSL
interop.

## Current CLI dispatch

The Rust CLI implements `status`, `doctor`, `profile`, `feature`, `secrets`,
`desktop`, `hardware detect`, `switch`, `boot`, `test`, `rollback`, `update`, and
`completions`. Mutations write the managed host file and commit it. Lifecycle
commands call `nixos-rebuild`, and `update` runs `nix flake update` before
switching unless `--no-switch` is set. The remaining commands (`install`,
`convert`, `reinstall`, `secrets initrd`, `netboot`, `installer`, and `windows`)
return exit 2 with a scaffold message until their implementation lands.
