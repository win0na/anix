# Rex

Rex keeps terminal sessions running across disconnects and reaches them through
your tailnet. anix runs the Linux server, installs the macOS app, and wires the
OpenCode hooks.

Rex has its own node: `rex-anix` on Linux and `rex-amac` on macOS. The host
nodes `anix` and `amac` stay separate and carry SSH, NFS, and Screen Sharing. A
second Mac Rex claims `rex-amac-1`.

## Enable

A fresh install turns both features on; a bare `anix install` keeps the flags in
a copied `local/`. The flags live in `local/host.toml`. On the Rex host:

```sh
anix rex enable
```

It writes `rex = true` and switches. On Linux it starts `rex.service` as your
user. On the Mac it installs, opens, and repairs the app's tsnet.

When the host node is off, run `anix tailscale enable`. It writes
`tailscale = true`, switches, and enrolls. `anix install --no-tailscale` leaves
both features off and skips Mac preparation; use it only for CI or a scratch
machine.

`anix rex disable` writes `rex = false` and removes enrollment. On macOS it
also unloads all four LaunchAgents; the app stays open until you quit it.

A switch also installs the `rex` skill for OpenCode in
`~/.agents/skills/rex`. Run `rex skill setup --agent opencode` to refresh it
without a switch.

## Linux

The server runs as your user in the `rex` group. Its socket is
`/run/rex/server.sock`, state is in `/var/lib/rex`, and config is
`/etc/rex/init.lua`. Add other CLI accounts to `rex` and `systemd-journal`, then
log out and back in.

```sh
anix rex status
anix rex endpoint
anix rex hosts check
```

`anix rex hosts check` tests the listed hosts through Rex; it needs the host
Tailscale node for the MagicDNS suffix. A switch that changes the Rex unit
restarts the service. Trusted resume records reopen; other sessions end. Change
config without a restart:

```sh
anix rex config check
anix rex config reload
```

## macOS

The app is the server. `programs.rex` writes `~/.config/rex/init.lua`. Four
LaunchAgents keep it up: login and retry open the app and resume enrollment; ttt
and float-omo run `rex do` layouts.

Apple silicon uses the pinned package. Intel uses the universal helper in the
app bundle. Activation installs the pinned app when it is missing or older, and
never replaces a newer one. A switch defers the update while Rex runs.

The first enrollment reads `tailscale-authkey` from
`local/secrets/secrets.yaml`. If Rex cannot read it, sign in through
**Rex → Settings → Server → Tailscale**. The CLI reports `needs_login`.
`anix mac` keeps `local/` and `local/rex-enrol.json` across the checkout swap.

## Editor

Rex blocks provide the file tree, viewer, and diff handoff. `ctrl+shift+t`
shows the Tree at 20% on the left or resets its pane to 20%, `ctrl+shift+o`
opens or focuses the Viewer,
`ctrl+shift+e` focuses ttt or splits one below with the label `ttt · <repo>`,
and `ctrl+shift+w` builds the Tree beside an agent over ttt. `ttt_open` remains an
action alias.

In the Tree, `Enter` opens the selected file in the Viewer, `o` previews it
without moving focus, `Esc` closes the preview, `e` opens ttt, and `d` sends the
diff to ttt with the Viewer as fallback. The Viewer has tabs, syntax highlighting, markdown preview,
in-block diffs, and `D` for ttt diff handoff.

`anix rex ide [--session ID] [--cwd DIR]` runs `block_ide`. The session comes
from `--session`, the pane (`REX_BLOCK`), `REX_SESSION`, or `rex whoami`, and
`--cwd` defaults to `.`. It reuses an agent or ttt, or replaces a focused shell
at its prompt with `exec opencode`. `--dry-run` prints the command.

Rex trusts `ttt` and `ttt <absolute dir>`, and keeps `TMPDIR`. The `rex-ttt`
service labels ttt blocks and keeps their pane share. The `rex-diff` plugin
opens Tree and Viewer diffs in ttt's native diff tab through `ttt.rpc`, with a
fallback when RPC is unavailable.

## Images

The Viewer opens PNG, JPEG, GIF, WebP, BMP, TIFF, HEIC, HEIF, AVIF, JXL, and
SVG images, and rejects PDF, PS, and EPS. On macOS it tries `sips` first for
formats it supports. Image tabs fit with `f`, zoom with `+`/`-`, rotate with
`r`/`R`, pan with arrows or `h`/`j`/`k`/`l`, pause with `space`, and reload with
`ctrl+r`. The mouse wheel zooms and dragging pans.

Markdown previews show local images inside the Viewer root and remote HTTP(S)
images. Remote images block private and loopback addresses, time out after 10 seconds,
follow at most three redirects, cap bodies at 8 MiB, and use a bounded cache.
Inline GIF, WebP, and APNG images animate while fully visible, capped at 500,000
pixels per frame, 120 frames, and 8 MiB. Set the Viewer option `images` or
`remote_images` to `false`, or set `REX_ANIX_IMAGES=0` or
`REX_ANIX_REMOTE_IMAGES=0` in the plugin environment.

The Tree shows icons and selected-image thumbnails on large panes. Click a row to
select it, click again to open it, and scroll with the wheel. Set the Tree option
`thumbnails` or `icons` to `false`, or set `REX_ANIX_THUMBNAILS=0` or
`REX_ANIX_ICONS=0` in the plugin environment. `Esc` closes the Viewer preview.

## Limits

Block tree, viewer, and IDE need Rex `1.1.0-preview.4` or newer. The Mac app
still bundles Rex 1.0.1, so these need a preview server there; `ctrl+shift+e`
still opens ttt.

Host Tailscale is how the Mac reaches NFS and SSH. Disabling it during a tailnet
SSH session can lock you out, so disconnect first or keep a local session. On
WSL, `anix tailscale enable` may update `.wslconfig` for NAT and DNS tunneling,
then exit 3; run `wsl --shutdown` and rerun.

On Linux the first `tailscale up` briefly exposes the auth key in argv. The 0400
sops file keeps it off disk, and Rex uses a systemd credential instead.

Rex and host Tailscale are independent. `anix rex disable` leaves the host node,
and `anix tailscale disable` leaves the Rex node. Rex works with host Tailscale
off, but `anix rex doctor` warns because SSH, NFS, and the fallback need it.

The Mac retry agent checks every five minutes, then waits 24 hours after the
third failure. `anix rex enable` resets the budget. If Rex runs when a newer
build is pinned, quit Rex and run `anix rebuild`.

## Troubleshoot

`anix doctor` exits 0 healthy, 1 on failure, and 3 when a person must act.
`anix rex status` returns 1 when the server or HTTPS is down, and 3 for
enrolment, disabled tsnet, or no checkout. Host Tailscale off warns but does
not fail. `needs_login` and `needs_machine_approval` are actions.

If the Linux socket is missing, check the service and your groups:

```sh
systemctl status rex.service
journalctl -u rex.service
```

If the Mac app runs but tsnet is disabled, open Rex → Settings → Server →
Tailscale and turn on **Serve over Tailscale**. Keep **Allow tailnet members**
off. If the app is older than the pinned build, quit it and run `anix rebuild`;
`anix rex repair` cannot replace the bundle.

[Reference](reference.md) lists every flag and exit code, and
[How it works](how-it-works.md) explains the service, tsnet, and editor wiring.
