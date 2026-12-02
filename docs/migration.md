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

A running distro cannot export itself. `-Migrate` terminates Ubuntu, exports it to
`%TEMP%\anix-ubuntu-backup.tar`, passes `ANIX_BACKUP_TAR` to the inner install,
and removes that tar only after a successful inner run. The CLI encrypts it with
age; it never deletes a supplied tar, and reuses a non-empty `.age` instead of re-exporting.

1. Encrypts the tar to `%USERPROFILE%\anix-ubuntu-backup.tar.age` with the personal age key
2. Imports the pinned image as `NixOS` unless it already exists
3. Copies the checkout including `.git`, the keys, and the project directories,
   keeping an existing checkout and its `local/`; originals stay until unregister
4. Runs a first switch as root when the user is missing, then `anix install` in
   tmux `anix-install` with `--yes`, so it never re-prompts. It writes the inner
   exit code to `~/.config/anix/install.status`: numeric at the end, and nonzero
   when the install failed

Attach with `tmux attach -t anix-install`, or from Windows
`wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`; the migration prints it.

Inside Ubuntu, `anix install --migrate` cannot export. Export a tar from
Windows (`wsl --terminate Ubuntu`, then
`wsl --export Ubuntu C:\path\anix-ubuntu-backup.tar`), set `ANIX_BACKUP_TAR` to
it, and rerun `anix install --migrate` or answer the prompt. The prompt appears
only when that variable is set; without it the run refuses and prints these
steps. `--yes` takes defaults and `--no-mac` skips the Mac. The export needs
room for the tar and the encrypted copy, about twice the distro size. The firewall
rule, `[interop]` with `appendWindowsPath=false`, the keep-alive task, and `tssh`
come from `anix install`.

## After it finishes

`wsl -d NixOS -u USER`, then `anix doctor`. Ubuntu is kept; its projects are now
copied, and unregistering deletes them, so wait until NixOS works (the migration prints the name):

```powershell
wsl --unregister Ubuntu
```

## If it stops

The export is not resumable. Rerun `install.ps1 -Migrate`; a completed backup is
reused, an interrupted export starts over, and the encrypted export stays until
you delete it. A rerun also skips the import, keeps the checkout and its
`local/`, and provisions the login if missing. The transferred `.git` lets the
next `anix install` fast-forward.
