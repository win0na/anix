# Reference

Every command, flag, config key, path, and exit code in one place. `anix help --markdown` generates the command section; `scripts/check.sh` fails when that block drifts. The config-key and exit-code tables are hand-maintained.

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
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

| Command | What it does |
| --- | --- |
| `anix version` | Print the version |
| `anix install` | Install or update this host |
| `anix mac` | Prepare the Mac over SSH and start its first switch |
| `anix apw` | Read and write Apple Passwords through apw |
| `anix herdr` | Herdr shortcuts, IDE layout, and plugins |
| `anix ttt` | Open files in a Mac editor |
| `anix doctor` | Check this machine and report what is missing |
| `anix tailscale` | Report or change host Tailscale |
| `anix rex` | Operate the Rex server |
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
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix install`

Install or update this host

| Argument | Default | What it does |
| --- | --- | --- |
| `--migrate` |  | Export Ubuntu before importing NixOS (Ubuntu WSL only) |
| `--no-mac` |  | Skip preparing the Mac after the switch |
| `--tailscale` |  | Enable host Tailscale. A fresh install also enables Rex |
| `--no-tailscale` |  | Leave host Tailscale and Rex off (CI/scratch only; implies --no-mac) |
| `--provision-user <NAME>` |  | Provision the first non-root user in a fresh NixOS-WSL image (root only) |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix mac`

Prepare the Mac over SSH and start its first switch

| Argument | Default | What it does |
| --- | --- | --- |
| `--no-first-switch` |  | Prepare the Mac and add its host key, then stop before the first switch |
| `--disable-filevault` |  | Disable FileVault without prompting |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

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
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw`

Read and write Apple Passwords through apw

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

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
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw version`

Print the apw version

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw login`

Sign in to Apple Passwords

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw sync`

Force a sync

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw backup`

Check the local backup state

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw secret`

Inspect or change one secret

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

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
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw secret get`

Print one secret

| Argument | Default | What it does |
| --- | --- | --- |
| `<name>` |  |  |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw secret set`

Store a one-line value from stdin, then sync

| Argument | Default | What it does |
| --- | --- | --- |
| `<name>` |  |  |
| `--value-stdin` |  | Read the value from stdin |
| `--url <URL>` |  | Login URL for a new entry. Defaults to https://anix.invalid/NAME |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw secret delete`

Delete one secret, then sync

| Argument | Default | What it does |
| --- | --- | --- |
| `<name>` |  |  |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw secret verify`

Compare stdin with the stored value

| Argument | Default | What it does |
| --- | --- | --- |
| `<name>` |  |  |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw install`

Build and install the pinned apw binary (Linux only)

| Argument | Default | What it does |
| --- | --- | --- |
| `--path <PATH>` |  | Install from a local checkout instead of GitHub |
| `--force` |  | Rebuild and replace an existing install |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix apw self-test`

Run the adapter self-test

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix herdr`

Herdr shortcuts, IDE layout, and plugins

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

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
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix herdr ide`

Build the IDE layout in the focused workspace

| Argument | Default | What it does |
| --- | --- | --- |
| `--pane <PANE>` |  | Pane to build the layout around. Defaults to the focused pane |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix herdr plugins`

Link the local Herdr plugins from this checkout

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix ttt`

Open files in a Mac editor

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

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
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix doctor`

Check this machine and report what is missing

| Argument | Default | What it does |
| --- | --- | --- |
| `[host]` |  | Machine to inspect. Defaults to the detected machine [possible values: anix, amac] |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix tailscale`

Report or change host Tailscale

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

| Command | What it does |
| --- | --- |
| `anix tailscale status` | Report the host node, MagicDNS, builtin Rex path, and Windows node |
| `anix tailscale enable` | Enable host Tailscale and apply the switch |
| `anix tailscale disable` | Disable host Tailscale in local/host.toml only |
| `anix tailscale key` | Set or rotate the sops tailscale-authkey (macOS is read-only; WSL may need a restart) |

### `anix tailscale status`

Report the host node, MagicDNS, builtin Rex path, and Windows node

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix tailscale enable`

Enable host Tailscale and apply the switch

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix tailscale disable`

Disable host Tailscale in local/host.toml only

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix tailscale key`

Set or rotate the sops tailscale-authkey (macOS is read-only; WSL may need a restart)

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex`

Operate the Rex server

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

| Command | What it does |
| --- | --- |
| `anix rex status` | Report Rex and the builtin tsnet state |
| `anix rex endpoint` | Print the builtin endpoint and GUI Add Remote Host values |
| `anix rex start` | Start the Rex server |
| `anix rex stop` | Stop the Rex server |
| `anix rex restart` | Restart the Rex server |
| `anix rex logs` | Read the Rex server log |
| `anix rex hosts` | Print the Rex CLI host list, or check it |
| `anix rex config` | Check or reload the Rex server config |
| `anix rex doctor` | Check Rex, tsnet, groups, and host Tailscale |
| `anix rex repair` | Verify builtin tsnet and report the next step |
| `anix rex enable` | Enable Rex in local/host.toml and switch |
| `anix rex disable` | Disable Rex, remove the enrolment record, and remove the macOS agent plists |

### `anix rex status`

Report Rex and the builtin tsnet state

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex endpoint`

Print the builtin endpoint and GUI Add Remote Host values

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex start`

Start the Rex server

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex stop`

Stop the Rex server

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex restart`

Restart the Rex server

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex logs`

Read the Rex server log

