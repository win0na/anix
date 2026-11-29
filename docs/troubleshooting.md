# Troubleshooting

The failures with a known fix, in the order you are likely to hit them.

## Nix is missing

`anix: nix is not on PATH`. Run `scripts/install`, or add `~/.nix-profile/bin` to `PATH` and open a new shell.

## Windows interop is not elevated

`anix: Windows interop is not elevated`. The import and the firewall rule need an administrator token. Restart the distro from an elevated PowerShell:

```powershell
wsl --shutdown
wsl -d Ubuntu
```

Or, from an SSH session with a cached elevation (`gsudo cache on` at the machine first), start it under gsudo:

```sh
gsudo wsl -d Ubuntu
```

## bootstrap-windows.ps1 needs administrator rights

The script prints the elevated command and exits 1 when SSH cannot show UAC. Cache one elevation at the machine, then let the script restart itself:

```powershell
choco install gsudo -y
gsudo config CacheDuration 03:00:00
gsudo cache on
```

## No terminal for the config prompts

`anix: no terminal for the config prompts`. The four values are printed above the error. Rerun with `--yes` to accept them, or connect with `ssh -t` and answer the prompts.

## The install stopped when the SSH session dropped

The installer runs in tmux. Reconnect and attach:

```sh
tmux attach -t anix-install
```

From Windows, `wsl -d NixOS -u USER --exec tmux attach -t anix-install`.

## The generated SSH key was not printed again

The script prints `%USERPROFILE%\.ssh\anix_client` once and never overwrites it. Delete `anix_client` and `anix_client.pub`, then rerun, or add your own public key to `~/.ssh/authorized_keys` in the new distro.

## The Windows helper failed

Read `%TEMP%\anix\anix-bootstrap-windows.log`. Delete a half-created `NixOS` distro with `wsl --unregister NixOS` before rerunning; otherwise the helper skips the import and runs the first switch against the incomplete distro.

## The first NixOS switch failed

Read the error above the message, usually DNS during evaluation or a missing `local/anix.toml`. Rerun `anix install`; the switch is idempotent.

## Secrets do not decrypt

`cannot decrypt local/secrets/secrets.yaml with the personal age key`. Check that `local/.sops.yaml` holds the right recipient:

```sh
age-keygen -y ~/.config/sops/age/keys.txt
sops --config local/.sops.yaml updatekeys -y local/secrets/secrets.yaml
```

## Missing keys

`missing ~/.ssh/mac-builder` or a zero-byte key. Run `anix install`; it creates the builder key and writes `local/mac-builder.pub`.

## Invalid project directory

`invalid project directory`. `projectsDir` rejects `/`, `..`, hidden segments, and names such as `Documents`. Use `src` or an absolute path under your home directory or `/mnt/<letter>`.

## SSH to the Mac is refused

`reached the Mac, but SSH authentication was refused`. Turn on Remote Login for the account and check that the Mac host name resolves on the tailnet.

## sudo rejected mac-login-password

The stored password is not the Mac login password. Update it:

```sh
printf '%s' 'THE_MAC_PASSWORD' | jq -Rs . | \
  SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
  sops --config local/.sops.yaml set --value-stdin local/secrets/secrets.yaml '["mac-login-password"]'
```

## Screen Sharing did not answer

Enable it under System Settings > General > Sharing > Screen Sharing, then rerun `anix mac`. If launchctl is refused, enable Remote Management once.

## Command Line Tools are missing

Connect with Screen Sharing, run `xcode-select --install`, then rerun `anix mac`.

## FileVault did not start decrypting

Root cannot enter the FileVault password. Connect with Screen Sharing, run `sudo fdesetup disable`, then rerun `anix mac`.

## Auto-login is not verified

Check that FileVault is off and the account has a secure token:

```sh
sysadminctl -secureTokenStatus <MAC_USER>
```

Then rerun `anix mac` from a running GUI session.

## The first Mac switch fails

Read `/Users/<MAC_USER>/anix-first-switch/first-switch.log`. Approve the App Management prompt in the Screen Sharing session and rerun the command file.

## Permission denied when attaching to anix

Add the device key to `~/.ssh/authorized_keys` on anix.

## The NFS mount is missing

Start the export and mount it again:

```sh
sudo systemctl start nfs-server
anix mount-src
```

## WSL is not running

From Windows PowerShell:

```powershell
wsl --shutdown
wsl -d NixOS
```
