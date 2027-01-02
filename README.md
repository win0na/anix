# anix

anix is a NixOS-first flavor, standalone flake, and Rust CLI for x86_64 Linux
hosts. It supports optional NixOS-WSL on Windows and T2 Mac NixOS. The CLI
rewrite is in progress; [Reference](docs/reference.md) marks commands that are
still scaffold.

## Install

On x86_64 Linux, from a live installer or existing NixOS:

```sh
bash <(curl -fsSL "https://raw.githubusercontent.com/win0na/anix/main/installer/bootstrap.sh")
```

On Windows, run `installer/windows/bootstrap.ps1` in PowerShell. [Install](docs/install.md)
covers media, NixOS-WSL, conversion, and remote installs.

## First run

`anix status` prints host paths and configured profiles. `anix doctor` checks
Nix, systemd, Tailscale, and SSH. `anix profile add desktop` edits the managed
host file under `/etc/anix` and commits it.

## Command line

```sh
anix status       # show host status and profiles
anix doctor       # check host health and prerequisites
anix profile add desktop
anix switch       # rebuild and switch this host
anix boot         # set the next boot generation
anix rollback     # return to the previous generation
```

Run `anix --help` for all commands. Host-changing commands accept `--yes` and
`--dry-run`. `--json` prints machine-readable output where supported.

## Requirements

anix targets x86_64 Linux with UEFI boot. NixOS-WSL needs Windows 11 with WSL2
and systemd. T2 Macs need one-time macOS Recovery preparation; see [T2 Mac](docs/t2.md).
Punktfunk remote desktop runs through the `remote-desktop` profile over
Tailscale only; see [Desktop](docs/desktop.md).

## Docs

[Install](docs/install.md) · [How it works](docs/how-it-works.md) · [Desktop](docs/desktop.md) · [T2 Mac](docs/t2.md) · [Conversion](docs/conversion.md) · [Secrets](docs/secrets.md) · [Windows](docs/windows.md) · [Operate](docs/operate.md) · [Reference](docs/reference.md) · [Troubleshooting](docs/troubleshooting.md) · [Bare metal](docs/bare-metal.md) · [Rex](docs/rex.md) · [REA](docs/rea.md) · [Blood](docs/blood.md) · [Architecture](docs/architecture.md)

## License

MIT
