# Migration

Moves an existing Ubuntu WSL install to NixOS-WSL with an encrypted backup. Run
`install.ps1 -Migrate` from Windows; it stops and exports Ubuntu, then migrates.

## Before you start

- `local/anix.toml` exists and matches the current user
- `anix interop` reports elevated: start the distro from an elevated Windows
  terminal or with `gsudo wsl -d Ubuntu`; see [Install](install.md#over-ssh)

## Run it

```powershell
.\install.ps1 -Migrate
```

A running distro cannot export itself, so Windows does it: `wsl --terminate`,
then `wsl --export` to `%TEMP%\anix-ubuntu-backup.tar`, passed as
`ANIX_BACKUP_TAR` to the migration, which encrypts it; the next
`wsl -d Ubuntu` starts the distro again. The run prints a plan first, then:

1. Encrypts the tar to `%USERPROFILE%\anix-ubuntu-backup.tar.age` with the
   personal age key
2. Imports the pinned image as `NixOS` unless it already exists
3. Copies the checkout including `.git`, the keys, and the project directories,
   keeping an existing checkout and its `local/`
4. Runs a first switch as root when the user is missing, then `anix install` in
   tmux `anix-install`, writing the detached install's exit code to
   `~/.config/anix/install.status`, a gitignored file

Attach with `tmux attach -t anix-install`, or from Windows
`wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`;
the migration prints that command with your user.

Inside Ubuntu, `anix install --migrate` cannot export; give it a tar exported
from Windows (`wsl --terminate Ubuntu`, then
`wsl --export Ubuntu C:\path\anix-ubuntu-backup.tar`) as `ANIX_BACKUP_TAR`,
or it refuses and prints these steps.
`--yes` takes defaults, `--dry-run` prints the plan, and `--no-mac` skips the
Mac. An export needs about twice the distro size in free space. Projects stay
where they are. The firewall rule, `[interop]` with `appendWindowsPath=false`,
the keep-alive task, and `tssh` come from `anix install`.

## After it finishes

`wsl -d NixOS -u USER`, then `anix doctor`. Ubuntu is kept; unregister it once
NixOS works (the migration prints the exact distribution name):

```powershell
wsl --unregister Ubuntu
```

## If it stops

The export is not resumable. Rerun `install.ps1 -Migrate`; a completed backup
is reused, an interrupted export starts over, and the encrypted export stays
until you delete it. A rerun also skips the import, keeps the checkout and its
`local/`, and provisions the login if missing. The transferred `.git` lets the
next `anix install` fast-forward.
