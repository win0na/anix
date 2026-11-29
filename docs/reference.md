# Reference

Names, commands, files, ports, and limits. Commands run from the repository
checkout unless a row says otherwise.

## Names

| Name | Meaning | Default |
| --- | --- | --- |
| `<ANIX_USER>` | Linux login on anix | `$USER` at install, then `users.nix` |
| `<MAC_USER>` | macOS short name | `amac` with `--yes`, asked otherwise |
| `<PROJECT_DIR>` | project root shared over NFS | `src` |
| `<MAC_HOST>` | Mac Tailscale or MagicDNS name | `amac` |
| `<REPO_URL>` | clone URL of your fork | `ANIX_REPO_URL` or asked |

`anix` and `amac` are the hostnames in `hosts/`. `--mac-host` and `-MacHost`
change only the SSH and Tailscale target; they do not rename a host or add an
entry to `users.nix`.

## Hosts

| Host | Output | Platform | Channel |
| --- | --- | --- | --- |
| `anix` | `nixosConfigurations.anix` | x86_64-linux | `nixos-unstable` |
| `amac` | `darwinConfigurations.amac` | aarch64-darwin | `nixpkgs` 26.05 |
| `amac` (Intel) | `darwinConfigurations.amac-intel` | x86_64-darwin | `nixpkgs` 26.05 |

`scripts/rebuild amac` selects the attribute that matches the Mac's
architecture.

## Inputs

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

## Commands

### scripts/install

```sh
scripts/install [--ensure-nix] [--anix-user NAME] [--mac-user NAME]
                [--mac-host HOST] [--projects-dir DIR] [--mac]
                [--no-switch] [--yes] [--skip-backup] [--no-finalize]
                [--windows-ready] [--allow-uac] [--dry-run] [--no-pull]
                [REPO_URL]
```

Front door: installs Nix, clones the fork, and starts the host install.

| Flag | Effect |
| --- | --- |
| `--ensure-nix` | Install Nix when missing, then exit |
| `--anix-user NAME` | Set `<ANIX_USER>` |
| `--mac-user NAME` | Set `<MAC_USER>` |
| `--mac-host HOST` | Set `<MAC_HOST>` |
| `--projects-dir DIR` | Set `<PROJECT_DIR>` in `users.nix` |
| `--mac` | On NixOS, prepare the Mac after the anix bootstrap |
| `--no-switch` | On NixOS, skip the rebuild; the Ubuntu handoff uses it |
| `--yes` | Accept defaults; never unregisters Ubuntu |
| `--windows-ready` | On Ubuntu WSL, skip the Windows helper; NixOS is ready |
| `--allow-uac` | On Ubuntu WSL, show the UAC prompt from an SSH session |
| `--skip-backup` | On Ubuntu WSL, provision without exporting the distribution |
| `--no-finalize` | On Ubuntu WSL, keep Ubuntu and do not offer to unregister it |
| `--dry-run` | Print the plan without changing anything |
| `--no-pull` | Do not pull an existing checkout |

### scripts/provision

```sh
scripts/provision [--distro NAME] [--anix-user USER] [--mac-user USER]
                  [--projects-dir DIR] [--mac-host HOST] [--dir PATH]
                  [--backup PATH] [--image-url URL] [--image-sha SHA]
                  [--no-transfer] [--no-mac] [--no-finalize] [--windows-ready]
                  [--allow-uac] [--skip-backup] [--yes] [--dry-run]
```

Installs NixOS-WSL beside Ubuntu and transfers data into it.

| Flag | Effect |
| --- | --- |
| `--distro NAME` | New WSL distribution name; default `NixOS` |
| `--anix-user`, `--mac-user` | Write both logins to `users.nix` |
| `--projects-dir DIR` | Set `<PROJECT_DIR>` |
| `--mac-host HOST` | Set `<MAC_HOST>` |
| `--dir PATH` | Transfer another directory; repeatable |
| `--backup PATH` | Windows path for the Ubuntu export |
| `--image-url`, `--image-sha` | Override the pinned NixOS-WSL image |
| `--no-transfer` | Skip the project checklist; keys and the checkout still move |
| `--no-mac` | Stop after the anix bootstrap |
| `--no-finalize` | Do not offer to unregister Ubuntu |
| `--windows-ready` | Skip the Windows helper; NixOS and the firewall are ready |
| `--allow-uac` | Show the UAC prompt even from SSH; approve it on the desktop |
| `--skip-backup` | Skip the Ubuntu export |
| `--dry-run` | Print the plan without changing the host |
| `--yes` | Accept defaults; never unregisters Ubuntu |

