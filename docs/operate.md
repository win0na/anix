# Operate

Commands for a working pair: anix commands on anix, Mac commands on the Mac.
Flags are in [Reference](reference.md).

## Install and update

Rerun `anix install` to update: it fast-forwards a clean checkout, asks unless
`--yes`, and switches; `--dry-run` prints the plan. On Ubuntu WSL, `--migrate`
encrypts that backup and imports NixOS; its tmux install runs `--yes`.
`install.status` holds the result, nonzero on failure. A rerun is idempotent,
keeping `local/anix.toml` and a non-empty NixOS `authorized_keys`.
On NixOS-WSL it runs `Interop`, `Firewall`, `KeepAlive`, and `Tssh` through the
staged script; failures warn; rerun as administrator with `-Action KeepAlive
-User <LOGIN>`. `[interop]` keeps `appendWindowsPath=false`; when the block changed,
`Interop` and the CLI extras print `run wsl --shutdown from Windows to apply
[interop]`, and the install asks before shutting down (`-Yes` consents; redirected
input fails). `--fix` restarts under gsudo,
or prints the manual block and exits 1.

## Connecting

`tssh` (`trzsz-ssh`) is the preferred client. Home Manager installs
it; Windows uses `winget install trzsz.tssh`. Profiles: anix
`winona@anix` 4597 (tsshd/UDP), APC `winni@apc` 3695 (SSH), amac
`winona@amac` 22 (tsshd/UDP). tsshd starts per SSH login; keep tssh-only options
in `~/.ssh/password`, not `~/.ssh/config`; use `ssh` for scripts and builds.

## Rebuild

```sh
anix rebuild          # current host
anix rebuild amac     # from anix, over ssh
nix flake update      # then rebuild both
```

Rebuild both after changing `local/anix.toml` or a shared module. `anix` follows
`nixos-unstable`, `amac` nixpkgs 26.05; `flake.lock` pins both.

## Projects and builds

anix exports `<PROJECT_DIR>` over NFSv4. A relative root lives at
`/home/<ANIX_USER>/<PROJECT_DIR>`; an absolute one under the anix home or `/mnt/<drive>/<path>`;
hidden segments and names such as `Downloads` are rejected.

The Mac mounts at `/Users/<MAC_USER>/<basename>`. A launchd daemon runs
`anix mount-src` every five minutes, logging to `/var/log/anix-nfs.log`. Mount with
`sudo ANIX_ROOT=<checkout> <path-to-anix> mount-src`; `anix projects` moves home there
and leaves a symlink. `nix.distributedBuilds` uses amac as the only builder over
`ssh-ng` with `/etc/nix/mac-builder`. Intel cannot build `aarch64-darwin`;
Apple silicon builds `x86_64-darwin` only under Rosetta.

`anix ios <PROJECT> <SCHEME> [DEVICE_UDID] [--build-only] [--configuration NAME]`
builds an iOS app. `<PROJECT>` is a Mac path or a shared-root name; from anix it
builds over `ssh amac`, with derived data in `/tmp`, not NFS.

## Secrets

| File | Purpose |
| --- | --- |
| `~/.config/sops/age/keys.txt` | personal age key |
| `~/.ssh/mac-builder` | host-to-host builder key |
| `~/.ssh/mac-builder.pub` | derived with `ssh-keygen -y`; back it up too |
| `local/secrets/secrets.yaml` | encrypted values, gitignored like `local/` |
| `local/.sops.yaml` | public recipients and creation rules |

`secrets.yaml` holds `mac-builder-key`, `cachix-token`, and
`mac-login-password`; the last is the Mac `sudo` and auto-login password; use
`sops local/secrets/secrets.yaml`.

Declare a new value under `sops.secrets` in the host's `sops.nix`, then rebuild;
`sops --config local/.sops.yaml updatekeys -y local/secrets/secrets.yaml`
replaces recipients. Keep an optional recovery key's private half offline and
select it with `SOPS_AGE_KEY_FILE`.

## Mac access

Screen Sharing is on port 5900; `anix mac screen-sharing`
reports state, `--enable` asks for the admin password, and `--disable` turns it off.
Point Rootshell's client at `<MAC_HOST>` as `<MAC_USER>`.

Activation disables sleep and hibernation, wakes on network, and restarts after
power failure; a macOS update resets these, and the next switch restores them.

## Services

The `code-tunnel` service starts when `~/.vscode/cli/token.json` exists. Log in:
`VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github`.
Named `anix`, it installs `extensions-remote.txt`.

Apple Passwords is Linux only: `anix apw install`, then `anix apw login`;
`anix apw sync` pushes the personal key. The binary needs `glibc`,
`libdbus-1`, `libgcc_s`, and `libsystemd`; `APW_BIN` selects another binary.

## Smoke

`anix doctor` checks platform, interop, host, checkout, config, user, nix, git,
keys, and secrets. `doctor <host>` names another machine; use
`systemctl status` and `anix mount-src`.
