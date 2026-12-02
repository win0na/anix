# Migration

Moves an existing Ubuntu WSL install to NixOS-WSL with an encrypted backup. Run it inside Ubuntu WSL as your user, not root.

## Before you start

- The Ubuntu distribution is registered and starts
- `local/anix.toml` exists and matches the current user
- About twice the size of `~` free on the Windows drive
- `anix interop` reports elevated; see [Install](install.md#over-ssh)

## Run it

```sh
anix install --migrate
```

Without `--migrate`, `anix install` imports NixOS beside Ubuntu and leaves
Ubuntu as it is; there is no separate fresh flag. With it, the command prints
a plan first, then:

1. Exports Ubuntu to `%USERPROFILE%\anix-ubuntu-backup.tar.age`, encrypted with the personal age key
2. Imports the pinned NixOS-WSL image as `NixOS`
3. Copies the checkout, keys, and project directories into NixOS
4. Runs a first switch as root when the user is missing, then `anix install` in tmux `anix-install`

Attach inside NixOS with `tmux attach -t anix-install`; from Windows, use
`wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`.
`anix install --migrate` prints the same command with your user.

The firewall rule, interop block, keep-alive task, and `tssh` come from `anix install`.

## Without the backup

The export needs about twice the distro size in free space. When that is not
available, run `anix install` without `--migrate`: it imports NixOS beside
Ubuntu and copies the checkout, `local/`, and your keys. Projects stay where
they are; copy what you need, then remove Ubuntu.

`--migrate` is the only path that writes an export.

## After it finishes

```sh
wsl -d NixOS
anix doctor
```

Ubuntu is kept. Unregister it once the NixOS install is working;
`anix install --migrate` prints the exact distribution name:

```powershell
wsl --unregister Ubuntu
```

## If it stops

The export is not resumable. Rerun `anix install --migrate`; a completed backup
is reused, and an interrupted export starts over. The encrypted export stays
until you delete it.
