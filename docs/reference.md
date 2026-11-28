# Reference

Names, inputs, flags, paths, and limits. Commands in this page run from the
repository checkout unless a row says otherwise.

## Names and defaults

| Name | Meaning | Default |
| --- | --- | --- |
| `<ANIX_USER>` | Linux login on anix | `$USER` at install, then `users.nix` |
| `<MAC_USER>` | macOS short name | `amac` with `--yes`, asked otherwise |
| `<PROJECT_DIR>` | project root shared over NFS | `src` |
| `<MAC_HOST>` | Mac Tailscale or MagicDNS name | `amac` |
| `<REPO_URL>` | clone URL of your fork | `ANIX_REPO_URL` or asked |

`anix` and `amac` are the configured hostnames in `hosts/`. `--mac-host` and
`-MacHost` change only the SSH and Tailscale target; they do not rename the
host or add an entry to `users.nix`.

## Hosts

| Host | Output | Platform | Channel |
| --- | --- | --- | --- |
| `anix` | `nixosConfigurations.anix` | x86_64-linux | `nixos-unstable` |
| `amac` | `darwinConfigurations.amac` | aarch64-darwin | `nixpkgs` 26.05 |
| `amac` (Intel) | `darwinConfigurations.amac-intel` | x86_64-darwin | `nixpkgs` 26.05 |

`scripts/rebuild amac` selects the attribute that matches the Mac's
architecture.

## Flake inputs

| Input | Follows | Used for |
| --- | --- | --- |
| `nixpkgs` | `nixos-unstable` | anix and Home Manager |
| `nixpkgs-2605` | `nixos-26.05` | amac |
| `nixos-wsl` | `main` | the WSL host module |
| `nix-darwin` | `nix-darwin-26.05` | the Mac host module |
| `home-manager` | `master` | anix user environment |
| `home-manager-2605` | `release-26.05` | Mac user environment |
| `sops-nix` | `nixpkgs` | anix secrets |
| `sops-nix-2605` | `nixpkgs-2605` | Mac secrets |
| `nix-homebrew` | locked in `flake.lock` | Homebrew on the Mac |
| `herdr-src` | `rootshell-v0.1.10` | Herdr, sidebar, and plugins |
| `rust-overlay` | `nixpkgs` | Rust tools |

## Scripts

| Script | Purpose |
| --- | --- |
| `scripts/install` | Front door: install Nix, clone the fork, start the host install. |
| `scripts/provision` | Install NixOS-WSL beside Ubuntu, transfer keys and projects. |
| `scripts/bootstrap` | First run on one host: keys, secrets, switch. |
| `scripts/bootstrap-mac-remote` | Prepare the Mac over SSH and start its first switch. |
| `scripts/bootstrap-windows.ps1` | Set up WSL and NixOS-WSL from PowerShell. |
| `scripts/rebuild` | Switch one host configuration. |
| `scripts/smoke` | Read-only checks on a live host. |
| `scripts/ios` | Build and install an iOS app through the Mac. |
| `scripts/mac-screen-sharing` | Check, enable, or disable Screen Sharing. |
| `scripts/mount-src` | Mount the NFS export on the Mac. |
| `scripts/migrate-projects.sh` | Move home projects into the project root. |
| `scripts/check.sh` | Validate the repository without installing. |
| `scripts/apw` | Apple Passwords adapter. |
| `scripts/install-apw` | Build and install apw on Linux. |
| `scripts/herdr-action` | Run a Herdr action from a Rootshel profile. |
| `scripts/herdr-ide` | Build the IDE pane layout in Herdr. |
| `scripts/ttt-handoff` | Open a file on the Mac at the current line. |
| `scripts/install-hooks` | Point git at `.githooks`. |

## Flags

`scripts/install`:

| Flag | Effect |
| --- | --- |
| `--ensure-nix` | Install Nix when missing, then exit. |
| `--anix-user NAME` | Set `<ANIX_USER>`. |
| `--mac-user NAME` | Set `<MAC_USER>`. |
| `--mac-host HOST` | Set `<MAC_HOST>`. |
| `--yes` | Accept defaults. Never unregisters Ubuntu. |
| `--dry-run` | Print the plan without changing anything. |
| `--no-pull` | Do not pull an existing checkout. |

`scripts/provision`:

| Flag | Effect |
| --- | --- |
| `--distro NAME` | New WSL distribution name. Default `NixOS`. |
| `--anix-user`, `--mac-user` | Write both logins to `users.nix`. |
| `--projects-dir DIR` | Set `<PROJECT_DIR>`. |
| `--mac-host HOST` | Set `<MAC_HOST>`. |
| `--dir PATH` | Transfer another directory. Repeatable. |
| `--backup PATH` | Windows path for the Ubuntu export. |
| `--image-url`, `--image-sha` | Override the pinned NixOS-WSL image. |
| `--no-transfer` | Skip the project checklist. Keys and the checkout still move. |
| `--no-mac` | Stop after the anix bootstrap. |
| `--no-finalize` | Do not offer to unregister Ubuntu. |
| `--skip-backup` | Skip the Ubuntu export. |
| `--dry-run` | Print the plan without changing the host. |
| `--yes` | Accept defaults. Never unregisters Ubuntu. |

`scripts/bootstrap`:

| Flag | Effect |
| --- | --- |
| `--host anix\|amac` | Select the host. Default detects the OS. |
| `--yes` | Accept prompts and defaults. |
| `--dry-run` | Print actions only. |
| `--no-switch` | Configure keys and secrets, skip the switch. |
| `--prepare` | Create the personal key, builder key, and secrets. |
| `--no-install` | Never install Nix. |
| `--force-ssh` | Allow the first Mac switch over SSH. |
| `--repo URL` | Set the clone URL used in messages. |

