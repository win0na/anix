# Reference

Every command, flag, config key, path, and exit code in one place. `anix help --markdown` generates the command section; `scripts/check.sh` fails when this file drifts from it.

## Command reference

<!-- cli:start -->
## Command reference

Install and operate the anix hosts

### Usage

```
anix [OPTIONS] <COMMAND>
```

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

| Command | What it does |
| --- | --- |
| `anix version` | Print the version |
| `anix install` | Install or update this host |
| `anix mac` | Prepare the Mac over SSH and start its first switch |
| `anix apw` | Read and write Apple Passwords through apw |
| `anix herdr` | Herdr shortcuts, IDE layout, and plugins |
| `anix ttt` | Open files in a Mac editor |
| `anix doctor` | Check this machine and report what is missing |
| `anix interop` | Check Windows interop and elevation, and print the fix (WSL) |
| `anix rebuild` | Rebuild a host |
| `anix mount-src` | Mount the anix project root over NFS (macOS) |
| `anix projects` | Move home directories under the shared project root |
| `anix cache` | Build the CLI and push it to the binary cache |
| `anix ios` | Build and install an iOS app on the Mac |

### `anix version`

Print the version

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix install`

Install or update this host

| Argument | Default | What it does |
| --- | --- | --- |
| `--migrate` |  | Export Ubuntu before importing NixOS (Ubuntu WSL only) |
| `--no-mac` |  | Skip preparing the Mac after the switch |
| `--provision-user <NAME>` |  | Provision the first non-root user in a fresh NixOS-WSL image (root only) |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix mac`

Prepare the Mac over SSH and start its first switch

| Argument | Default | What it does |
| --- | --- | --- |
| `--no-first-switch` |  | Prepare the Mac and add its host key, then stop before the first switch |
| `--disable-filevault` |  | Disable FileVault without prompting |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

| Command | What it does |
| --- | --- |
| `anix mac screen-sharing` | Inspect or toggle Screen Sharing on the Mac |

### `anix mac screen-sharing`

Inspect or toggle Screen Sharing on the Mac

| Argument | Default | What it does |
| --- | --- | --- |
| `--enable` |  | Enable Screen Sharing |
| `--disable` |  | Stop and disable Screen Sharing |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw`

Read and write Apple Passwords through apw

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

| Command | What it does |
| --- | --- |
| `anix apw available` | List what apw can tell you (JSON-backed availability check) |
| `anix apw version` | Print the apw version |
| `anix apw login` | Sign in to Apple Passwords |
| `anix apw sync` | Force a sync |
| `anix apw backup` | Check the local backup state |
| `anix apw secret` | Inspect or change one secret |
| `anix apw install` | Build and install the pinned apw binary (Linux only) |
| `anix apw self-test` | Run the adapter self-test |

### `anix apw available`

List what apw can tell you (JSON-backed availability check)

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw version`

Print the apw version

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw login`

Sign in to Apple Passwords

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw sync`

Force a sync

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw backup`

Check the local backup state

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw secret`

Inspect or change one secret

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

| Command | What it does |
| --- | --- |
| `anix apw secret exists` | Report whether one secret exists |
| `anix apw secret get` | Print one secret |
| `anix apw secret set` | Store a one-line value from stdin, then sync |
| `anix apw secret delete` | Delete one secret, then sync |
| `anix apw secret verify` | Compare stdin with the stored value |

### `anix apw secret exists`

Report whether one secret exists

| Argument | Default | What it does |
| --- | --- | --- |
| `<name>` |  |  |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw secret get`

Print one secret

| Argument | Default | What it does |
| --- | --- | --- |
| `<name>` |  |  |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw secret set`

Store a one-line value from stdin, then sync

| Argument | Default | What it does |
| --- | --- | --- |
| `<name>` |  |  |
| `--value-stdin` |  | Read the value from stdin |
| `--url <URL>` |  | Login URL for a new entry. Defaults to https://anix.invalid/NAME |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw secret delete`

Delete one secret, then sync

| Argument | Default | What it does |
| --- | --- | --- |
| `<name>` |  |  |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw secret verify`

Compare stdin with the stored value

| Argument | Default | What it does |
| --- | --- | --- |
| `<name>` |  |  |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw install`

Build and install the pinned apw binary (Linux only)

| Argument | Default | What it does |
| --- | --- | --- |
| `--path <PATH>` |  | Install from a local checkout instead of GitHub |
| `--force` |  | Rebuild and replace an existing install |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix apw self-test`

Run the adapter self-test

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix herdr`

Herdr shortcuts, IDE layout, and plugins

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

| Command | What it does |
| --- | --- |
| `anix herdr action` | Run one Rootshel profile shortcut |
| `anix herdr ide` | Build the IDE layout in the focused workspace |
| `anix herdr plugins` | Link the local Herdr plugins from this checkout |

### `anix herdr action`

Run one Rootshel profile shortcut

