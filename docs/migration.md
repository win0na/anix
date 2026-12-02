# Migration

Moves an existing Ubuntu WSL install to NixOS-WSL with an encrypted backup. Run
it inside Ubuntu WSL as your user, not root; from Windows,
`install.ps1 -Migrate` finds the Ubuntu distro and runs this inside it.

## Before you start

- `local/anix.toml` exists and matches the current user
- About twice the size of `~` free on the Windows drive
- `anix interop` reports elevated; see [Install](install.md#over-ssh)

## Run it

```sh
anix install --migrate
```

Without `--migrate`, declining the prompt imports NixOS beside Ubuntu and leaves
it alone. With it, the command prints a plan first, then:

1. Exports Ubuntu to `%USERPROFILE%\anix-ubuntu-backup.tar.age`, encrypted with
   the personal age key
2. Imports the pinned image as `NixOS` unless it already exists
3. Copies the checkout including `.git`, the keys, and the project directories,
   keeping an existing checkout and its `local/`
4. Runs a first switch as root when the user is missing, then `anix install` in
   tmux `anix-install`, writing the detached install's exit code to
   `~/.config/anix/install.status`, a gitignored file

Attach with `tmux attach -t anix-install`, or from Windows
`wsl -d NixOS -u USER --exec /run/current-system/sw/bin/tmux attach -t anix-install`;
`anix install --migrate` prints that command with your user.

`--migrate` exports without asking; a terminal run without it can choose an
export at the prompt. An export needs about twice the distro size in free
space. Without one, `anix install` imports NixOS beside Ubuntu and copies the
checkout, `local/`, and your keys. Projects stay where they are; copy what you
need, then remove Ubuntu. The firewall rule, `[interop]` with
`appendWindowsPath=false`, the keep-alive task, and `tssh` come from
`anix install`.

## After it finishes

`wsl -d NixOS -u USER`, then `anix doctor`. Ubuntu is kept; unregister it once
NixOS works (`anix install --migrate` prints the exact distribution name):

```powershell
wsl --unregister Ubuntu
```

## If it stops

The export is not resumable. Rerun `anix install --migrate`; a completed backup
is reused, and an interrupted export starts over. The encrypted export stays
until you delete it.

A rerun skips the import, keeps the checkout and its `local/`, and provisions
the login if missing; then it prints the attach command for a running session.
The transferred `.git` lets the next `anix install` fast-forward.
