# Troubleshooting

Failures with a known fix.

## Nix is missing

`anix: nix is not on PATH`. Run `install.sh`, or add `~/.nix-profile/bin` to
`PATH`.

## Windows interop is not elevated

`anix: Windows interop is not elevated`. `anix interop --fix` caches one
elevation and restarts the distro; from an elevated PowerShell, run
`wsl --shutdown` and `wsl -d Ubuntu`, or `gsudo wsl -d Ubuntu` over SSH.

## The Windows helper needs administrator rights

It restarts itself elevated with gsudo, installing it through winget when
missing. Over SSH there is no UAC prompt: cache one with `gsudo cache on`.

## No terminal for the config prompts

`anix: no terminal for the config prompts`. The values are printed above the
error; rerun with `--yes`, or connect with `ssh -t`.

## The SSH session dropped

`tmux attach -t anix-install`, or from Windows
`wsl -d NixOS -u USER --exec tmux attach -t anix-install`.

## The generated SSH key was not printed again

`%USERPROFILE%\.ssh\id_ed25519.pub` prints once and is never overwritten.
Delete `id_ed25519` and `id_ed25519.pub` and rerun, or add your own key.

## The install failed

- **Nix on Ubuntu WSL.** `install.sh` exits 1 when systemd is off, printing the
  `/etc/wsl.conf` block; add it, run `wsl --shutdown` from Windows, rerun.
- **The Windows import.** `install.ps1` checks the pinned image checksum, then
  imports. Read the console or SSH output, then rerun.
- **Provisioning the user.** `anix install --provision-user` runs as root and
  refuses a checkout that already has secrets; rerun `install.ps1 -Action Install`.
- **The first NixOS switch.** Usually DNS or a missing `local/anix.toml`. Rerun
  `anix install`; the switch is idempotent.

## Secrets do not decrypt

`cannot decrypt ... with the personal age key`. Check `local/.sops.yaml`, then
run `sops --config local/.sops.yaml updatekeys -y local/secrets/secrets.yaml`.

## Missing keys

`missing ~/.ssh/mac-builder`, or a zero-byte key. Run `anix install`; it
creates the key and writes `local/mac-builder.pub`.

## Invalid project directory

`invalid project directory`. `projectsDir` rejects `/`, `..`, hidden segments,
and names such as `Documents`; use `src` or an absolute path under your home.

## SSH to the Mac is refused

`reached the Mac, but SSH authentication was refused`. Turn on Remote Login
and check the Mac host resolves on the tailnet.

## sudo rejected mac-login-password

The stored value is not the Mac login password. Replace it:

```sh
printf '%s' 'THE_MAC_PASSWORD' | jq -Rs . | \
  SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
  sops --config local/.sops.yaml set --value-stdin local/secrets/secrets.yaml '["mac-login-password"]'
```

## anix mac stopped

- **Screen Sharing did not answer.** Enable it in Sharing settings, then rerun.
- **Command Line Tools are missing.** `xcode-select --install`, then rerun.
- **FileVault did not start decrypting.** Run `sudo fdesetup disable` in a
  Screen Sharing session, then rerun.
- **Auto-login is not verified.** `sysadminctl -secureTokenStatus <MAC_USER>`;
  FileVault must be off and the account needs a secure token.
- **The first Mac switch fails.** Read
  `/Users/<MAC_USER>/anix-first-switch/first-switch.log` and approve App
  Management. Over SSH it also needs Remote Login's "Allow full disk access
  for remote users"; else run it from the Mac's Terminal.

## Permission denied when attaching to anix

Add the device key to `~/.ssh/authorized_keys` on anix.

## The NFS mount is missing

On anix, `sudo systemctl start nfs-server`. On the Mac, `sudo anix mount-src` and check `/var/log/anix-nfs.log`.

## WSL is not running

`wsl --shutdown`, then `wsl -d NixOS`.
