# Install

Covers a first install on Ubuntu WSL, Windows, NixOS or macOS, from the machine itself or over SSH, and what the installer writes.

## Before you start

- Ubuntu 26.04 on WSL2, Windows 11 with WSL2, NixOS, or macOS 26
- About 5 GB of disk, plus room for the image and the new distro on a fresh WSL install
- No Nix install; the shim adds it

Administrator rights on Windows are a prerequisite, not something the installer asks for later.

## Local

On Ubuntu WSL, NixOS or macOS:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/win0na/anix/main/scripts/install)
```

The shim installs Nix, clones the repository to `~/.config/anix`, and runs `anix install`. Add `--yes` to accept the defaults, or `--dry-run` to see the plan.

On Ubuntu WSL the shim passes `--fresh`. It imports NixOS beside Ubuntu, copies the checkout, `local/`, and your keys, and leaves `~/src` alone. Run `anix migrate` instead when you want an encrypted export of the whole distro first.

On Windows, in an elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex
```

It enables the WSL features, writes `.wslconfig`, imports the pinned NixOS-WSL image, creates your Linux user, writes `local/anix.toml`, and starts the installer in tmux. If you have no SSH key on Windows, it generates `~/.ssh/anix_client`, authorizes it, and prints the private key once. The transcript is paused for that print, so the key does not reach the log.

`anix install` shows one screen with the Linux user, macOS short name, Mac SSH host, and project root. Press Enter to accept a default. It writes `local/anix.toml`, creates the personal age key and `~/.ssh/mac-builder`, builds `local/secrets/secrets.yaml`, and switches the host with `nixos-rebuild` or `darwin-rebuild`. With `--yes` it prints those four values and never prompts.

After the NixOS switch it offers to prepare the Mac. Answer yes to run `anix mac`, which enables Screen Sharing, sets power and auto-login, adds the host key, and starts the Mac's first switch over SSH.

## Over SSH

The one-line commands are the same. What changes is who can answer a prompt.

**Windows.** An SSH session gets a filtered token and cannot answer the UAC prompt, and gsudo cannot show UAC there either. Cache one elevation at the machine, then the script can restart itself over SSH:

```powershell
choco install gsudo -y
gsudo config CacheDuration 03:00:00
gsudo cache on
```

Save the script and run it with `-Yes`, because an SSH session cannot answer the confirmation prompts:

```powershell
iwr https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 -OutFile "$env:TEMP\anix.ps1"
& "$env:TEMP\anix.ps1" -Yes
```

Without a live cache the script prints the elevated command and exits 1.

**Ubuntu WSL.** The import and the firewall rule use Windows interop, so the distro must already be running elevated. From Windows, in an elevated PowerShell:

```powershell
wsl --shutdown
wsl -d Ubuntu
```

Reconnect over SSH and confirm interop is elevated:

```sh
powershell.exe -NoProfile -Command '([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)'
# True
```

`False` means the distro attached to a normal instance. Shut it down and start it from the elevated window again.

Then run the one-liner. With no terminal for the prompts, for example `ssh host 'bash <(curl ...)'`, it prints the four config values and exits 1:

```
anix = winona, amac = winona, macHost = amac, projectsDir = src
```

Rerun with `--yes` to accept those values, or connect with a pty (`ssh -t`).

The installer keeps the tmux session when the connection drops. Attach again with:

```sh
tmux attach -t anix-install
```

On Windows the script attaches the session for you when it has a console; otherwise it prints the `wsl -d NixOS -u USER --exec tmux attach -t anix-install` command.

Ubuntu stays registered. Remove it only after `anix doctor` is clean on the new host.

## What stays local

`local/` is gitignored. `flake.nix` reads it through a `path:` ref, so use `anix rebuild`; a plain `nix build .` sees placeholder users.

Back up `~/.config/sops/age/keys.txt`. Without it the secrets cannot be decrypted.

## Next

```sh
anix doctor
```