| Argument | Default | What it does |
| --- | --- | --- |
| `<action>` |  | [possible values: ide, bar, sidebar, ttt] |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix herdr ide`

Build the IDE layout in the focused workspace

| Argument | Default | What it does |
| --- | --- | --- |
| `--pane <PANE>` |  | Pane to build the layout around. Defaults to the focused pane |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix herdr plugins`

Link the local Herdr plugins from this checkout

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix ttt`

Open files in a Mac editor

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

| Command | What it does |
| --- | --- |
| `anix ttt handoff` | Open a file in VS Code on the Mac over the code tunnel |

### `anix ttt handoff`

Open a file in VS Code on the Mac over the code tunnel

| Argument | Default | What it does |
| --- | --- | --- |
| `<target>` |  | Editor to open. Only vscode is supported |
| `<path>` |  | File to open. Must be under the shared project root |
| `[line]` |  | Line to place the cursor on |
| `[col]` |  | Column to place the cursor on |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix doctor`

Check this machine and report what is missing

| Argument | Default | What it does |
| --- | --- | --- |
| `[host]` |  | Machine to inspect. Defaults to the detected machine [possible values: anix, amac] |
| `--json` |  | Print machine-readable JSON |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix interop`

Check Windows interop and elevation, and print the fix (WSL)

| Argument | Default | What it does |
| --- | --- | --- |
| `--fix` |  | Restart the distro under gsudo when the Windows token is not elevated, or print the manual [interop] steps |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix rebuild`

Rebuild a host

| Argument | Default | What it does |
| --- | --- | --- |
| `[host]` |  | Host to rebuild: anix or amac. Defaults to this machine |
| `--update` |  | Update every flake input to its latest revision before rebuilding |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix mount-src`

Mount the anix project root over NFS (macOS)

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix projects`

Move home directories under the shared project root

| Argument | Default | What it does |
| --- | --- | --- |
| `[names]` |  | Directory names under $HOME to move. Without them, list candidates |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix cache`

Build the CLI and push it to the binary cache

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

| Command | What it does |
| --- | --- |
| `anix cache push` | Build this system's CLI and push it to the cache |

### `anix cache push`

Build this system's CLI and push it to the cache

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |

### `anix ios`

Build and install an iOS app on the Mac

| Argument | Default | What it does |
| --- | --- | --- |
| `<project>` |  | Project path on the Mac, absolute or under the project root |
| `<scheme>` |  | Xcode scheme to build |
| `[device]` |  | Device UDID; required unless --build-only |
| `--build-only` |  |  |
| `--configuration <CONFIGURATION>` | `Release` |  |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
<!-- cli:end -->

## Configuration

`local/anix.toml` is the only machine config. It is gitignored and read by the CLI and by `flake.nix` through a `path:` flake ref.

| Key | Default | Meaning |
| --- | --- | --- |
| `anix` | `$USER` | Linux login on the anix host |
| `amac` | `$USER` | macOS short name on amac |
| `macHost` | `amac` | Tailscale or MagicDNS name of the Mac |
| `projectsDir` | `src` | Shared project root, relative to the home directory or absolute under it or `/mnt/<letter>/<path>` |
| `timeZone` | `UTC` | IANA zone written to `time.timeZone`; `UTC` or `Area/City` |

Logins accept letters, digits, dot, underscore, and dash. `projectsDir` rejects `/`, empty segments, hidden segments, a bare `/mnt/<letter>` or `/mnt/<letter>/`, `/mnt/wsl*`, and protected names such as `Documents` or `Library`.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | The command finished |
| 1 | The command failed |
| 2 | Bad usage or an invalid value |
| 3 | A human has to act first: a password, App Management, FileVault, Remote Login |

## Paths

| Path | What lives there |
| --- | --- |
| `local/anix.toml` | Machine config |
| `local/.sops.yaml` | sops recipients: personal, the two hosts, and an optional recovery key |
| `local/secrets/secrets.yaml` | Encrypted secrets: `mac-builder-key`, `cachix-token`, `mac-login-password` |
| `local/mac-builder.pub` | Builder public key installed on the Mac |
| `~/.config/sops/age/keys.txt` | Personal age key |
| `~/.ssh/mac-builder` | Builder key used for host-to-host SSH |
| `~/.local/bin/apw` | Installed apw binary |
| `~/.config/anix/install.status` | Exit status written when the tmux install finishes |
| `~/.local/lib/apw` | apw stamp and GC roots |

## Scripts

The root bootstraps and the repository gate:

| Script | Purpose |
| --- | --- |
| `install.sh` | Installs Nix when missing, then runs `anix install` from the public flake; options pass through |
| `install.ps1` | Windows actions the CLI drives: enable WSL, import the pinned image, provision the user, firewall, keep-alive, tssh, interop |
| `scripts/check.sh` | Repository gate: evaluations, lint, unit tests, reference drift |
