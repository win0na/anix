# Troubleshooting

The failures with a known fix, in the order you are likely to hit them.

## Nix is missing

`anix: nix is not on PATH`. Run `scripts/install`, or add `~/.nix-profile/bin` to `PATH` and open a new shell.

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
