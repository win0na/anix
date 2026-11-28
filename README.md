# anix

anix provisions two machines from one Nix flake: a NixOS-WSL host for editing
and agents, and a macOS build machine. Both share one Home Manager
configuration, one project tree over NFS, and one sops secrets file.

## Hosts

| Host | Platform | Role | Rebuild |
| --- | --- | --- | --- |
| `anix` | NixOS-WSL, x86_64-linux | Editor, agents, NFS server | `scripts/rebuild` |
| `amac` | macOS 26, Apple silicon or Intel | Darwin and iOS builds, NFS client | `scripts/rebuild amac` |

## Requirements

- Windows 11 with WSL 2.4.4 or later.
- macOS 26 on Apple silicon or Intel, with Remote Login enabled.
- Tailscale signed in on Windows and macOS, with MagicDNS.
- An Apple ID for Xcode and iOS builds.

nixpkgs 26.05 is the last release that builds `x86_64-darwin`. An Intel Mac
stops receiving Nix security updates on 2026-12-31.

## Install

Fork this repository, then run this in an elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/<GITHUB_USER>/anix/main/scripts/bootstrap-windows.ps1 -OutFile "$env:TEMP\anix-bootstrap.ps1"
powershell -ExecutionPolicy Bypass -File "$env:TEMP\anix-bootstrap.ps1"
```

The helper asks for your fork URL, both usernames, the Mac host, and the
project directory. It installs WSL and NixOS-WSL, writes `users.nix`, runs the
first switch, and prepares the Mac over SSH.

From an existing Ubuntu WSL distribution, run the installer inside WSL:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/<GITHUB_USER>/anix/main/scripts/install)
```

[Install](docs/install.md) covers both paths, the Mac phase, and the prompts
you approve.

## Docs

- [Install](docs/install.md): set up both machines.
- [Operate](docs/operate.md): rebuild, projects, builds, secrets, screen sharing.
- [Reference](docs/reference.md): names, flags, paths, ports, limits.
- [Editor](docs/editor.md): Herdr, Rootshel, ttt, OpenCode.
- [Troubleshooting](docs/troubleshooting.md): what to do when a step stops.

## License

MIT
