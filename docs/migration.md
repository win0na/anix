# Migration

Moves an existing Ubuntu WSL install to NixOS-WSL without losing the checkout, keys, or project directories. Run it on anix as your user, not root.

## Before you start

- The Ubuntu distribution is registered and starts
- `local/anix.toml` exists and matches the current user
- About twice the size of `~` free on the Windows drive

## Run it

```sh
anix migrate
```

The command prints a plan first. Then it:

1. Exports Ubuntu to `%USERPROFILE%\anix-ubuntu-backup.tar.age`, encrypted with the personal age key
2. Imports the pinned NixOS-WSL image as `NixOS`
3. Runs the elevated Windows helper for the firewall rule
4. Copies the checkout, keys, and project directories into NixOS
5. Starts `anix install` in a tmux session named `anix-install`

Attach with `tmux attach -t anix-install` if the session detaches.

## After it finishes

```sh
wsl -d NixOS
anix doctor
```

Ubuntu is kept. Unregister it once the NixOS install is working:

```powershell
wsl --unregister Ubuntu
```

## If it stops

The export is resumable. Rerun `anix migrate`; a complete backup is reused. The encrypted export stays until you delete it.
