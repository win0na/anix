# Bare metal

Bare metal installs anix on a physical machine without WSL. The method builds a generic installer for any user and a sealed installer for remote conversions. The first conversion target is `apc`.

## Scope

`anix` names the bare-metal host. `awsl` names the optional NixOS-WSL host. WSL hosts keep their existing modules, commands, and tests.

The first target has a 2 TB NVMe disk with Windows 11, an MSI MPG B850I EDGE TI WIFI board, a Ryzen 7 9800X3D, and a Radeon RX 9070 XT. Secure Boot stays off. The machine connects to `CiaoBella` Wi-Fi through `ath12k` and `wpa_supplicant`.

## Installer modes

Bare metal builds two image modes from a host configuration.

- The generic image carries no secrets. It asks for network and SSH details at boot.
- The sealed image is built per host from that user's `local/secrets`. It embeds the Wi-Fi PSK, Tailscale auth key, and SSH authorized keys. The installer generates the LUKS recovery passphrase, reports it over installer SSH, and leaves the copy in sops and offline storage.

Both modes write only selected free partitions and leave Windows partitions and ESP unchanged. A 4 GB staging partition holds the installer squashfs and host config, the 1 GB ESP holds bootloader, kernel, and initrd. The sealed image holds bootstrap secrets until verification, and cleanup deletes the staging copy.

## Disk and boot

The conversion frees about 305 GB from C: in three partitions:

- a 1 GB ESP for NixOS;
- a 4 GB staging partition for the installer image;
- a 300 GB LUKS container with btrfs subvolumes for `/`, `/home`, `/nix`, `/var`, and a swapfile.

Windows shrinks C: 5 GB for ESP and staging; the installer shrinks NTFS offline 300 GB for LUKS.

zram supplies extra swap. `systemd-boot` loads the kernel and initrd from the new ESP. TPM2 PCR7 unlocks LUKS at boot. If unsealing fails, the initrd brings up Wi-Fi, Tailscale, and SSH so an operator can enter the recovery passphrase. The recovery passphrase lives in sops and an offline copy.

## Network, user, and services

The host keeps the `winona` user, home-manager, rex, sops, and the existing anix services. SSH reuses the WSL host keys and authorized_keys on port 4597. Tailscale registers a new node named `anix` from the sops auth key. The old WSL node leaves the tailnet at cutover.

The boot sequence keeps Windows in firmware BootOrder while the host is tested. A one-shot `BootNext` entry boots the installer and then NixOS. After a healthy boot, NixOS re-arms `BootNext` for the next boot. A health check waits five minutes for Tailscale and SSH. On failure, the machine reboots to Windows. After verification, NixOS becomes the default and Windows stays a manual fallback. The Windows task journals phases under `C:\ProgramData\awin\`, aborts validation failures before partitioning, and disarms itself before reboot.

## Streaming

Phase A uses stock Sunshine from nixpkgs with Hyprland on a headless output. greetd logs in as `winona` at boot. Sunshine captures `HEADLESS-0` and exposes 2420x1668 at 60 Hz and 3840x2160 at 60 Hz in SDR. VoidLink Extreme connects over the Moonlight protocol.

Phase B adds HDR after the SDR path passes remote verification. It compares stock Sunshine with KMS capture and the Foundation-Sunshine Linux fork, then picks the path that passes on RDNA4.

## Tools
`installer/stage.sh --out DIR` builds the sealed bundle for a host. Run `installer/windows/stage.ps1 -BundleRoot DIR` as SYSTEM to stage Windows and arm installation.

## Conversion sequence

1. Build the bare-metal host config and the bare-metal installer support.
2. Archive `~/src`, `/tmp/opencode`, opencode session storage, and c-41 worktrees without caches. Confirm the archive size and send it to `apad` over Tailscale Taildrop when the device is online.
3. Stage the sealed image and a Windows SYSTEM task. The task stops WSL, disables hibernation, shrinks C: 5 GB, creates the ESP and staging, writes the image, arms `BootNext`, and reboots.
4. Monitor the installer over SSH and Tailscale. It shrinks NTFS offline 300 GB, creates LUKS root, writes NixOS, enrolls TPM2, and reboots.
5. Verify boot, LUKS unlock, Wi-Fi, SSH, Tailscale, Sunshine, VoidLink, and the five-minute fallback.
6. Promote NixOS to the default boot entry, remove the old WSL Tailscale node, and keep Windows until a later removal step.

The Windows task runs only after explicit user confirmation. It never restarts Windows outside that confirmed conversion step.

## Repo gates

See [Install](install.md) for WSL installs and [How it works](how-it-works.md) for host configuration.

The work lands on a feature branch with focused signed commits. The full `./scripts/check.sh` gate passes before push. It covers `anix`, `awsl`, `amac`, and `amac-intel`, the CLI tests, docs budgets, Vale, and e2e parsing.
