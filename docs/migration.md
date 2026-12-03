# Migration

These steps move an existing Ubuntu WSL install to NixOS-WSL. The migration copies the files into NixOS, and the old distro stays until you unregister it. Run it from Windows. The state machine and the inner install are in [How it works](how-it-works.md).

## Before you start

- `local/anix.toml` exists in the Ubuntu home and names the same user.
- Ubuntu reports elevated interop. Start it with `gsudo wsl -d Ubuntu` if it does not.
- Allow room for the tar and its encrypted copy, about twice the Ubuntu size.
- `-Migrate` tries each Ubuntu distro in `wsl -l` order. It uses the first one with a login among `-User`, its sanitized form, and the distro default. It never uses root.

## Export

A running distro cannot export itself, so the export runs from Windows. `anix install --migrate` inside Ubuntu cannot export either.

1. Save the script, because `irm | iex` cannot pass parameters.
   ```powershell
   iwr "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" -OutFile install.ps1
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Migrate
   ```
2. Approve the elevation prompt. The run stops Ubuntu and exports it to `%TEMP%\anix-ubuntu-backup.tar`.
3. It encrypts the tar with age to `%USERPROFILE%\anix-ubuntu-backup.tar.age` and starts the import.
4. The Ubuntu launcher decides: non-zero keeps the tar; 0 removes it after only starting the tmux switch. The `.age` copy is the recovery path.

To export by hand:

1. Run `wsl --terminate Ubuntu`.
2. Run `wsl --export Ubuntu C:\path\anix-ubuntu-backup.tar`.
3. Set `ANIX_BACKUP_TAR` to that path.
4. Rerun `anix install --migrate` in Ubuntu.
5. When `WSL_DISTRO_NAME` is empty, set it: `WSL_DISTRO_NAME=Ubuntu anix install --migrate`.

Without `ANIX_BACKUP_TAR` the run refuses and prints these steps.

## Copy

The migration copies these into NixOS:

- the checkout, including `.git`
- `local/` and `~/.config/sops/age/keys.txt`
- `~/.ssh/mac-builder` and its `.pub`
- the project directories

Check `local/` and the age key in NixOS after the import. The originals stay in Ubuntu until you unregister it. An `authorized_keys` that already exists in NixOS is kept. The migration keeps an existing checkout with `.git/HEAD` or `local/`.

## Import

1. Wait for the first switch. It runs as root when the login is missing.
2. Wait for `anix install --yes` in tmux session `anix-install`. It runs from `~/.config/anix`.
3. Attach with `tmux attach -t anix-install`. From Windows, run `wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`.
4. Read `~/.config/anix/install.status`. `0` means it passed, another number failed, and `started` means it is still running.
5. Run `anix doctor`. The migration is done when it exits 0.

## Cleanup

1. Keep Ubuntu until NixOS works. Unregistering deletes its projects, and the copies are the only ones left. The migration prints the exact command: `wsl --unregister Ubuntu`.
2. Rerun the migration if the install failed; a `.age` newer than the Ubuntu disk is reused.
3. Delete `%TEMP%\anix-ubuntu-backup.tar` yourself if you supplied one from another path; a successful run removes only its own export and a supplied tar at that same path. Keep the `.age` file until `anix doctor` passes.
