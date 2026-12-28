# Bare metal

Bare metal installs anix on a physical machine without WSL. The method builds a generic installer for any user and a sealed installer for remote conversions. The first conversion target is `apc`.

## Scope

`anix` names the bare-metal host. `awsl` names the optional NixOS-WSL host. WSL hosts keep their existing modules, commands, and tests.

The first target has a 2 TB NVMe disk with Windows 11, an MSI MPG B850I EDGE TI WIFI board, a Ryzen 7 9800X3D, and a Radeon RX 9070 XT. Secure Boot stays off. The machine connects to `CiaoBella` Wi-Fi through `ath12k` and `wpa_supplicant`.

## Installer modes

Bare metal builds two image modes from a host configuration.

- The generic image carries no secrets. It boots to a root shell for a manual install.
- The sealed image is built per host from `local/secrets`. It embeds the Wi-Fi PSK, Tailscale auth key, and SSH authorized keys. The installer generates the LUKS recovery passphrase, writes it to `/run/anix/recovery.txt` for root SSH, stores it in sops as `luks-recovery-passphrase`, and waits five minutes for `touch /run/anix/recovery-saved` before wiping it.

Both modes keep the Windows ESP and existing partitions. The 4 GB staging partition holds the installer squashfs and host config; the 1 GB ESP holds the bootloader, kernel, and initrd. Before reboot it wipes staging secrets and, after confirmation, the recovery file; without confirmation `recovery.txt` stays on staging.

## Disk and boot

The conversion frees about 305 GB from C: in three partitions:

- a 1 GB ESP for NixOS;
- a 4 GB staging partition for the installer image;
- a 300 GB LUKS container with btrfs subvolumes for `/`, `/home`, `/nix`, `/var`, and a swapfile.

Windows shrinks C: 5 GB for ESP and staging; the installer shrinks NTFS offline 300 GB for LUKS.

zram supplies extra swap. `systemd-boot` loads the kernel and initrd from the new ESP. TPM2 PCR7 unlocks LUKS at boot. If unsealing fails, the initrd brings up Wi-Fi, Tailscale, and SSH so an operator enters the recovery passphrase. The recovery passphrase lives in sops and an offline copy.

## Network, user, and services

The host keeps the `winona` user, home-manager, rex, sops, and the existing anix services. SSH reuses the WSL host keys and authorized_keys on port 4597. Tailscale registers a new node named `anix` from the sops auth key. The old WSL node leaves the tailnet at cutover.

The boot sequence keeps Windows first in firmware BootOrder while testing. A one-shot `BootNext` entry boots the installer and then NixOS. While promotion is pending, a healthy boot re-arms `BootNext`. A health check waits five minutes for Tailscale and SSH. On failure, the machine reboots to Windows. To promote, run `sudo mkdir -p /var/lib/anix && sudo touch /var/lib/anix/promote` and reboot; the next healthy boot moves NixOS first in BootOrder and stops arming `BootNext`. The Windows stage script journals under `C:\ProgramData\awin\`, validates all bundle files before partitioning, verifies the staged copy then deletes the source bundle payload under `C:\ProgramData\awin\bundle\payload`, rolls back partitions and C: resize on failure, and refuses a rerun until `-Reset`.

## Streaming

Phase A uses stock Sunshine from nixpkgs with Hyprland on a headless output. greetd logs in as `winona` at boot. Sunshine captures `HEADLESS-0` and exposes 2420x1668 and 3840x2160 at 60 Hz in SDR. VoidLink Extreme connects over the Moonlight protocol.

Phase B adds HDR after the SDR path passes remote verification. It compares stock Sunshine, KMS capture, and the Foundation-Sunshine Linux fork, then picks what passes on RDNA4.

## Tools
`installer/stage.sh --out DIR` builds the sealed bundle for a host. Run `installer/windows/stage.ps1 -BundleRoot DIR` as Administrator or SYSTEM to stage Windows and arm installation.

## Conversion sequence

1. Build the bare-metal host config and the bare-metal installer support.
2. Archive `~/src`, `/tmp/opencode`, opencode session storage, and c-41 worktrees without caches. Confirm the archive size and send it to `apad` over Tailscale Taildrop.
3. Stage the sealed image and run `installer/windows/stage.ps1` as Administrator. It stops WSL, disables hibernation, shrinks C: 5 GB, creates the ESP and staging, writes the image, arms `BootNext`, and reboots.
4. Monitor the installer over SSH and Tailscale. It shrinks NTFS offline 300 GB, creates LUKS root, writes NixOS, enrolls TPM2, and reboots.
5. Verify boot, LUKS unlock, Wi-Fi, SSH, Tailscale, Sunshine, VoidLink, and the five-minute fallback.
6. Create `/var/lib/anix/promote` and reboot to promote NixOS to the default boot entry, remove the old WSL Tailscale node, and keep Windows until later.

The Windows stage script runs only after explicit user confirmation and restarts Windows when it finishes.

## Repo gates

See [Install](install.md) for WSL installs and [How it works](how-it-works.md) for host configuration.

The work lands on a feature branch with focused signed commits. The full `./scripts/check.sh` gate passes before push. It covers `anix`, `awsl`, `amac`, `amac-intel`, CLI tests, docs budgets, Vale, and e2e parsing.