`scripts/bootstrap-mac-remote`:

| Flag | Effect |
| --- | --- |
| `--mac-host HOST` | Set `<MAC_HOST>`. |
| `--mac-user`, `--anix-user` | Override the values from `users.nix`. |
| `--disable-filevault` | Opt in to decryption. Interactive runs still ask. |
| `--yes` | Accept prompts. Never disables FileVault or removes anything. |
| `--dry-run` | Print actions only. |
| `--no-first-switch` | Stop before the first `darwin-rebuild`. |

`scripts/ios` takes `<PROJECT> <SCHEME> [DEVICE_UDID]`, plus `--build-only`
and `--configuration NAME` (default `Release`).

`scripts/apw` takes `available`, `secret exists|get|set|delete|verify`,
`backup check [NAME]`, `version`, and `--self-test`. Exit codes are 0 success,
1 mismatch, 2 usage, 3 absent, 5 unavailable.

`scripts/install-apw` takes `--path DIR` and `--force`.

`scripts/mac-screen-sharing` takes `--host`, `--user`, `--key`, `--check`
(default), `--enable`, `--disable`, and `--yes`.

`scripts/migrate-projects.sh` takes `--dry-run` and optional names.
`scripts/rebuild` and `scripts/smoke` take an optional `anix` or `amac`.

## Environment

| Variable | Set by | Effect |
| --- | --- | --- |
| `ANIX_PROJECTS_DIR` | Home Manager | Project root. |
| `ANIX_SRC_ROOT` | Home Manager | Absolute project root; the Mac mount. |
| `ANIX_MAC_USER`, `ANIX_MAC_HOME` | Home Manager on anix | Mac login and home for handoff. |
| `ANIX_NFS_HOST` | launchd | NFS server. Default `anix`. |
| `ANIX_MOUNT_POINT` | launchd | Override the mount path. |
| `ANIX_REPO_URL` | caller | Default clone URL for the installers. |
| `ANIX_APW_SECRET` | caller | Default apw backup name. |
| `APW_MODE` | caller | `auto`, `off`, or `required`. |
| `APW_BIN` | caller | Use a specific apw binary. |
| `MAC_HOST`, `MAC_USER` | caller | Defaults for `mac-screen-sharing`. |
| `HERDR_BIN_PATH` | caller | Herdr binary for the action scripts. |
| `HERDR_PANE_ID`, `HERDR_SESSION` | Herdr | Pane and session targets. |
| `SOPS_AGE_KEY_FILE` | Home Manager | Personal age key path. |

## Paths

| Path | Content |
| --- | --- |
| `~/.config/anix` | checkout on anix and the Mac |
| `/home/<ANIX_USER>/<PROJECT_DIR>` | project root on anix |
| `/Users/<MAC_USER>/<basename>` | NFS mount on the Mac |
| `~/.config/sops/age/keys.txt` | personal age key |
| `~/.ssh/mac-builder` | builder key |
| `/etc/nix/mac-builder` | installed builder key on anix |
| `secrets/secrets.yaml` | encrypted values |
| `.sops.yaml` | recipients and creation rules |
| `/run/secrets/mac-login-password` | Mac login and sudo password |
| `/run/secrets/mac-builder-key` | builder key on anix |
| `~/.vscode/cli/token.json` | VS Code tunnel token |
| `~/anix-first-switch/first-switch.command` | first Mac switch |
| `/var/log/anix-nfs.log` | NFS mount retries |
| `~/.local/state/anix/opencode-backups` | OpenCode config backups |

## Ports

| Port | Protocol | Service |
| --- | --- | --- |
| 22 | TCP | sshd on anix |
| 5900 | TCP | Screen Sharing on the Mac |
| 2049 | TCP | NFSv4 on anix |
| 61000-61999 | UDP | tsshd on anix |
| 8787 | TCP, localhost | Headroom proxy on anix |

anix accepts TCP 22 and 2049 and the UDP range from `100.64.0.0/10` only.
NFSv3 is disabled.

## Secrets

| Key | Consumer | Purpose |
| --- | --- | --- |
| `mac-builder-key` | anix | key for `ssh-ng` builds and Mac access |
| `cachix-token` | optional | cache token; no substituter is configured |
| `mac-login-password` | amac | `sudo` and auto-login; a root credential |

Recipients live in `.sops.yaml`: `personal`, `anix`, `amac`, and an optional
`recovery`.

## Mac packages

Nix provides the shared toolchain. Homebrew installs `xcodes`, the casks
`ghostty`, `macs-fan-control`, `stats`, and `visual-studio-code`, and the VS
Code extensions in `home/default/editors/extensions.txt`.

On Intel, activation installs MacPorts 2.12.7 and builds a Homebrew-shaped
`Cellar` and `opt` tree under `/opt/local`, so tools that expect Homebrew paths
can use ports.

## Versions

| Item | Version |
| --- | --- |
| Windows | 11 with WSL 2.4.4 or later |
| NixOS-WSL image | 2605.7.2 |
| macOS | 26.x |
| nixpkgs | unstable for anix, 26.05 for amac |
| Xcode | 26.6, offered during the Mac bootstrap |
| MacPorts | 2.12.7 on Intel |
| Herdr | `rootshell-v0.1.10` |
| Headroom | 0.42.0 |

## Limits

- `x86_64-darwin` stops receiving Nix security updates on 2026-12-31.
- Remote Login is the only Mac-side prerequisite the installer cannot set.
- Auto-login and key-only SSH after a reboot need FileVault off.
- The first Mac switch needs one Terminal `sudo` prompt and one App Management
  approval.
- The Mac builds its own architecture; Intel cannot build `aarch64-darwin`.
- The NFS mount needs the Windows host and anix running.
