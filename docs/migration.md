# Migration

Moves an existing Ubuntu WSL install to NixOS-WSL with an encrypted backup. Run it inside Ubuntu WSL as your user, not root.

## Before you start

- The Ubuntu distribution is registered and starts
- `local/anix.toml` exists and matches the current user
- About twice the size of `~` free on the Windows drive
- `anix interop` reports elevated; see [Install](install.md#over-ssh)

## Run it

```sh
anix migrate
```

The command prints a plan first. Then it:

1. Exports Ubuntu to `%USERPROFILE%\anix-ubuntu-backup.tar.age`, encrypted with the personal age key
2. Imports the pinned NixOS-WSL image as `NixOS`
3. Runs the Windows helper for the firewall rule; it also rewrites
   `%USERPROFILE%\.wslconfig` (memory, CPU, swap, mirrored networking) and
   backs up the old file, because `-Yes` skips the prompt
4. Copies the checkout, keys, and project directories into NixOS
5. Starts `anix install` in a tmux session named `anix-install`

Attach inside NixOS with `tmux attach -t anix-install`; from Windows, use
`wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`.
`anix migrate` prints the same command with your user.

## Without the backup

The export needs about twice the distro size in free space. When that is not available, `anix install --fresh` imports NixOS beside Ubuntu and copies the checkout, `local/`, and your keys. Projects stay where they are; copy what you need, then remove Ubuntu.

`scripts/install` passes `--fresh` on WSL for this reason. `anix migrate` is the only command that writes an export.

## After it finishes

```sh
wsl -d NixOS
anix doctor
```

Ubuntu is kept. Unregister it once the NixOS install is working; `anix migrate`
prints the exact distribution name:

```powershell
wsl --unregister Ubuntu
```

## If it stops

The export is not resumable. Rerun `anix migrate`; a completed backup is reused,
and an interrupted export starts over. The encrypted export stays until you
delete it.