### scripts/bootstrap

```sh
scripts/bootstrap [--host anix|amac] [--prepare] [--no-switch]
                  [--no-install] [--force-ssh] [--repo URL] [--yes]
                  [--dry-run]
```

First run on one host: keys, secrets, and the switch. On anix it also installs
apw and offers the Apple Passwords sign-in.

| Flag | Effect |
| --- | --- |
| `--host anix\|amac` | Select the host; default detects the OS |
| `--prepare` | Create the personal key, builder key, and secrets |
| `--no-switch` | Configure keys and secrets, skip the switch |
| `--no-install` | Never install Nix |
| `--force-ssh` | Allow the first Mac switch over SSH; not recommended |
| `--repo URL` | Clone URL used in messages |
| `--yes` | Accept prompts and defaults |
| `--dry-run` | Print actions only |

`--install-nix` is deprecated; Nix is installed when it is missing.

### scripts/bootstrap-mac-remote

```sh
scripts/bootstrap-mac-remote [--mac-host HOST] [--mac-user USER]
                             [--anix-user USER] [--disable-filevault]
                             [--no-first-switch] [--yes] [--dry-run]
```

Prepares the Mac over SSH from anix.

| Flag | Effect |
| --- | --- |
| `--mac-host HOST` | Set `<MAC_HOST>` |
| `--mac-user`, `--anix-user` | Override the values from `users.nix` |
| `--disable-filevault` | Opt in to decryption; interactive runs still ask |
| `--no-first-switch` | Stop before the first `darwin-rebuild` |
| `--yes` | Accept prompts; never disables FileVault or removes anything |
| `--dry-run` | Print actions only |

### scripts/bootstrap-windows.ps1

```powershell
bootstrap-windows.ps1 [-RepoUrl URL] [-AnixUser NAME] [-MacUser NAME]
    [-MacHost HOST] [-ProjectsDir DIR] [-DistroName NAME] [-PrepareOnly]
    [-Yes]
```

Sets up WSL and NixOS-WSL from an elevated PowerShell.

| Option | Effect |
| --- | --- |
| `-RepoUrl`, `-AnixUser`, `-MacUser`, `-MacHost`, `-ProjectsDir` | Pass the host and project values to `scripts/install` |
| `-DistroName NAME` | New distribution name; default `NixOS` |
| `-Yes` | Accept defaults |
| `-SkipWslUpdate`, `-SkipFirewall` | Skip that step |
| `-NoShutdown` | Leave running WSL distributions alone |
| `-PrepareOnly` | Install and configure WSL, write the readiness marker, then stop |
| `-NoFirstSwitch`, `-NoClone`, `-NoBootstrap`, `-NoMac`, `-NoTask` | Stop before that step |
| `-ImageUrl`, `-ImageSha256`, `-ImagePath` | Override the pinned image |
| `-Location PATH`, `-NetworkingMode MODE` | WSL install location and networking mode |
| `-Memory SIZE` | `.wslconfig` memory; default `24GB` |

Interactive runs start `scripts/install` in a tmux session on anix and print the
SSH and local attach commands. `-Yes` runs it in the PowerShell window. The
helper adds `%USERPROFILE%\.ssh\*.pub` to `authorized_keys` when it clones.

The helper writes `%LOCALAPPDATA%\anix\windows-ready.json` after it installs
WSL, writes `.wslconfig`, opens TCP 2049, and imports the NixOS image. The
marker means the Windows prerequisites are done, not that anix is installed.
Provision skips the elevated helper when the marker exists and `NixOS` is
present. `-PrepareOnly` writes the marker and stops before the first switch,
the clone, and the install. Pass `-AnixUser` when the Linux login differs from
the Windows username; the logon task uses it.

### scripts/rebuild and scripts/smoke

