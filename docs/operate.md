# Operate

Commands for a working pair. Run anix commands on anix and Mac commands on the
Mac.

## Rebuild

```sh
scripts/rebuild          # current host
scripts/rebuild amac     # from anix, over ssh
```

Picks `anix` on Linux and `amac` on macOS. Rebuild both after changing
`users.nix` or a shared Home Manager module.

## Update

```sh
nix flake update
scripts/rebuild
scripts/rebuild amac
```

`flake.lock` keeps both hosts on the same inputs. anix follows
`nixos-unstable`; amac follows `nixpkgs` 26.05 with its matching Home Manager
and sops-nix inputs.

## Projects and NFS

anix exports `<PROJECT_DIR>` over NFSv4 to the tailnet. A relative root lives
at `/home/<ANIX_USER>/<PROJECT_DIR>`; an absolute one must sit under the anix
home or `/mnt/<name>`, not `/mnt/wsl` or `/mnt/wslg`. Hidden segments and
protected names such as `Downloads` or `Library` are rejected.

The Mac mounts at `/Users/<MAC_USER>/<basename>`. A launchd daemon runs
`scripts/mount-src` at load and every five minutes; its log is
`/var/log/anix-nfs.log`.

```sh
sudo scripts/mount-src   # mount now
```

`scripts/migrate-projects.sh` moves projects from the home directory and
leaves a symlink at the old path. No names lists candidates and exits 1; pass
names to move them.

## Remote builds

`nix.distributedBuilds` is on, with amac as the only builder. A Darwin
derivation requested on anix goes over `ssh-ng` with `/etc/nix/mac-builder`.
The Mac serves its own architecture: Intel cannot build `aarch64-darwin`, and
Apple silicon builds `x86_64-darwin` only under Rosetta.

## iOS

```sh
scripts/ios <PROJECT> <SCHEME> [DEVICE_UDID] [--build-only] [--configuration NAME]
```

`<PROJECT>` is an absolute path on the Mac or a name under the shared project
root. From anix the build runs over `ssh amac`; on the Mac it runs locally.
Derived data goes to `/tmp`, not NFS. Automatic signing needs an Apple ID and a
team selected in Xcode.

## Secrets

| File | Purpose |
| --- | --- |
| `~/.config/sops/age/keys.txt` | personal age key |
| `~/.ssh/mac-builder` | key anix uses to reach and build on the Mac |
| `secrets/secrets.yaml` | encrypted values, tracked in git |
| `.sops.yaml` | public recipients and creation rules |

`secrets/secrets.yaml` holds `mac-builder-key`, `cachix-token`, and
`mac-login-password`. The last is the Mac `sudo` password and auto-login
value, so it is a root credential. With FileVault off and auto-login on,
physical access to the Mac can read it.

```sh
sops secrets/secrets.yaml
```

Declare a new value under `sops.secrets` in the host's `sops.nix`, then rebuild
that host. To add or replace a host recipient:

```sh
sops updatekeys -y secrets/secrets.yaml
```

The host age key comes from its SSH host key:

```sh
ssh-to-age < /etc/ssh/ssh_host_ed25519_key.pub
```

The optional recovery recipient is the way back if the personal key is lost;
keep its private half offline. Point `SOPS_AGE_KEY_FILE` at it before running
`sops`.

## Screen sharing

The Mac desktop is the Screen Sharing service on port 5900. Activation enables
it, and the Mac bootstrap checks it before the first switch.

```sh
scripts/mac-screen-sharing           # report state
scripts/mac-screen-sharing --enable  # asks for the Mac admin password
scripts/mac-screen-sharing --disable
```

`--host`, `--user`, and `--key` point elsewhere. Point Rootshell's Screen
Sharing client at `<MAC_HOST>` and sign in as `<MAC_USER>` with the Mac login
password. With FileVault off and auto-login set, the desktop returns after a
reboot.

## Power

The Mac stays awake with the lid closed. Activation sets `pmset` sleep and
hibernation off, wake on network on, and restart after power failure on. A
macOS update can reset these; the next switch restores them. Intel laptops may
reject `disablesleep`; activation warns and continues.

## VS Code tunnel

The `code-tunnel` service starts only when `~/.vscode/cli/token.json` exists.
Log in as the anix user:

```sh
VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github
```

The tunnel is named `anix` and installs the remote extensions in
`home/default/editors/extensions-remote.txt`. Desktop VS Code on the Mac reads
the settings and keybindings from the same repository.

## Apple Passwords

Linux only, installed by the anix bootstrap. It builds apw with
`scripts/install-apw` before it creates the personal key, then offers `apw
login` and `apw sync` after the switch and backs up the key. `--path DIR`
installs from a local checkout, and `--force` rebuilds an existing install.
The binary needs `glibc`, `libdbus-1`, `libgcc_s`, and `libsystemd` at runtime.

```sh
scripts/apw available
scripts/apw backup check
scripts/apw secret get <NAME>
```

`APW_MODE=off` skips both the install and the sign-in, `APW_MODE=required`
stops the bootstrap when apw is unavailable or the sign-in cannot run, and
`APW_BIN` selects another binary. The default backup name is
`anix-sops-age-key`.

## Smoke

```sh
scripts/smoke anix   # code tunnel, NFS export, Headroom, sshd, tsshd, Mac, apw
scripts/smoke amac   # Homebrew, MacPorts on Intel, NFS mount
```

Read-only; one line per check.
