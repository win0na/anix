# Rex

Rex keeps terminal sessions running across disconnects and reaches them through
your tailnet. Anix runs the Linux server, installs the macOS app, and wires the
OpenCode hooks.

Rex has its own Tailscale node, `anix-rex` on the Linux host and `amac-rex` on
the Mac. The host nodes `anix` and `amac` stay separate and carry SSH, NFS, and
Screen Sharing. If both Macs run Rex at once, the second claims `amac-rex-1`;
the CLI accepts a numeric collision suffix. No host runs Tailscale Serve for
Rex.

## Enable Rex

Both features are off in an existing checkout until you enable them. A fresh
install turns both on. The flags live in `local/host.toml`:

```toml
tailscale = true
rex = true
```

Run one command on the host that will serve Rex:

```sh
anix rex enable
```

The command writes `rex = true` and switches the host. On Linux it starts the
shared `rex.service` as your user. On the Mac it installs the app, opens it,
and repairs tsnet. Run `anix tailscale enable` when the host node is still off.
That command writes `tailscale = true`, switches the host, and enrolls the host
node. On WSL it also installs or renames the Windows node `apc` when Tailscale
is present, or prints how to sign in.

`anix install --no-tailscale` leaves both features off. It also skips the Mac
preparation, because a Mac without the host node cannot mount the NFS share.
Use it only for CI or a scratch machine.

## Linux

The Linux server runs as your Linux user in the `rex` group. Its socket is
`/run/rex/server.sock`, its state is in `/var/lib/rex`, and its config is
`/etc/rex/init.lua`. Add yourself to `rex` and `systemd-journal` if another
account will use the CLI, then log out and back in.

```sh
anix rex status
anix rex endpoint
anix rex hosts check
```

`anix rex hosts check` asks the Rex server to test the listed hosts. It needs
the host Tailscale node for the MagicDNS suffix, but the probe goes through
Rex. The built-in endpoint is `https://anix-rex.<tailnet>.ts.net`. The CLI
prints the exact URL from the server, so use that rather than guessing the
suffix.

A host switch restarts `rex.service` and ends its sessions. Change the config
without a restart when the server is already running:

```sh
anix rex config check
anix rex config reload
```

## macOS

The Mac app is the server. `programs.rex` writes `~/.config/rex/init.lua`, and
two user LaunchAgents open the app at login and retry a failed enrollment every
five minutes. The app uses its built-in Tailscale node; the host node stays
independent.

On Apple silicon the CLI is the pinned preview package. On Intel it uses the
universal helper inside the app bundle. Sparkle can update the app; activation
only installs a missing or older bundle and never downgrades a newer one.

`anix mac` preserves the Mac's `local/host.toml` and `local/rex-enrol.json`
across the checkout swap; the enrolment lock is recreated on demand. After the
first switch it brings up the host node, then runs the Rex login repair. A
fresh `anix install` on the Mac does the same after its switch. If the personal
age key is missing, the Mac falls back to GUI login and the CLI reports an
action.

The first enrollment reads `tailscale-authkey` from `local/secrets/secrets.yaml`.
The same reusable key serves the host node and the Rex node, so create it as a
reusable key. If it cannot read the key, sign in through **Rex → Settings →
Server → Tailscale** or **Tailscale** in the menu bar. The CLI reports
`needs_login` instead of claiming success.

## Commands

- `anix rex status` reports the server and the built-in tsnet state. `--json`
  prints the raw status.
- `anix rex endpoint` prints the verified HTTPS URL. When the app server is
  down it may print a host-node fallback and exit 3.
- `anix rex doctor` checks the app, tsnet, groups, LaunchAgents, and host node.
- `anix rex repair` makes one repair attempt and runs the OpenCode skill setup.
  `--login` and `--retry` are for the Mac LaunchAgents; run them only on the
  Mac.
- `anix rex start`, `anix rex stop`, and `anix rex restart` control the server.
  On the Mac they open or quit the app as well.
- `anix rex logs` reads the server log. `--follow` keeps it open. On Linux it
  needs the `systemd-journal` group; log out and back in after the first switch.
- `anix rex hosts` prints the Rex CLI host list. `anix rex hosts check` tests
  the listed hosts.
- `anix rex disable` writes `rex = false`, removes the enrollment record, and
  on macOS unloads both LaunchAgents. The app and its running listener stay
  until you quit Rex; a switch removes the plists.
- `anix tailscale status` reports the host node, MagicDNS, the built-in Rex
  URL, and the Windows node `apc`. `--json` prints the same data.
- `anix tailscale key` sets or rotates the sops `tailscale-authkey`; run it on
  Linux, not a Mac.
- `anix tailscale disable` writes `tailscale = false` only. It does not
  uninstall Tailscale or stop Rex.

## OpenCode

Anix installs the first-party OpenCode modules with the home configuration.
`rex-resume` lets OpenCode resume inside Rex, and `rex-status` reports only the
done and error states. OpenCode's native working and blocked states remain the
source of truth. No extra setup is needed.

## Limits

Host Tailscale is how the Mac reaches the NFS share and SSH. Disabling it while
your SSH session runs over the tailnet can lock you out; disconnect first or
keep a local session. On WSL, `anix tailscale enable` may update `.wslconfig`
for NAT networking and DNS tunneling, then exit 3 so you can run `wsl
--shutdown` from Windows. Rerun the command after the shutdown.

Rex and host Tailscale are independent. `anix rex disable` leaves the host node
alone. `anix tailscale disable` leaves the Rex tsnet node alone. Rex still
works with host Tailscale off, but `anix rex doctor` warns because SSH, NFS,
and the host fallback need it.

## Troubleshoot

`anix doctor` exits 0 when healthy, 1 on a failure, and 3 when a person must
act. `anix rex status` uses 1 when an enabled server is down and 3 when the
next step is yours. A `needs_login` or `needs_machine_approval` state is an
action, not a server failure.

If `anix rex status` says the socket is missing on Linux, check the service and
your groups:

```sh
systemctl status rex.service
journalctl -u rex.service
```

If the Mac app is running but tsnet is disabled, open **Rex → Settings → Server
→ Tailscale** and turn on **Serve over Tailscale**. Keep **Allow tailnet
members** off. If the app is older than the pinned build, quit it and run
`anix rebuild` or `anix rex repair`.

[Reference](reference.md) lists every flag and exit code. [How it works](how-it-works.md)
explains the service, tsnet, and OpenCode hooks.
