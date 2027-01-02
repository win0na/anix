# Rex

Rex keeps terminal sessions running across disconnects and reaches them through
your tailnet. The `dev` profile installs Rex as a host service and wires
OpenCode hooks, ttt, and the block plugins.

## Enable

Add the `dev` profile and switch:

```sh
anix profile add dev --yes
anix switch
```

The switch installs the Rex skill for OpenCode with
`rex skill setup --agent opencode`. Restart OpenCode to load it. Rex uses its
own tailnet node named `rex-<host>`, separate from the host SSH node. Keep host
Tailscale enabled so SSH and the editor remote path stay reachable.

`nix/features/dev.nix` starts `rex.service` as the primary user in the `rex`
group. Its socket is `/run/rex/server.sock`, state is in `/var/lib/rex`, and
config is `/etc/rex/init.lua`. Add other CLI accounts to `rex` and
`systemd-journal`, then log out and back in.

## Service

```sh
systemctl status rex.service
journalctl -u rex.service
```

`systemctl reload rex.service` reloads config through the service's reload
command. The `rex-ttt` and `rex-float-omo` user services rebuild the ttt IDE
layout and float OMO slim panes. Managed files are `/etc/rex/init.lua`,
`/etc/rex/ttt.lua`, `/etc/rex/rex-ttt-lib.lua`, and `/etc/rex/float-omo.lua`.

Rex trusts `ttt` and `ttt <absolute dir>` and keeps `TMPDIR`. `rex-ttt` labels
ttt blocks and keeps pane share. The `rex-diff` plugin opens Tree and Viewer
diffs in ttt's native diff tab through `ttt.rpc` and falls back when RPC is
unavailable.

## Editor

Rex blocks provide the file tree, viewer, and diff handoff. `ctrl+shift+t`
shows the Tree at 20% on the left or resets its pane to 20%, `ctrl+shift+o`
opens or focuses the Viewer, `ctrl+shift+e` focuses ttt or splits one below
with the label `ttt · <repo>`, and `ctrl+shift+w` builds the Tree beside an agent
over ttt. `ttt_open` remains an action alias.

In the Tree, `Enter` opens the selected file in the Viewer, `o` previews it
without moving focus, `Esc` closes the preview, `e` opens ttt, and `d` sends
the diff to ttt with the Viewer as fallback. The Viewer has tabs, syntax
highlighting, markdown preview, in-block diffs, and `D` for ttt diff handoff.

The `block_ide` action builds the layout. The session comes from `REX_SESSION`
or `rex whoami`, and the working directory defaults to the current directory.
It reuses an agent or ttt, or replaces a focused shell at its prompt with
`exec opencode`.

## Images

Viewer opens PNG, JPEG, GIF, WebP, BMP, TIFF, HEIC, HEIF, AVIF, JXL, and SVG
images, and rejects PDF, PS, and EPS. Image tabs fit with `f`, zoom with `+`
and `-`, rotate with `r` and `R`, pan with arrows or `h`/`j`/`k`/`l`, pause with
`space`, and reload with `ctrl+r`. The mouse wheel zooms and dragging pans.

Markdown previews show local images inside the Viewer root and remote HTTP(S)
images. Remote images block private and loopback addresses, time out after 10
seconds, follow at most three redirects, cap bodies at 8 MiB, and use a bounded
cache.

Inline GIF, WebP, and APNG images animate while fully visible, capped at 500,000
pixels per frame, 120 frames, and 8 MiB. Set Viewer option `images` or
`remote_images` to `false`, or set `REX_ANIX_IMAGES=0` or
`REX_ANIX_REMOTE_IMAGES=0` in the plugin environment.

Tree shows icons and selected-image thumbnails on large panes. Click a row to
select it, click again to open it, and use the scroll wheel. Set Tree option
`thumbnails` or `icons` to `false`, or set `REX_ANIX_THUMBNAILS=0` or
`REX_ANIX_ICONS=0` in the plugin environment. `Esc` closes the Viewer preview.

## Limits

Block tree, viewer, and IDE need a Rex build with block plugin support. The
pinned flake input supplies it. Host Tailscale carries SSH and remote access;
disabling it during a tailnet SSH session can lock you out. Rex and host
Tailscale remain independent services.

## Troubleshoot

Check the service, socket, and group membership first:

```sh
systemctl status rex.service
journalctl -u rex.service
```

If the socket is missing, confirm the primary user is in `rex` and
`systemd-journal`, then restart the service. If enrollment or node status fails,
read the service log for Tailscale auth key or tsnet errors. Keep tailnet member
access off unless you intend to grant it.

[Reference](reference.md) lists commands and paths. [How it works](how-it-works.md)
explains the `dev` profile and host service wiring.
