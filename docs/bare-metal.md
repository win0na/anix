# Bare metal

Bare metal installs anix without WSL. It builds generic and sealed installers; first target `apc`.

## Scope

`anix` names the bare-metal host; `awsl` the optional NixOS-WSL host. WSL hosts keep existing modules, commands, and tests.

The target has a 2 TB NVMe disk with Windows 11, MSI MPG B850I EDGE TI WIFI, Ryzen 7 9800X3D, and Radeon RX 9070 XT. Secure Boot stays off. It connects to `CiaoBella` Wi-Fi through `ath12k` and `wpa_supplicant`.

## Installer modes

- The generic image carries no secrets. It boots to a root shell for a manual install.
- The sealed image is built per host from `local/secrets` (Wi-Fi PSK, Tailscale auth key, SSH authorized keys). The installer generates the LUKS recovery passphrase, writes `/run/anix/recovery.txt` on tmpfs, and stores it in sops as `luks-recovery-passphrase`. If sops fails, it writes the passphrase to `/root/anix-luks-recovery.txt` on encrypted root and reboots after five minutes; if that write fails, it waits for `touch /run/anix/recovery-saved`. It retries Wi-Fi and Tailscale enrollment.

Both modes keep Windows ESP and existing partitions. The 4 GB staging partition holds installer and host config; the 1 GB ESP holds bootloader, kernel, and initrd. The passphrase never lands on staging; the installer wipes staging secrets and stale staging recovery on exit, including failure.

## Disk and boot

The conversion frees 305 GB from C: in three partitions:

- a 1 GB ESP for NixOS;
- a 4 GB staging partition for the installer image;
- a 300 GB LUKS container with btrfs subvolumes for `/`, `/home`, `/nix`, `/var`, and a swapfile.

Windows shrinks C: 5 GB for ESP/staging; installer shrinks NTFS offline 300 GB for LUKS. Before shrink, `install.sh` evaluates target and fetches flake inputs, leaving Windows untouched. `cache.yml` caches CLI only, not the sealed host closure; `nixos-install` may build uncached packages via disk `build-dir` and `anix.cachix.org`; failure needs `-Reset`.

zram supplies extra swap. `systemd-boot` loads kernel and initrd from new ESP. TPM2 PCR7 unlocks LUKS without measuring kernel or initrd; Secure Boot off makes it tamperable. If unsealing fails, initrd brings up Wi-Fi, Tailscale, and SSH recovery passphrase, stored in sops and offline copy. Initrd secrets sit in unencrypted ESP and world-readable Nix store.

## Network, user, and services

The host keeps the `winona` user, home-manager, rex, sops, and anix services. SSH reuses WSL host keys and authorized_keys on port 4597. Tailscale registers `anix` from sops auth key; initrd and installer use ephemeral `anix-initrd` and `anix-installer` nodes. Old WSL node leaves the tailnet.

BootOrder keeps Windows first while testing. A one-shot `BootNext` entry boots installer then NixOS; pending healthy boots re-arm it. Before promotion, failure of the five-minute Tailscale/SSH health check returns to Windows; promoted hosts stay on NixOS. A failed or four-hour live installer returns to Windows; initrd fallback reboots once without a Windows entry; `stage.ps1` suspends BitLocker for three reboots before shrinking C: and resumes on rollback. To promote, run `sudo mkdir -p /var/lib/anix && sudo touch /var/lib/anix/promote` and reboot; the next healthy boot promotes NixOS and stops arming `BootNext`. Windows stage script restricts `C:\ProgramData\awin` ACLs, journals there, validates bundle files, verifies the staged copy, deletes source `esp` and `payload`, removes staged partitions and installer `anix-luks` root on failure, and refuses existing journals until `-Reset`; use `-Reset -ForceRollback` for NixOS boot entries.

## Streaming

Phase A uses stock Sunshine from nixpkgs with Hyprland on headless output. greetd logs in as `winona` at boot. Sunshine captures `HEADLESS-0` and exposes 2420x1668 and 3840x2160 at 60 Hz in SDR. VoidLink Extreme connects over Moonlight.

Phase B adds HDR after SDR path passes remote verification. It compares stock Sunshine, KMS capture, and Foundation-Sunshine fork, then picks what works on RDNA4.

## Tools
`installer/stage.sh --out DIR` builds sealed bundle for host. Run `installer/windows/stage.ps1 -BundleRoot DIR` as Administrator or SYSTEM to stage Windows and arm installation.

## Conversion sequence

1. Build the bare-metal host config and installer support.
2. Archive `~/src`, `/tmp/opencode`, opencode sessions, and c-41 worktrees without caches; confirm size and send it to `apad` via Tailscale Taildrop.
3. Stage sealed image and run `installer/windows/stage.ps1` as Administrator. It stops WSL, disables hibernation, shrinks C: 5 GB, creates ESP and staging, writes image, arms `BootNext`, and reboots.
4. Monitor the installer over SSH and Tailscale. It shrinks NTFS offline 300 GB, creates LUKS root, writes NixOS, enrolls TPM2, confirms passphrase copy, and reboots.
5. Verify boot, LUKS unlock, Wi-Fi, SSH, Tailscale, Sunshine, VoidLink, and the five-minute fallback.
6. Create `/var/lib/anix/promote` and reboot to promote NixOS, remove WSL Tailscale node, and keep Windows until later.

Run the stage script only after explicit confirmation; it restarts Windows.

## Repo gates

See [Install](install.md) for WSL installs and [How it works](how-it-works.md) for host configuration.

Work lands on a feature branch with signed commits. `./scripts/check.sh` runs before push and covers host evals, tests, docs budgets, Vale, and e2e parsing.
