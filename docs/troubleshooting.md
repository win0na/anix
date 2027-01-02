# Troubleshooting

[Reference](reference.md) has flags and exit codes. [How it works](how-it-works.md)
explains the mechanism.

## `nix is not on PATH`
The bootstrap could not find Nix. Rerun `installer/bootstrap.sh`, or add
`/nix/var/nix/profiles/default/bin` or `~/.nix-profile/bin` to `PATH`.

## `/etc/anix is missing; host is not configured`
The host has no managed configuration. Install anix or convert an existing
NixOS host. For a test tree, set `ANIX_CONFIG_DIR` to a directory with
`hosts/<host>.nix`.

## `confirmation required ...; pass --yes`
The command changes configuration. Rerun in a TTY, or pass `--yes`. Use
`--dry-run` to preview.

## `git identity is not configured`
Host changes commit to `/etc/anix`. Set `user.name` and `user.email` there, then
rerun. A missing repository needs initialization or reinstall.

## `unknown profile` or `unknown feature`
Use a current name. Profiles are `base`, `desktop`, `remote-desktop`, `dev`, and
`t2`. Features are `gaming` and `recovery`.

## `gaming requires the desktop profile`
Enable `desktop` first with `anix profile add desktop --yes`, or remove `gaming`.

## `Windows coexistence requires the recovery feature`
Enable `recovery`, or set `anix.features.recovery.enable = true` in the host file.

## `nix eval failed` or `rendered host file failed nix eval validation`
The host file or a module does not evaluate. Read the error, check
`/etc/anix/hosts/<host>.nix` and `flake.lock`, then fix the first error.

## `nixos-rebuild not found in PATH`
Lifecycle commands require a NixOS host with `nixos-rebuild`.

## `sshd service is not active`
`anix doctor` warns because remote access is unavailable. Check
`systemctl status sshd` and TCP 22 on `tailscale0`. SSH is tailnet-only; connect
through Tailscale.

## `tailscaled service is not active`
Start the service and authenticate the node. The base profile runs Tailscale
unless `anix.tailscale.authMode = "windows-host"`. For an auth key, check the key
file and permissions. A login URL needs a console or SSH session.

## `not implemented in this scaffold`
The command is in help but not implemented. It exits 2. Use an implemented
command. [Reference](reference.md) marks scaffold commands.

## WSL2 and systemd errors
- `WSL2 is required`: run `wsl --set-version <DISTRO> 2` and rerun the bootstrap.
- `systemd is not running`: add `[boot]` and `systemd=true` to `/etc/wsl.conf`,
  run `wsl --shutdown`, and restart the distro.
- `error: enabled, not elevated`: start an elevated terminal or run
  `gsudo wsl -d <DISTRO>`. Over SSH, run `gsudo cache on` on Windows first.
- `error: interop is enabled, but powershell.exe is not reachable`: add
  `[interop]`, `enabled=true`, and `appendWindowsPath=false` to
  `%USERPROFILE%\.wslconfig`, then run `wsl --shutdown`.
- Exit 3 means `.wslconfig` needs a change: run `wsl --shutdown`, restart the
  distro, and rerun.

## Secrets errors
If `sops config ... does not exist` appears, run `anix secrets init`. `edit`,
`add-host`, and `remove-host` need that store and `sops` or `age-keygen` on
PATH. Unsupported `.sops.yaml` forms are refused unchanged.
`recovery key already exists` means pass `--force` to rotate with confirmation.

When unset, the CLI sets `SOPS_AGE_KEY_FILE` to
`/var/lib/anix/secrets/age.key`. If decryption fails, check that key and its
recipient in `/etc/anix/.sops.yaml`; restore from backup if lost. The recovery
key is not yet a sops recipient.

## Desktop errors
`host ... does not enable the remote-desktop profile` means add the profile and
switch. `web password is missing` clears with `anix desktop password --rotate`.
Pair in the web console at `https://<host>:47992/` (HTTPS).

## `hardware detect supports x86_64 Linux only`
Run `anix hardware detect` only on x86_64 Linux.

## Initrd remote unlock
When planned initrd remote unlock is enabled, wait for retries and use the
passphrase prompt if it fails. Check the Wi-Fi PSK, Tailscale auth
key, authorized initrd keys, and `/boot/efi/anix/recovery.conf`. The default SSH
port is 4597. On T2 hosts without TPM2, treat the ESP copy as plaintext and keep
it root-only.

## Windows staging
If `stage.ps1` refuses to run, an existing journal needs `-Reset`. Use
`-Reset -ForceRollback` to remove NixOS boot entries and restore Windows.
BitLocker fails closed on unknown or in-progress states; resolve the state and
retry. Run `-DryRun` to inspect the plan.

## Next
[Operate](operate.md) lists daily commands. [Secrets](secrets.md) covers
recovery keys and initrd credentials.
