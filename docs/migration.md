# Migration

Moves an existing Ubuntu WSL install to NixOS-WSL with an encrypted backup. Run
`install.ps1 -Migrate` from Windows; the piped `irm | iex` form cannot pass parameters.

## Before you start

Need `local/anix.toml` matching the user; `anix interop` must report elevated
(start from an elevated terminal or `gsudo wsl -d Ubuntu`; see [Install](install.md#over-ssh)).
`-Migrate` tries every Ubuntu distro in `wsl -l` order and migrates the first
whose login exists among `-User`, its sanitized form, and the distro default
(never root); with none it fails naming each distro and the logins tried.

## Run it

```powershell
iwr "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" -OutFile install.ps1; & .\install.ps1 -Migrate
```

A running distro cannot export itself. `-Migrate` stops Ubuntu, exports it to
`%TEMP%\anix-ubuntu-backup.tar`, passes `ANIX_BACKUP_TAR` to the inner install,
and removes that tar only after the inner exits 0; on failure it keeps the tar
and prints `ANIX_BACKUP_TAR=...`, so a rerun skips the export. The CLI encrypts
it with age and never deletes a caller-supplied tar; the script removes only its
own kept `%TEMP%\anix-ubuntu-backup.tar` on success. A supplied tar defaults yes;
an existing `.age` is reused when newer than the Ubuntu disk.

1. Encrypts the tar to `%USERPROFILE%\anix-ubuntu-backup.tar.age` with the personal age key
2. Imports the pinned image as `NixOS` unless it already exists
3. Copies the checkout including `.git`, the keys, and the project directories,
   keeping an existing checkout and its `local/`; originals stay until unregister
4. Runs a first switch as root when the user is missing, then `anix install` in
   tmux `anix-install` with `--yes`, so it never re-prompts; the inner exit code
   lands in `~/.config/anix/install.status`, nonzero when the install failed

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
copied, and unregistering deletes them, so wait until NixOS works (the migration
prints the name): `wsl --unregister Ubuntu`.

## If it stops

The export is not resumable; a kept tar from a failed inner run is reusable via
the printed `ANIX_BACKUP_TAR`. A rerun reuses a completed `.age`, skips the
import, keeps the checkout, its `local/`, and a non-empty NixOS `authorized_keys`,
and provisions a missing login; the transferred `.git` lets `anix install` fast-forward.
