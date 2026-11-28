# Operate

Daily commands for a working pair. Run anix commands on anix and Mac commands
on the Mac, unless a step says otherwise.

## Rebuild

```sh
scripts/rebuild          # current host
scripts/rebuild amac     # from anix, over ssh
```

The script picks `anix` on Linux and `amac` on macOS. Rebuild both hosts after
changing `users.nix` or a Home Manager module they share.

## Update

```sh
nix flake update
scripts/rebuild
scripts/rebuild amac
```

`flake.lock` is committed, so both hosts build the same inputs. anix follows
`nixos-unstable`; amac follows `nixpkgs` 26.05 and its matching Home Manager and
sops-nix inputs.

## Projects and NFS

anix exports the project root over NFSv4 to the tailnet. A relative
`<PROJECT_DIR>` lives at `/home/<ANIX_USER>/<PROJECT_DIR>`; an absolute one
must be under the anix home or `/mnt/<name>`, excluding `/mnt/wsl` and
`/mnt/wslg`. Hidden segments and protected names such as `Downloads` or
`Library` are rejected.

The Mac mounts the export at `/Users/<MAC_USER>/<basename>`. A launchd daemon
runs `scripts/mount-src` at load and every five minutes. Its log is
`/var/log/anix-nfs.log`.

```sh
sudo scripts/mount-src   # mount now
```

To move projects that still live directly under the home directory, run
`scripts/migrate-projects.sh` on anix. With no names it lists candidates and
exits 1; pass names to move them and leave a symlink at the old path.

## Remote builds

`nix.distributedBuilds` is on, with amac as the only builder. A Darwin
derivation requested on anix is sent over `ssh-ng` with
`/etc/nix/mac-builder`. The Mac serves its own architecture: Intel cannot build
`aarch64-darwin`, and Apple silicon builds `x86_64-darwin` only under Rosetta.

## iOS

```sh
scripts/ios <PROJECT> <SCHEME> [DEVICE_UDID] [--build-only] [--configuration NAME]
```

`<PROJECT>` is an absolute path on the Mac or a name under the shared project
root. From anix the build runs over `ssh amac`; on the Mac it runs locally.
Derived data goes to `/tmp`, not NFS. Automatic signing needs an Apple ID and a
team selected in Xcode.

## Secrets

Four files carry the setup:

| File | Purpose |
| --- | --- |
| `~/.config/sops/age/keys.txt` | personal age key |
| `~/.ssh/mac-builder` | key anix uses to reach the Mac and build on it |
| `secrets/secrets.yaml` | encrypted values, tracked in git |
| `.sops.yaml` | public recipients and creation rules |

`secrets/secrets.yaml` declares three values: `mac-builder-key`,
`cachix-token`, and `mac-login-password`. `mac-login-password` is the Mac's
`sudo` password and auto-login value, so it is a root credential. With
FileVault off and auto-login on, physical access to the Mac can read the
secrets it holds.

Edit the file with:

```sh
sops secrets/secrets.yaml
```

Declare a new value under `sops.secrets` in `hosts/anix/sops.nix` or
`hosts/amac/sops.nix`, then rebuild that host.

To add or replace a host recipient, put its public age key in `.sops.yaml` and
update the data key:

```sh
sops updatekeys -y secrets/secrets.yaml
```

The host's age key comes from its SSH host key:

```sh
ssh-to-age < /etc/ssh/ssh_host_ed25519_key.pub
```

The optional recovery recipient is the way back if the personal key is lost.
Keep its private half offline. To use it, point `SOPS_AGE_KEY_FILE` at the
recovery key before running `sops`.

## Screen sharing

The Mac desktop is reachable through the Screen Sharing service on port 5900.
The activation script enables it, and the Mac bootstrap checks it before the
first switch.

```sh
scripts/mac-screen-sharing           # report state
scripts/mac-screen-sharing --enable  # asks for the Mac admin password
scripts/mac-screen-sharing --disable
```

`--host`, `--user`, and `--key` point the script at another Mac or identity.
Point Rootshell's Screen Sharing client at `<MAC_HOST>` and sign in as
`<MAC_USER>` with the Mac login password. With FileVault off and auto-login
set, the desktop returns after a reboot.

## Power

The Mac stays awake with the lid closed. Activation runs `pmset` with sleep and
hibernation off, wake on network on, and restart after power failure on. A
macOS update can reset these; the next switch restores them. Intel laptops may
reject `disablesleep`; activation warns and continues.

## VS Code tunnel

The `code-tunnel` service on anix starts only when
`~/.vscode/cli/token.json` exists. To create it, log in as the anix user:

```sh
VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github
```

The tunnel is named `anix` and installs the remote extensions listed in
`home/default/editors/extensions-remote.txt`. Desktop VS Code on the Mac reads
the settings and keybindings from the same repository.

## Apple Passwords

Optional, Linux only. `scripts/install-apw` builds apw and installs it to
`~/.local/bin`; `--path DIR` builds from a local checkout and `--force`
replaces an existing install. The binary needs `glibc`, `libdbus-1`,
`libgcc_s`, and `libsystemd` at runtime.

`scripts/apw` wraps it with a stable interface:

```sh
scripts/apw available
scripts/apw backup check
scripts/apw secret get <NAME>
```

Set `APW_MODE=off` to disable the adapter, `APW_MODE=required` to make the
bootstrap stop when apw is unavailable, and `APW_BIN` to use another binary.
The default backup name is `anix-sops-age-key`.

## Smoke

```sh
scripts/smoke anix   # code tunnel, NFS export, Headroom, sshd, tsshd, Mac, apw
scripts/smoke amac   # Homebrew, MacPorts on Intel, NFS mount
```

Both are read-only and print one line per check.
