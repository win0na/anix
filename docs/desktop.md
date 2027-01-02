# Desktop

Profiles enable a local Hyprland desktop and a Punktfunk remote desktop on x86_64
NixOS. The remote desktop profile listens on Tailscale only.

## Profiles and features

- `base` is required on every host.
- `desktop` adds the shared Hyprland session.
- `remote-desktop` shares the Hyprland session and adds Punktfunk.
- `dev` enables Rex, OpenCode, REA, ttt, and home packages.
- `t2` adds T2 Mac hardware support; see [T2 Mac](t2.md).

Features are separate booleans. `gaming` requires `desktop`, and `recovery` is
required for Windows coexistence.

## Local desktop

The `desktop` profile installs Hyprland with UWSM, `xdg-desktop-portal-hyprland`,
`xdg-desktop-portal-gtk`, PipeWire with PulseAudio and 32-bit ALSA support, and
greetd. A desktop-only host shows a greetd prompt unless
`anix.desktop.autologin = true` sets autologin.

```sh
anix profile add desktop --yes
anix switch
```

## Remote desktop

The `remote-desktop` profile enables Punktfunk host, web, and scripting with
GameStream off and `gamescopeHdr = true`. The firewall allows these Punktfunk
ports only on `tailscale0`: TCP 47990 (host management API), 47992 (web console,
HTTPS), and 47993 (plugin origin), plus UDP 9777, 9778, and 5353. The web console
binds on all interfaces behind that firewall. Keep Tailscale
connected; this profile is not a LAN remote desktop.

Remote desktop hosts autologin by default. Set `anix.desktop.autologin = false`
to override it. The profile uses the Hyprland session and enables HDR through
`gamescopeHdr`; fall back to SDR when HDR output fails.

```sh
anix profile add remote-desktop --yes
anix switch
```

### Desktop commands

These commands require the `remote-desktop` profile.

- `anix desktop status` checks the user services `punktfunk-host.service` and
  `punktfunk-web.service` and reports the web password file.
- `anix desktop web` prints the bind address, console URLs, allowed ports, and
  `punktfunk-web.service` state.
- `anix desktop pair` reports web-console pairing guidance at
  `https://<host>:47992/`; it does not run a local pairing helper or print codes.
- `anix desktop password` reports whether `~/.config/punktfunk/web-password`
  exists and its mode. With `--rotate` it writes `PUNKTFUNK_UI_PASSWORD=<value>`
  to that file with mode 0600, restarts `punktfunk-web.service`, and never
  prints the value. `--yes` skips the prompt; `--dry-run` previews the change.

Storing the web password in sops is planned; see [Secrets](secrets.md).

## Gaming

`anix feature enable gaming` currently enables Steam, GameMode, and Heronite and
requires the `desktop` profile. The wider gaming stack and session integration
are planned.

## Next

[Reference](reference.md) lists CLI commands. [Troubleshooting](troubleshooting.md)
covers failed switches and desktop startup.