| Argument | Default | What it does |
| --- | --- | --- |
| `--follow` |  | Follow the journal as it grows |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex hosts`

Print the Rex CLI host list, or check it

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

| Command | What it does |
| --- | --- |
| `anix rex hosts check` | Check reachability through the host Tailscale node |

### `anix rex hosts check`

Check reachability through the host Tailscale node

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex config`

Check or reload the Rex server config

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

| Command | What it does |
| --- | --- |
| `anix rex config check` | Check a Rex Lua config file |
| `anix rex config reload` | Reload the running server's config over the local socket |

### `anix rex config check`

Check a Rex Lua config file

| Argument | Default | What it does |
| --- | --- | --- |
| `[path]` |  | Config file to check. Defaults to /etc/rex/init.lua on Linux and ~/.config/rex/init.lua on macOS |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex config reload`

Reload the running server's config over the local socket

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex doctor`

Check Rex, tsnet, groups, and host Tailscale

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex repair`

Verify builtin tsnet and report the next step

| Argument | Default | What it does |
| --- | --- | --- |
| `--temporary` |  | Run a runtime `rex server tailscale on`; it is not persisted |
| `--login` |  | macOS only: open Rex and record a login session |
| `--retry` |  | macOS only: make one retry attempt |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex enable`

Enable Rex in local/host.toml and switch

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rex disable`

Disable Rex, remove the enrolment record, and remove the macOS agent plists

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix interop`

Check Windows interop and elevation, and print the fix (WSL)

| Argument | Default | What it does |
| --- | --- | --- |
| `--fix` |  | Restart the distro under gsudo when the Windows token is not elevated, or print the manual [interop] steps |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix rebuild`

Rebuild a host

| Argument | Default | What it does |
| --- | --- | --- |
| `[host]` |  | Host to rebuild: anix or amac. Defaults to this machine |
| `--update` |  | Update every flake input to its latest revision before rebuilding |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix mount-src`

Mount the anix project root over NFS (macOS)

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix projects`

Move home directories under the shared project root

| Argument | Default | What it does |
| --- | --- | --- |
| `[names]` |  | Directory names under $HOME to move. Without them, list candidates |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

### `anix cache`

Build the CLI and push it to the binary cache

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

| Command | What it does |
| --- | --- |
| `anix cache push` | Build this system's CLI and push it to the cache |

### `anix cache push`

Build this system's CLI and push it to the cache

| Argument | Default | What it does |
| --- | --- | --- |
| `--yes` |  | Accept defaults and never prompt |
| `--dry-run` |  | Print the plan without changing anything |
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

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
| `-q, --quiet` | `0` | Reduce narration. Repeat to hide warnings too |
| `-v, --verbose` | `0` | Add detail |
| `--no-progress` |  | Disable spinners and rom |
| `--json` |  | Print machine-readable JSON on stdout (doctor, tailscale status, rex status, rebuild); other commands reject it |
| `--color <COLOR>` | `auto` | When to color output [possible values: auto, always, never] |

<!-- cli:end -->

## Configuration

`local/anix.toml` holds the machine config. `local/host.toml` holds the two host feature flags. Both are gitignored; the machine config is read by the CLI and by `flake.nix` through a `path:` flake ref.

| Key | Default | Meaning |
| --- | --- | --- |
| `anix` | `$USER` | Linux login on the anix host |
| `amac` | `$USER` | macOS short name on amac |
| `macHost` | `amac` | Tailscale or MagicDNS name of the Mac |
| `projectsDir` | `src` | Shared project root, relative to the home directory or absolute under it or `/mnt/<letter>/<path>` |
| `timeZone` | `UTC` | IANA zone written to `time.timeZone`; `UTC` or `Area/City` |

Logins accept letters, digits, dot, underscore, and dash. `projectsDir` rejects `/`, empty segments, hidden segments, a bare `/mnt/<letter>` or `/mnt/<letter>/`, `/mnt/wsl*`, and protected names such as `Documents` or `Library`.

| `local/host.toml` key | Absent | Meaning |
| --- | --- | --- |
| `tailscale` | `false` | Run this host's Tailscale node (`anix` or `amac`) for SSH, NFS, and Screen Sharing; on WSL, `anix tailscale enable` also installs or renames the Windows node `apc` |
| `rex` | `false` | Run the Rex server on the built-in tsnet node (`anix-rex` or `amac-rex`; a numeric collision suffix is accepted) |

A fresh install writes both as `true`. An existing checkout with no `host.toml` keeps both off until `anix tailscale enable` or `anix install --tailscale` (host node) or `anix rex enable` (Rex); a Mac with a copied `local/` is existing. `--no-tailscale` writes both off. The file is host-local and machine-written: comments survive a rewrite, and an unknown key is rejected.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | The command finished |
| 1 | The command failed |
| 2 | Bad usage or an invalid value |
| 3 | A human has to act first: a password, Tailscale login or key, Rex enrollment, WSL networking, App Management, FileVault, Remote Login |

## Paths

| Path | What lives there |
| --- | --- |
| `local/anix.toml` | Machine config |
| `local/host.toml` | Host Tailscale and Rex feature flags |
| `local/.sops.yaml` | sops recipients: personal, this host's recipient (and the Mac's once `anix mac` has run), and a recovery key when the encrypted secrets file lists no other recipient |
| `local/secrets/secrets.yaml` | Encrypted secrets: `mac-builder-key`, `cachix-token`, `mac-login-password`, `tailscale-authkey` |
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
| `install.ps1` | Windows actions the CLI drives: enable WSL, import the pinned image, provision the user, firewall, keep-alive, tssh, interop, Tailscale. Accepts `-NoTailscale` and `-AuthKeyFile PATH` |
| `scripts/check.sh` | Repository gate: evaluations, lint, unit tests, reference drift; `--fast` runs unit tests only |
