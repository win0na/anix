# Operate

Commands for a working pair. Run anix commands on anix and Mac commands on the
Mac. Flags are in [Reference](reference.md).

## Connecting

`tssh` (`trzsz-ssh`) is the preferred interactive client. Home Manager installs
it on anix and amac; Windows uses `winget install trzsz.tssh`. Profiles: anix
`winona@anix` 4597 (tsshd/UDP), APC `winni@apc` 3695 (SSH), amac
`winona@amac` 22 (tsshd/UDP). tsshd starts per session over a normal SSH login;
keep `UdpMode yes` and other tssh-only options in `~/.ssh/password`, never in
`~/.ssh/config`. Keep `ssh` for scripts, builds, and `anix mac`.

## Rebuild

```sh
anix rebuild          # current host
anix rebuild amac     # from anix, over ssh
nix flake update      # then rebuild both
```

Rebuild both after changing `local/anix.toml` or a shared Home Manager module.
`anix` follows `nixos-unstable`; `amac` follows nixpkgs 26.05. `flake.lock`
keeps both hosts on the same inputs.

## Projects and builds

anix exports `<PROJECT_DIR>` over NFSv4 to the tailnet. A relative root lives
at `/home/<ANIX_USER>/<PROJECT_DIR>`; an absolute one must sit under the anix
home or `/mnt/<name>`, not `/mnt/wsl`. Hidden segments and names such as
`Downloads` are rejected.

The Mac mounts at `/Users/<MAC_USER>/<basename>`; a launchd daemon runs
`anix mount-src` from the store every five minutes (`StartInterval` 300) with
`WorkingDirectory` and `ANIX_ROOT` set to the checkout, and logs to
`/var/log/anix-nfs.log`. Mount now with `sudo anix mount-src`. `anix projects`
moves projects from the home directory and leaves a symlink.

`nix.distributedBuilds` uses amac as the only builder over `ssh-ng` with
`/etc/nix/mac-builder`. Intel cannot build `aarch64-darwin`; Apple silicon
builds `x86_64-darwin` only under Rosetta.

## iOS

`anix ios <PROJECT> <SCHEME> [DEVICE_UDID] [--build-only] [--configuration NAME]`
builds an iOS app. `<PROJECT>` is a path on the Mac or a name under the shared
root; from anix the build runs over `ssh amac`, and derived data goes to
`/tmp`, not NFS.

## Secrets

| File | Purpose |
| --- | --- |
| `~/.config/sops/age/keys.txt` | personal age key |
| `~/.ssh/mac-builder` | key anix uses to reach and build on the Mac |
| `local/secrets/secrets.yaml` | encrypted values, gitignored like `local/` |
| `local/.sops.yaml` | public recipients and creation rules |

`secrets.yaml` holds `mac-builder-key`, `cachix-token`, and
`mac-login-password`; the last is the Mac `sudo` and auto-login password. Edit
with `sops local/secrets/secrets.yaml`.

Declare a new value under `sops.secrets` in the host's `sops.nix`, then
rebuild. `sops --config local/.sops.yaml updatekeys -y local/secrets/secrets.yaml`
replaces recipients.

An optional recovery recipient is the way back if the personal key is lost;
keep its private half offline and select it with `SOPS_AGE_KEY_FILE`.

## Mac access

The Mac desktop is Screen Sharing on port 5900. `anix mac screen-sharing`
reports state; `--enable` asks for the Mac admin password and `--disable`
turns it off. Point Rootshell's client at `<MAC_HOST>` as `<MAC_USER>`.

Activation sets `pmset` sleep and hibernation off, wake on network on, and
restart after power failure on. A macOS update can reset these; the next
switch restores them.

## VS Code tunnel

The `code-tunnel` service starts when `~/.vscode/cli/token.json` exists. Log in
with `VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github`.
The tunnel is named `anix` and installs `extensions-remote.txt`.

## Apple Passwords

Linux only. Install with `anix apw install`, then create the personal key and
sign in with `anix apw login`; `anix apw sync` pushes it. The binary needs
`glibc`, `libdbus-1`, `libgcc_s`, and `libsystemd`.

`APW_BIN` selects another binary.

## Smoke

`anix doctor` checks platform, interop, host, checkout, config, user, nix, git,
age key, and secrets. `doctor <host>` only names a different machine; use
`systemctl status` and `anix mount-src` for services and the mount.
