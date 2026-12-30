# How it works

This page holds the behavior behind the task pages. [Reference](reference.md)
has flags, paths, exit codes; [Rex](rex.md) covers its hooks.

## Install and first switch

### Shell installer

`install.sh` runs on Linux, WSL, and macOS. It refuses root, because sudo would
put the checkout, keys, and secrets under `/root`. It stops on plain Linux
without `/etc/NIXOS` and on WSL1 before Nix runs, and on WSL2 without systemd.
It also installs missing macOS Command Line Tools.

It finds Nix on `PATH` or in the three profile locations, and installs it with
the anix cachix substituter when missing. It strips any `#...` from `ANIX_FLAKE`
and runs `nix run "$flake#anix" -- install`.

### CLI install

`anix install` repeats the root and platform checks. On Ubuntu WSL it checks
interop before Nix and exits 3 when interop is not elevated. A bare NixOS
refuses, because only NixOS-WSL is supported.

The checkout is `~/.config/anix`. `ANIX_ROOT` wins when it looks like a
checkout. The command writes `local/host.toml` with the host flags, then
`local/anix.toml` atomically with mode 0600, where Linux reads `cfg.anix` and
macOS reads `cfg.amac`. On WSL it checks `.wslconfig` before the switch and
stops at exit 3 when `wsl --shutdown` is needed.

The guided path detects the user and time zone, defaults the project root and
Mac identity, and shows one plan. `--yes` accepts it.

The switch runs `nixos-rebuild switch` with temp and build directories on the
Linux filesystem. A switch that exits 4 is accepted when every failed unit is
one WSL tolerates, such as `getty@tty1` or `nfs-server`. On a Mac the switch
uses `amac` or `amac-intel`. The first Mac switch moves six `/etc` files aside
as `.before-nix-darwin`, then runs nix-darwin 26.05's `darwin-rebuild switch`.

Install offers `anix mac` unless `--no-mac` or a dry run. With `--yes` and no
stored password it warns and skips the Mac.

### Windows installer

`install.ps1` runs one action: `Install`, `Import`, `Firewall`, `KeepAlive`,
`Tssh`, `Interop`, or `Tailscale`. It elevates through gsudo and refuses a UAC
account that differs from the caller. The one-liner cannot pin a non-GitHub
`-Flake`.

It enables WSL, writes `[interop]` with `appendWindowsPath=false`, downloads the
pinned NixOS-WSL image, and imports it under `%LOCALAPPDATA%\anix`. It
provisions the login only when `-Action Install` finds it missing; `-Action
Import` never provisions. With `tailscale` on, the installed CLI drives
`-Action Tailscale`, which installs Tailscale if needed and names the Windows
node `apc`.

An existing distro is reused only at the anix destination. The install ends by
running `anix install` as the distro user.

### Mac preparation

`anix mac` connects over SSH with the builder key or your SSH config. It needs
`nfs-server` on anix. It copies keys and secrets, appends the builder public key
to the Mac's `authorized_keys`, and checks key-only SSH three times.

It enables Screen Sharing, requires port 5900, applies `pmset` settings, and
verifies auto-login and FileVault. A macOS update resets the `pmset` settings,
and the next switch restores them.

The Mac password goes to sops. The first switch runs from
`~/anix-first-switch/first-switch.command`, writes `post.ok` or `post.fail`, and
records the Mac host key while the CLI waits.

## Secrets and keys

The personal age key is `~/.config/sops/age/keys.txt`, and the host-to-host
builder key is `~/.ssh/mac-builder`. `ssh-to-age` turns the host's public key
into a sops recipient. Interactive `anix install` ensures the personal key, the
builder key, `secrets.yaml`, and the host recipient. It creates a recovery key
when the encrypted file lists no other recipient; `--yes` skips that step.

`anix apw bootstrap` stores the age key and the encrypted bundle as one
`anix-sops-bootstrap` item in Apple Passwords. A fresh Mac gets it from
`apw export` or a 0600 file from another host before its first switch. It writes
the key and bundle, then derives the builder key from the bundle. An unsigned
build cannot read the item from the keychain itself.

A switch adds a missing host recipient before sops activation and refuses when
it cannot update it, including a Mac without the personal key and without that
recipient.