```sh
scripts/rebuild [anix|amac]
scripts/smoke [anix|amac]
```

`rebuild` switches one host; `smoke` runs read-only checks and prints one line
per check.

### scripts/ios

```sh
scripts/ios <PROJECT> <SCHEME> [DEVICE_UDID] [--build-only]
            [--configuration NAME]
```

Builds and installs through the Mac; `--configuration` defaults to `Release`.

### scripts/apw

```sh
scripts/apw available
scripts/apw secret exists|get|delete|verify NAME
scripts/apw secret set NAME --stdin
scripts/apw backup check [NAME]
scripts/apw version
scripts/apw --self-test
```

Exit codes are 0 success, 1 mismatch, 2 usage, 3 absent, 5 unavailable.

### scripts/install-apw

```sh
scripts/install-apw [--path DIR] [--force]
```

Builds apw and installs it to `~/.local/bin`. The anix bootstrap runs it.
`--path` uses a local checkout; `--force` replaces an existing install.

### scripts/mac-screen-sharing

```sh
scripts/mac-screen-sharing [--host HOST] [--user USER] [--key PATH]
                           [--check|--enable|--disable] [--yes]
```

`--check` is the default; `--enable` asks for the Mac admin password.

### scripts/migrate-projects.sh

```sh
scripts/migrate-projects.sh [--dry-run] [name...]
```

Moves projects from the home directory into the project root and leaves a
symlink at the old path. No names lists candidates and exits 1.

### scripts/herdr-action

```sh
scripts/herdr-action ide|bar|sidebar|ttt
```

Runs one Herdr workflow from outside a pane, for a Rootshel profile shortcut.

### scripts/herdr-ide and scripts/ttt-handoff

```sh
scripts/herdr-ide
scripts/ttt-handoff vscode <path> [line] [col]
```

`herdr-ide` builds the IDE layout. `ttt-handoff` opens a project file on the Mac
at that line through VS Code.

### scripts/install-hooks

```sh
scripts/install-hooks
```

Points git at `.githooks`.

## Environment

| Variable | Set by | Effect |
| --- | --- | --- |
| `ANIX_PROJECTS_DIR` | Home Manager | Project root |
| `ANIX_SRC_ROOT` | Home Manager | Absolute project root; the Mac mount |
| `ANIX_MAC_USER`, `ANIX_MAC_HOME` | Home Manager on anix | Mac login and home for handoff |
| `ANIX_NFS_HOST` | launchd | NFS server; default `anix` |
| `ANIX_MOUNT_POINT` | launchd | Override the mount path |
| `ANIX_REPO_URL` | caller | Default clone URL for the installers |
| `ANIX_APW_SECRET` | caller | Default apw backup name |
| `APW_MODE` | caller | `off` skips install and sign-in; `required` stops on failure |
| `APW_BIN` | caller | Use a specific apw binary |
| `MAC_HOST`, `MAC_USER` | caller | Defaults for `mac-screen-sharing` |
| `HERDR_BIN_PATH` | caller | Herdr binary for the action scripts |
| `HERDR_PANE_ID`, `HERDR_SESSION` | Herdr | Pane and session targets |
| `SOPS_AGE_KEY_FILE` | Home Manager | Personal age key path |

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

anix accepts TCP 22 and 2049 and the UDP range from `100.64.0.0/10` only. NFSv3
is disabled.

## Secrets

| Key | Consumer | Purpose |
| --- | --- | --- |
| `mac-builder-key` | anix | key for `ssh-ng` builds and Mac access |
| `cachix-token` | optional | cache token; no substituter is configured |
| `mac-login-password` | amac | `sudo` and auto-login; a root credential |

Recipients live in `.sops.yaml`: `personal`, `anix`, `amac`, and an optional
`recovery`.

## Packages

Nix provides the shared toolchain. Homebrew installs `xcodes`, the casks
`ghostty`, `macs-fan-control`, `stats`, and `visual-studio-code`, and the VS
Code extensions in `home/default/editors/extensions.txt`.

On Intel, activation installs MacPorts 2.12.7 and builds a Homebrew-shaped
`Cellar` and `opt` tree under `/opt/local`.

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
