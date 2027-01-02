# WSL and Windows helpers

NixOS-WSL is the supported Windows host. The Linux CLI drives Windows helpers
through WSL interop; there is no native Windows anix.exe. The `anix windows`
subcommands are scaffold in the current CLI, while the PowerShell bootstrap and
staging helper exist in `installer/windows`.

## Install NixOS-WSL

On Windows 11 with WSL2 and virtualization enabled, run in PowerShell:

```powershell
irm "https://raw.githubusercontent.com/win0na/anix/main/installer/windows/bootstrap.ps1" | iex
```

The bootstrap imports a pinned NixOS-WSL image under `%LOCALAPPDATA%\anix` and
runs anix inside it. It does not convert Ubuntu WSL. `installer/windows/bootstrap.ps1`
also exposes actions for `Import`, `Firewall`, `KeepAlive`, `Tssh`, `Interop`,
and `Tailscale` that the planned CLI helpers call. Options include `-Distro`,
`-Destination`, `-User`, `-Flake`, `-NoTailscale`, and `-AuthKeyFile`. Start
an elevated terminal when a helper needs Windows admin rights.

WSL2 needs systemd. Add this to `/etc/wsl.conf` inside the distro when it is
missing:

```ini
[boot]
systemd=true
```

Run `wsl --shutdown` from Windows and start the distro again.

## Tailscale modes

- In-WSL is the default. Base Tailscale runs inside WSL. `nix/features/wsl.nix`
  disables WSL-generated resolv.conf and configures systemd-resolved DNS as
  `10.255.255.254` with fallbacks `1.1.1.1` and `8.8.8.8`. The planned
  `.wslconfig` editor preserves comments and stops for a `wsl --shutdown`
  checkpoint when network settings change.
- Windows-host mode uses `anix.tailscale.authMode = "windows-host"`. It disables
  in-WSL Tailscale and leaves the tailnet owned by the Windows node. WSL
  networking follows Windows firewall and forwarding rules instead of
  `tailscale0`.

## Interop and helpers

The planned `anix windows` commands cover `status`, `firewall`, `interop`,
`tsshd`, `tailscale`, `keepalive`, and `stage`. When Windows interop is on but
PowerShell cannot run, add this block to `%USERPROFILE%\.wslconfig`:

```ini
[interop]
enabled=true
appendWindowsPath=false
```

Then run `wsl --shutdown` and start the distro again. Elevated helpers need an
elevated Windows session. From an SSH session, run `gsudo cache on` on Windows
before rerunning.

## Windows coexistence

Windows staging for bare-metal installs uses `installer/windows/stage.ps1` or
the planned `anix windows stage` command. It requires the `recovery` feature and
`anix.windows.enable = true`. The helper validates and suspends BitLocker,
journals under `C:\ProgramData\awin`, shrinks C: for a dedicated 1 GB ESP and
4 GB staging partition, and arms a one-shot BootNext. See [Bare metal](bare-metal.md)
for the boot chain and rollback.

## Next

[Troubleshooting](troubleshooting.md) covers WSL2, systemd, interop, and
`.wslconfig` errors. [Bare metal](bare-metal.md) covers staging and recovery.
