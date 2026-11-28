# Remote desktop

This page turns on Screen Sharing on amac and connects to it from Rootshell on
iOS or iPadOS. After it, the Mac's desktop is reachable over the tailnet
without standing in front of it.

## Before you start

- SSH to `winona@amac` works. `scripts/mac-screen-sharing` tries the builder
  key first, then `~/.ssh/imc_mac`, then your ssh config.
- You can enter the Mac's admin password once. The enable step runs `sudo`.
- The Mac is on AC power with the lid open. `pmset` sleeps on battery, and a
  sleeping Mac drops the session.
- The Mac runs macOS 26.7.3 on a MacBookPro16,1, reachable at `amac` and
  `100.122.248.9`.

## Enable Screen Sharing

`scripts/bootstrap-mac-remote` enables this service as part of the Mac
install. Use this section when you want to turn it on separately.

From a checkout on anix, or any host that reaches `amac`:

```sh
scripts/mac-screen-sharing --enable
```

The script logs in, runs the privileged commands, and waits for port 5900:

```sh
sudo launchctl enable system/com.apple.screensharing
sudo launchctl bootstrap system /System/Library/LaunchDaemons/com.apple.screensharing.plist
```

`scripts/mac-screen-sharing --check` reports the same state without changing
anything:

```text
system   macOS 26.7.3 (MacBookPro16,1)
service  loaded
address  127.0.0.1:5900 listening
```

`--host`, `--user`, and `--key` point the script at another Mac or SSH
identity.

If port 5900 stays closed, the script prints the Remote Management variant.
It grants every local account control of the screen, so use it only when the
launchctl method fails.

## Connect from Rootshell

In Rootshell, sign in under **Settings > VPN > Tailscale**, or keep the Tailscale
app connected. Screen Sharing reaches the tailnet either way.

Add a Screen Sharing connection:

| Field | Value |
| --- | --- |
| Host | `amac` |
| User | `winona` |
| Password | the macOS login password |
| Mode | High Performance |

High Performance sends HEVC over UDP and adapts to the network. Rootshell warns
before starting it over cellular; choose Standard there. Standard uses RFB over
TCP and can also tunnel through an SSH or tssh jump host, which keeps port 5900
off the network if you prefer.

The Mac drives its built-in display at 3072x1920. **Match Client** is a Standard
mode option that asks the Mac for a virtual display sized to the pane. It needs
a compatible Mac; leave it off if the picture breaks up on this Intel model.

## Turn it off

```sh
scripts/mac-screen-sharing --disable
```

## Reboots

Before the Mac bootstrap, FileVault is on. A reboot stops at the disk
password, and neither SSH nor Screen Sharing answers until someone unlocks
the Mac. Do not reboot it remotely.

`scripts/bootstrap-mac-remote` can disable FileVault after asking, then set
auto-login from `mac-login-password`. With FileVault off and auto-login
verified, a reboot returns to the desktop and SSH comes back without anyone
in front of the Mac. If FileVault is off but auto-login is not verified, SSH
and Screen Sharing answer at the login window; log in through Screen Sharing.

## After the flake

`hosts/amac/default.nix` enables the service on every switch, so a macOS update
that clears the launchd override does not take the remote desktop away. The
first switch still runs through `scripts/bootstrap-mac-remote`, which also
enables Screen Sharing, disables FileVault with consent, and verifies
auto-login before it starts.

## Exposure

Port 5900 listens on every interface, including the LAN at `192.168.1.200`, and
the Mac has no application firewall. Tailscale ACLs are the only restriction on
the tailnet side. Add a pf rule if the LAN is not trusted.
