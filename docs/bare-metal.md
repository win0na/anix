# Bare metal

Bare-metal installs use installer media or Windows coexistence staging. The
installer wizard, zero-touch, and CLI flows are scaffold; the boot-health path
and live wrapper below are wired. Remaining items are marked planned.

## Live and zero-touch media

- The `iso` package boots BIOS and UEFI and starts the live CLI on tty1 with a
  rescue shell on tty2. The installer wizard is scaffold. Remote SSH and
  Tailscale access require `ANIXCFG` (`anix-installer.toml` with SSH public keys
  and an ephemeral Tailscale auth key); no LAN-wide SSH is enabled by default.
- The live image mounts `ANIXCFG` read-only at `/run/anix/config` with `nosuid`,
  `nodev`, and `noexec`, then parses `anix-installer.toml` for SSH keys, the
  Tailscale auth key, and host tag while refusing private key material. The
  planned zero-touch pass also reads network settings, keeps secrets in RAM,
  and waits for a remote operator without changing disks; it is not ported.
- The live wrapper runs `anix install` with a bounded timeout, default 4 hours.
  On failure it starts `anix-install-fallback.service` only when
  `ANIX_INSTALL_FALLBACK=1`. The service refuses to act when
  `/run/anix/recovery-hold` exists; otherwise it arms Windows Boot Manager when
  present, wipes legacy `/iso/anix`, `/run/anix` staging files, and root
  authorized keys, and reboots. It is not automatic, and zero-touch/headless
  fallback policy is not ported.
- Netboot artifacts (`netboot-ipxe`, `netboot-kernel`, `netboot-initrd`) are
  built by the flake; the netboot CLI is scaffold. The planned flow embeds
  configuration in a separate mode-0600 secret initrd outside the store, not by
  URL. T2 hosts have no netboot dependency.

## Windows coexistence

- Windows mode requires the `recovery` feature and
  `anix.windows.enable = true`.
- `installer/windows/stage.ps1` runs as Administrator. It validates BitLocker
  state, suspends BitLocker for three reboots when needed, shrinks C: for a
  1 GB ESP and a 4 GB staging partition, writes `systemd-boot` and the payload,
  and arms a one-shot `BootNext` entry. It journals state under
  `C:\ProgramData\awin` with restricted ACLs.
- The staging helper refuses an existing journal until `-Reset`. Use
  `-Reset -ForceRollback` to remove NixOS boot entries and restore the Windows
  state. `-DryRun` prints the plan without writing disks.
- The planned installer shrinks NTFS offline for the default 300 GB LUKS
  container and creates a btrfs root with subvolumes `@`, `@home`, `@nix`,
  `@var`, and `@swap`, plus zram swap. Windows Boot Manager and the Windows ESP
  stay intact.
- Boot health waits five minutes for Tailscale and SSH. An unhealthy pending
  host returns to Windows. Create `/var/lib/anix/promote` and reboot to promote
  NixOS to first `BootOrder` and stop arming `BootNext`.
- The planned installer does not use `ANIXCFG` for Windows staged boot.
  `stage.ps1` handles rollback and resumes BitLocker protection.

## Disk and recovery

- The planned installer default storage is LUKS2 with btrfs and labels
  `anix-luks` and `ANIXESP`. `systemd-boot` keeps four configurations, boot
  counting tries three times, and kernel parameters set `panic=10` and
  `watchdog_thresh=30`.
- TPM2 PCR7 unlock is planned for LUKS storage. A separate passphrase keyslot is
  always enrolled. PCR7 with Secure Boot off has a tampering caveat.
- The planned installer prints the LUKS passphrase once, optionally exports it
  to a 0600 file, and never stores it in sops. Keep an offline copy.
- The optional `recovery` feature wires boot health and initrd networking. The
  planned initrd remote unlock uses Wi-Fi and Tailscale SSH on port 4597 with
  bounded retries and a passphrase fallback.
- The planned initrd credentials go to `/boot/efi/anix/recovery.conf` on
  `ANIXESP` with root-only permissions. TPM2 sealing is used when available. On
  T2 hosts without usable TPM2, treat this file as plaintext exposure.
- Initrd credential commands are scaffold; see [Secrets](secrets.md).

## T2 Macs

T2 installs never wipe macOS and have no whole-disk mode. Create free space in
Disk Utility; the planned installer creates a dedicated `ANIXESP` in that free
space. If Startup Manager cannot boot it, an explicit confirmed fallback adds
`EFI/anix` to the existing Apple ESP after a backup. See [T2 Mac](t2.md).

## Next

[Install](install.md) covers media and remote installs. [Troubleshooting](troubleshooting.md)
covers recovery failures.
