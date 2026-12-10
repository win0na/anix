# Migration

These steps move an existing Ubuntu WSL install to NixOS-WSL. The migration
copies the files into NixOS, and the old distro stays until you unregister it.
Run it from Windows. [How it works](how-it-works.md) covers the state machine
and the inner install.

## Before you start

- `local/anix.toml` exists in the Ubuntu home and names the same user.
- Ubuntu reports elevated interop. Start it with `gsudo wsl -d Ubuntu` if it
  does not.
- Allow room for the tar and its encrypted copy, about twice the Ubuntu size.
- `-Migrate` tries each distro in `wsl -l` order and takes the first with a
  login among `-User`, its sanitized form, and the distro default. It never
  uses root.

## Export

A running distro cannot export itself, so the export runs from Windows.
`anix install --migrate` inside Ubuntu cannot export either.

1. Save the script, because `irm | iex` cannot pass parameters.
   ```powershell
   iwr "https://raw.githubusercontent.com/win0na/anix/main/install.ps1" -OutFile install.ps1
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -Migrate
   ```
2. Approve the elevation prompt. The run stops Ubuntu and exports it to
   `%TEMP%\anix-ubuntu-backup.tar`.
3. The run encrypts that tar with age to
   `%USERPROFILE%\anix-ubuntu-backup.tar.age`, then starts the import.
4. Exit 0 removes the tar and starts the tmux switch. A non-zero exit keeps
   it. The `.age` copy is the recovery path.

To export by hand:

1. Run `wsl --terminate Ubuntu`.
2. Run `wsl --export Ubuntu C:\path\anix-ubuntu-backup.tar`.
3. Set `ANIX_BACKUP_TAR` to that path.
4. Rerun `anix install --migrate` in Ubuntu.
5. With `WSL_DISTRO_NAME` empty, run
   `WSL_DISTRO_NAME=Ubuntu anix install --migrate`.

Without `ANIX_BACKUP_TAR` the run refuses and prints these steps.

## Copy

The migration copies the checkout with `.git`, `local/`,
`~/.config/sops/age/keys.txt`, `~/.ssh/mac-builder` and its `.pub`, and the
project directories.

Check `local/` and the age key in NixOS after the import. The originals stay in
Ubuntu until you unregister. An existing `authorized_keys` in NixOS is kept,
and so is an existing checkout with `.git/HEAD` or `local/`.

## Import

1. Wait for the first switch. It runs as root when the login is missing.
2. Wait for `anix install --yes` in the tmux session `anix-install`, which
   runs from `~/.config/anix`.
3. Attach with `tmux attach -t anix-install`. From Windows, run
   `wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`.
4. Read `~/.config/anix/install.status`. `0` passed, a number failed, and
   `started` means it still runs.
5. Run `anix doctor`. The migration is done when it exits 0.

## Cleanup

1. Keep Ubuntu until NixOS works. Unregistering deletes its projects, and the
   copies are all that remain. The migration prints the exact command:
   `wsl --unregister Ubuntu`.
2. Rerun the migration if the install failed. A `.age` newer than the Ubuntu
   disk is reused.
3. Delete a tar you supplied from another path yourself. A successful run
   removes only its own export, and a supplied tar at that same path. Keep the
   `.age` file until `anix doctor` passes.
