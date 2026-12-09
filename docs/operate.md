# Operate

Run these from the checkout at `~/.config/anix`. Flags and exit codes are in
[Reference](reference.md). The behavior behind each command is in
[How it works](how-it-works.md). Rex endpoints and host Tailscale are in
[Rex](rex.md).

## Rebuild

- `anix rebuild` switches the current host.
- `anix rebuild amac` switches the Mac over SSH from anix.
- On the Mac, `anix rebuild anix` syncs this checkout to anix over SSH,
  excluding `local/`, `.git`, `result*`, `target`, and `node_modules`. It then
  runs `nixos-rebuild switch` on anix. The anix checkout's `local/` is not
  overwritten.
- `anix rebuild --update` updates every flake input to its latest revision,
  nixpkgs included, then rebuilds.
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
- The build directory is `/var/lib/anix-build` and `TMPDIR` is
  `/var/lib/anix-tmp`. `anix rebuild` creates both when they are missing.
- An Intel Mac cannot build `aarch64-darwin`. Apple silicon builds
  `x86_64-darwin` only under Rosetta.

## iOS

- `anix ios <PROJECT> <SCHEME> <DEVICE_UDID>` builds the app and installs it on
  that device.
- `--build-only` stops after the build and needs no UDID.
- `--configuration NAME` picks the Xcode configuration. The default is
  `Release`.
- From anix, `<PROJECT>` names a directory under the shared root. The build
  runs on the Mac over SSH.

## Services

- Log in once with
  `VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github`. On
  Linux the `code-tunnel` service starts when `~/.vscode/cli/token.json`
  exists; on the Mac the launchd agent starts at login.
- `systemctl status code-tunnel` shows the state on Linux.
- `anix mac screen-sharing` reports Screen Sharing on port 5900. `--enable`
  turns it on and `--disable` turns it off.

## apw

apw runs on Linux only.

- `anix apw install` builds the pinned binary at `~/.local/bin/apw`.
- `anix apw login` signs in to Apple Passwords.
- `anix apw backup` compares the stored `anix-sops-age-key` with the local age
  key.
- `anix apw secret set anix-sops-age-key --value-stdin` stores a new copy of the
  key.
- `APW_BIN` selects another binary.

## Secrets

- Add the value to `local/secrets/secrets.yaml` with `sops --config local/.sops.yaml local/secrets/secrets.yaml`.
- Declare it under `sops.secrets` in the host's `sops.nix`, then rebuild.

## Doctor

- `anix doctor` checks this machine.
- `anix doctor amac` names the host you expect. A machine that looks like
  another host is a warning.
- `--json` prints the report as JSON.
- Exit 0 means every check passed. Exit 1 means a check failed. Exit 3 means you
  have to act first.

Next, use [Troubleshooting](troubleshooting.md) when a command stops.
