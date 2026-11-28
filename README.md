# anix

One Nix flake for a NixOS-WSL host and a macOS build machine.

## Install

Fork this repository, then run in an elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/<GITHUB_USER>/anix/main/scripts/bootstrap-windows.ps1 -OutFile "$env:TEMP\anix-bootstrap.ps1"
powershell -ExecutionPolicy Bypass -File "$env:TEMP\anix-bootstrap.ps1"
```

The helper asks for the fork URL, both usernames, the Mac host, and the project
directory. It installs WSL and NixOS-WSL, writes `users.nix`, runs the first
switch, and prepares the Mac over SSH.

From Ubuntu WSL:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/<GITHUB_USER>/anix/main/scripts/install)
```

[Install](docs/install.md) covers both paths and the Mac phase.

## Hosts

| Host | Platform | Role | Rebuild |
| --- | --- | --- | --- |
| `anix` | NixOS-WSL, x86_64-linux | Editor, agents, NFS server | `scripts/rebuild` |
| `amac` | macOS 26, Apple silicon or Intel | Darwin and iOS builds, NFS client | `scripts/rebuild amac` |

## Use

```sh
scripts/rebuild        # current host
scripts/rebuild amac   # from anix
scripts/smoke anix
scripts/smoke amac
```

[Operate](docs/operate.md) covers projects, builds, secrets, and the tunnel.

## Requirements

- Windows 11 with WSL 2.4.4 or later.
- macOS 26 on Apple silicon or Intel, with Remote Login enabled.
- Tailscale signed in on Windows and macOS, with MagicDNS.
- An Apple ID for Xcode and iOS builds.

nixpkgs 26.05 is the last release that builds `x86_64-darwin`; Intel security
updates stop on 2026-12-31.

## Docs

[Install](docs/install.md) · [Operate](docs/operate.md) ·
[Reference](docs/reference.md) · [Editor](docs/editor.md) ·
[Troubleshooting](docs/troubleshooting.md)

## License

MIT
