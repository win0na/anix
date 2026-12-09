# Rex

Rex keeps terminal sessions running across disconnects and reaches them through
your tailnet. Anix runs the Linux server, installs the macOS app, and wires the
OpenCode hooks.

Rex has its own node: `rex-anix` on Linux, `rex-amac` on Mac. The host nodes
`anix` and `amac` stay separate and carry SSH, NFS, and Screen Sharing. A second
Mac Rex claims `rex-amac-1`; the CLI accepts the suffix. No host runs Tailscale
Serve for Rex.

## Enable Rex

Both features are off in an existing checkout until you enable them; a fresh
install turns both on. `anix mac` seeds both on. A bare `anix install` keeps the
flags in a copied `local/`, so a copy without `host.toml` leaves them off. The
flags live in `local/host.toml`:

```toml
tailscale = true
rex = true
```

Run this on the Rex host:

```sh
anix rex enable
```

The command writes `rex = true` and switches the host. On Linux it starts the
shared `rex.service` as your user. On the Mac it installs, opens, and repairs
the app's tsnet. On WSL it may exit 3 for the same `.wslconfig` shutdown
checkpoint as `anix tailscale enable`. When the host node is off, run
`anix tailscale enable`; it writes `tailscale = true`, switches, and enrolls.
On WSL it also installs Tailscale when missing, signs in, and renames the
Windows node `apc`; otherwise it prints how to do both.

`anix install --no-tailscale` leaves both features off and skips Mac
preparation, because a Mac without the host node cannot mount the NFS share.
Use it only for CI or a scratch machine.

## Linux

The Linux server runs as your user in the `rex` group. Its socket is
`/run/rex/server.sock`, state is in `/var/lib/rex`, and config is
`/etc/rex/init.lua`. The service user is already in `rex`. Add any other CLI
account to `rex` and `systemd-journal`, then log out and back in.

```sh
anix rex status
anix rex endpoint
anix rex hosts check
```

`anix rex hosts check` asks the Rex server to test the listed hosts. It needs
the host Tailscale node for the MagicDNS suffix, but the probe goes through
Rex. The built-in endpoint is `https://rex-anix.<tailnet>.ts.net`; the CLI
prints the exact URL.

A host switch that changes the Rex unit restarts `rex.service`. Trusted resume
records, such as OpenCode, reopen in their block; other sessions end. Change
config without a restart while the server runs:

```sh
anix rex config check
anix rex config reload
```

## macOS

The Mac app is the server. `programs.rex` writes `~/.config/rex/init.lua`; two
user LaunchAgents open it at login and retry a failed enrollment every five
minutes. The app uses its built-in Tailscale node, and the host node stays
independent.

Apple silicon uses the pinned preview package. Intel uses the universal helper
in the app bundle. Sparkle can update the app, but activation only installs a
missing or older bundle and never downgrades a newer one.

`anix mac` preserves `local/host.toml` and `local/rex-enrol.json` across the
checkout swap; the enrolment lock is recreated on demand. After the first
switch it brings up the host node, then runs the Rex login repair when
`local/host.toml` enables both. Each swap leaves a full backup at
`~/.config/anix.bak.<timestamp>.<pid>`; remove old ones yourself. If the
personal age key is missing, the Mac falls back to GUI login and the CLI
reports an action.

The first enrollment reads `tailscale-authkey` from
`local/secrets/secrets.yaml`. One reusable key serves the host and Rex nodes.
If Rex cannot read it, sign in through **Rex → Settings → Server → Tailscale**
or **Tailscale** in the menu bar; the CLI reports `needs_login`.

## Commands

- `anix rex status` reports server and tsnet state; `--json` prints parsed status.
- `anix rex endpoint` prints the verified HTTPS URL, or a Rex-node fallback and exit 3 when the server is down.
- `anix rex doctor` checks app, tsnet, and host node; Linux checks groups, the Mac both LaunchAgents.
- `anix rex repair` makes one attempt; Linux also runs OpenCode skill setup,
  the Mac repairs app and tsnet. `--login` and `--retry` are Mac-only.
- `anix rex start`, `stop`, and `restart` control the server and open or quit
  the app on the Mac.
- `anix rex logs` reads the log; `--follow` keeps it open. On Linux it needs
  the `systemd-journal` group; log out and back in.
- `anix rex hosts` prints the host list; `anix rex hosts check` tests it.
- `anix rex disable` writes `rex = false`, removes enrollment, and on macOS
  unloads both LaunchAgents. The app and listener stay until you quit Rex.