Required: `mac-builder-key`, `cachix-token`, and `mac-login-password`; optional
values may be empty. The host reads the first two, amac the third, `hcli`
reads `hcli-api-key`, and OpenCode reads `apify-api-key` as `APIFY_TOKEN`.
On Linux, `tailscale` or `rex` also require `tailscale-authkey`. A fresh
`--yes` install with Tailscale on and no key continues with no secrets file and
leaves both nodes in `needs_login`. One
reusable key serves the host node, the Rex node, and Windows. On macOS the key
is optional because the apps log in through their GUIs. `local/host.toml`
picks the Mac backend: `daemon` runs the nix-darwin service; `app` uses
standalone Tailscale.app. Switching to the daemon verifies auto-login, renames
the app node, removes the app, and reboots.
The builder key is at `/etc/nix/mac-builder` with mode 0400, and a missing file
warns and asks for another `anix rebuild`.

Both hosts set `SOPS_AGE_KEY_FILE`. The flow asks before generating a personal
key. It refuses existing secrets without that key and advises restoring it from
a password manager. A generated recovery key writes its private half to
`~/anix-recovery-<date>.txt`.

## Projects and builds

A relative `projectsDir` becomes `/home/<ANIX_USER>/<dir>`. An absolute path
must sit under the anix or amac home, or under `/mnt/<drive>/<path>`. The root,
hidden segments, and protected names such as `Documents` are rejected.

The host exports the project root over NFSv4 only, to `amac`, with `all_squash`
to uid and gid 1000. A launchd daemon runs `anix mount-src` every 300 seconds.

`amac` is the only distributed builder, over `ssh-ng` for both Darwin systems.
`anix ios` runs only on the Mac and drives `xcodebuild` and `xcrun simctl` for
simulator builds, tests, launches, and screenshots. It requires a scheme and
uses the nearest Xcode project. `run` boots the simulator, installs the app,
and launches its bundle identifier.

## Editor wiring

Rootshell control mode sends raw terminal bytes, so TUI keys never fire.
Shortcuts call `anix herdr action`: `ide` builds the layout, `bar` and `ttt`
open panes, and `sidebar` shows the Explorer.

Activation links four plugins; a failure prints `herdr plugin link` without
failing the switch.

anix's sshd listens on 4597 and accepts keys only; the Mac uses port 22.

OpenCode reads writable copies installed by activation. Headroom is a user
service on `127.0.0.1:8787` for OpenCode's MCP server, provider, and plugin.
Local plugins include `herdr-opencode`, `oc-title-strip`, `dcp-fix`,
`rex-resume`, and `rex-status`.

Rex records a program's restart command through OSC 7577. The plugin strips the
token from shell children. `rex-status` adds done and error through OSC 7501,
while OpenCode reports working and blocked. A restart relaunches only a trusted,
chosen record.

Rex detects `ttt` and `ttt <dir>` and keeps `TMPDIR`. `rex-ttt` labels ttt
blocks and corrects their pane share.

`BROWSER` points at the vendored `xdg-open`, which intercepts only HTTP(S) under
Rootshell, Herdr, or Mosh. `rootshell-open` picks the clipboard path or an
iTerm2 `OpenURL`, and `ROOTSHELL_OPEN_MODE` forces one.

## Services, apw, doctor

On Linux the `code-tunnel` service starts only when `~/.vscode/cli/token.json`
exists, and runs a tunnel named `anix`. On the Mac a launchd agent starts at
login and runs `amac`. Install asks for the GitHub login; `--yes` prints the
command.

`anix apw install` puts the pinned `apw` at `~/.local/bin/apw`, built on Linux
or downloaded on macOS; macOS is CLI-only. `anix apw login` and `anix apw sync`
proxy to apw and never push the age key.

`anix apw backup` compares the stored `anix-sops-age-key` secret with the local
key. `anix doctor` checks platform, interop, host, checkout, config, secrets,
and keys. It exits 1 on failure, 3 when a human must act, and 0 otherwise.

`anix interop --fix` caches one gsudo elevation and restarts WSL. Over SSH it
prints `gsudo cache on`. When PowerShell is unreachable it prints the
`.wslconfig` block and exits 1.

## Plugin and skill pins

The OpenCode plugin list is in `home/default/opencode/opencode.json`.

- `oh-my-opencode-slim`, the quota plugin, and the headroom plugin follow
  `@latest`. OpenCode checks daily and keeps the running release when a new one
  fails.
- Anthropic sign-in uses OpenCode's native provider, which offers `claude-max`
  and `key` methods, so no auth plugin is installed.
- Skills follow `main`. `flake.lock` pins them, and `anix rebuild --update`
  refreshes them with `nix flake update` before the switch.

## See also

[Install](install.md) · [Operate](operate.md) · [Herdr](herdr.md) · [Troubleshooting](troubleshooting.md) · [Reference](reference.md)
