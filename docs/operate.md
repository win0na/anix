# Operate

Run these from the checkout at `~/.config/anix`. [Reference](reference.md) has
flags and exit codes, [How it works](how-it-works.md) has the behavior behind
each command, and [Rex](rex.md) has Rex endpoints and host Tailscale.

## Rebuild

- `anix rebuild` switches the current host.
- `anix rebuild amac` switches the Mac over SSH from anix.
- On the Mac, `anix rebuild anix` copies this checkout to anix without
  `local/`, `.git`, `result*`, `target`, or `node_modules`, then runs
  `nixos-rebuild switch` there. The anix checkout's `local/` is not overwritten.
- `anix rebuild --update` updates every flake input, nixpkgs included, then
  rebuilds.
- `--update` leaves `flake.lock` modified. Commit it with the change that needs
  the new input.
- `--dry-run` prints each step and changes nothing.

Rebuild both hosts after you change `local/anix.toml` or a shared module.

## Projects and mounts

- `anix projects` lists home directories that contain `.git`.
- `anix projects NAME...` moves each directory under the project root and
  leaves a symlink in the home directory.
- The host exports the project root over NFSv4 on port 2049.
- On the Mac, run `sudo "$(command -v anix)" mount-src` from the checkout. The
  root mounts at `/Users/<MAC_USER>/<basename>`.
- The launchd daemon remounts it and logs to `/var/log/anix-nfs.log`.
- `ANIX_NFS_HOST` and `ANIX_MOUNT_POINT` override the host and mount point.

A relative `projectsDir` lives at `/home/<ANIX_USER>/<name>`. An absolute one
must sit under the anix home or `/mnt/<drive>/<path>`.

## Builds

- Builds for the Mac run on the Mac over `ssh-ng` with `/etc/nix/mac-builder`.
- `anix rebuild` creates `/var/lib/anix-build` for the build directory and
  `/var/lib/anix-tmp` for `TMPDIR` when they are missing.
- An Intel Mac cannot build `aarch64-darwin`. Apple silicon builds
  `x86_64-darwin` only under Rosetta.

## iOS

- `anix ios <PROJECT> <SCHEME> <DEVICE_UDID>` builds the app and installs it on
  that device.
- `--build-only` stops after the build and needs no UDID.
- `--configuration NAME` picks the Xcode configuration. The default is
  `Release`.
- From anix, `<PROJECT>` names a directory under the shared root, and the build
  runs on the Mac over SSH.

## Services

- Log in once with
  `VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github`.
  The `code-tunnel` service starts when `~/.vscode/cli/token.json` exists on
  Linux, and the launchd agent starts it at login on the Mac.
- `systemctl status code-tunnel` shows the state on Linux.
- `anix mac screen-sharing` reports Screen Sharing on port 5900. `--enable`
  turns it on and `--disable` turns it off.

## apw

apw is Linux-only; macOS returns a stub.

- `anix apw install` builds the pinned binary at `~/.local/bin/apw`.
- `anix apw login` signs in to Apple Passwords.
- `anix apw backup` compares the stored `anix-sops-age-key` with the local age
  key.
- `anix apw secret set anix-sops-age-key --value-stdin` stores a new copy of the
  key.
- `APW_BIN` selects another binary.

## Secrets

- Add the value to `local/secrets/secrets.yaml` with
  `sops --config local/.sops.yaml local/secrets/secrets.yaml`.
- Declare it under `sops.secrets` in the host's `sops.nix`, then rebuild.

## Doctor

- `anix doctor` checks this machine.
- `anix doctor amac` names the host you expect. A machine that looks like
  another host is a warning.
- `--json` prints the report as JSON.
- Exit 0 means every check passed, 1 means one failed, and 3 means you have to
  act first.

Next, use [Troubleshooting](troubleshooting.md) when a command stops.