- `anix tailscale status` reports the host node, MagicDNS, the Rex URL, and
  Windows node `apc`; `--json` prints the same.
- `anix tailscale key` sets or rotates the sops `tailscale-authkey` and
  switches the host when either feature is on. On WSL it may exit 3 for the
  `.wslconfig` checkpoint. Run it on Linux, not a Mac.
- `anix tailscale disable` writes `tailscale = false` only; it does not uninstall Tailscale or stop Rex.

## OpenCode

`rex-resume` brings an OpenCode session back after a Rex restart, and
`rex-status` reports done and error. OpenCode's native working and blocked
states remain the source of truth. `opencode.json` and `cli.json` register
both; no setup is needed.

## Editor

On Linux, `cmd+e` or `ctrl+shift+e` runs `ttt_open`: split the block and open ttt there, labelled
`ttt · <repo>`. `ctrl+b>i` runs `ttt_ide`: `Files | agent | ttt` 20/52/28%. `cmd+shift+e`,
`ctrl+shift+f` and `ctrl+b>f` run `ttt_sidebar`, toggling the tree at the window root. The iPad app keeps
`cmd+e` (Find) and `cmd+shift+i` (composer); use `ctrl+b>i` for the IDE. Inside Herdr, whose prefix is
`ctrl+b`, use `prefix+i`. The Mac config differs.

`anix rex ide [--session ID] [--cwd DIR]` builds the layout. Session comes from `--session`, the pane (`rex whoami`), or
`REX_SESSION`; `--cwd` defaults to `.`. It reuses an agent or ttt, or replaces a focused shell at its prompt with
`exec opencode`, same pane and PID. `--dry-run` prints the command.

Rex detects and trusts `ttt` and `ttt <absolute dir>`, keeps `TMPDIR`; ttt works unchanged. ttt 1.14 `editor.restoreTabs`
restores tabs when started without file arguments; OpenCode restores its pane. `rex-ttt.service` runs `/etc/rex/ttt.lua`,
which ticks every 3 seconds to label ttt blocks, rebuild a missing tree, and close a tree restored as a shell. The `rex-diff` ttt
plugin polls `<window>/ttt-diff-request.json` (granted `~/.cache/anix/ttt`) and opens frex diffs in ttt's native diff tab.
frex (`pkgs/frex`) is pinned in `flake.nix`, patched for `path:line`; the tree runs with `FREX_EDITOR=ttt` and `FREX_EXTERNAL_EDITOR=1`.

## Limits

Host Tailscale is how the Mac reaches the NFS share and SSH. Disabling it
during a tailnet SSH session can lock you out; disconnect first or keep a
local session. On WSL, `anix tailscale enable` may update `.wslconfig` for NAT
networking and DNS tunneling, then exit 3 so you can run `wsl --shutdown`.
Rerun it after the shutdown.

On Linux the host node's first `tailscale up` briefly exposes the auth key in
that process's argv. The 0400 sops file keeps it off disk for other users; Rex
uses a systemd credential instead. Run `anix tailscale enable` from a normal
shell; it elevates the Windows action itself.

Rex and host Tailscale are independent: `anix rex disable` leaves the host
node, and `anix tailscale disable` leaves the Rex tsnet node. Rex works with
host Tailscale off, but `anix rex doctor` warns because SSH, NFS, and the host
fallback need it.

The Mac retry agent checks every five minutes; after the third failure it waits
24 hours. `anix rex enable` starts a fresh budget, and a successful login resets
it. The login agent keeps
`rex=true` preferences enabled. If Rex is running when a newer build is pinned,
quit Rex and run `anix rebuild`.

## Troubleshoot

`anix doctor` exits 0 healthy, 1 on failure, and 3 when a person must act.
`anix rex status` returns 1 when the server or HTTPS is down, and 3 for
enrolment, disabled tsnet, or no checkout. Host Tailscale off warns but does
not fail; `needs_login` and `needs_machine_approval` are actions.

If `anix rex doctor` reports the socket missing on Linux, check the service and
your groups:

```sh
systemctl status rex.service
journalctl -u rex.service
```

If the Mac app is running but tsnet is disabled, open **Rex → Settings → Server
→ Tailscale** and turn on **Serve over Tailscale**. Keep **Allow tailnet
members** off. If the app is older than the pinned build, quit it and run
`anix rebuild`, which installs it. `anix rex repair` cannot replace the bundle.

[Reference](reference.md) lists every flag and exit code; [How it works](how-it-works.md) explains the service, tsnet, and editor wiring.
