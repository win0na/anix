# Troubleshooting

The failures you are most likely to see, with the message and the next action.
Run the matching `anix doctor` first when both hosts are installed.

## `WSL <version> is older than 2.4.4`

```powershell
wsl --update
```

Rerun the helper block.

## The helper installed WSL and stopped

Reboot Windows, then run the same block again. The helper resumes at the
NixOS-WSL import.

## `Tailscale is not running on Windows`

Start Tailscale, sign in, confirm the anix node is up, then rerun the helper.

## `the first NixOS switch failed`

Read the error above it, fix that, then rerun the helper. The distribution and
`local/anix.toml` are already in place.

## `the new distribution did not start as <ANIX_USER>`

Rerun the helper. The import completed, so it skips the first switch and retries
the login check.

## `WSL_DISTRO_NAME is not set`

Open a new Ubuntu WSL shell and rerun `scripts/install` or `anix migrate`.

## `cannot decrypt local/secrets/secrets.yaml with the personal age key`

Confirm Nix starts:

```sh
nix --version
```

Then confirm `~/.config/sops/age/keys.txt` is the key named `personal` in
`local/.sops.yaml`. A restored backup key that does not match that recipient cannot
decrypt the file.

## `missing ~/.ssh/mac-builder` or a zero-byte key

```sh
anix install
```

Safe to rerun; existing keys are left alone.

## `invalid project directory`

Use letters, digits, dot, underscore, dash, and slash only. No hidden segment,
no `..`, no trailing slash. An absolute root must stay under the anix home or
`/mnt/<name>`, and not under `/mnt/wsl` or `/mnt/wslg`.

## A project transfer failed

Rerun `anix migrate` with the same arguments. It stages the transfer and
keeps the earlier Ubuntu distribution until both hosts pass.

## Nix is missing

```sh
scripts/install --ensure-nix
```

Open a new shell if `nix` is still not on `PATH`.

## `SSH authentication was refused` or `the builder key is not authorized`

The builder key was not installed and `mac-login-password` was refused. Rerun
without `--yes` to be prompted, or store the password:

```sh
printf '%s' '<MAC_PASSWORD>' | jq -Rs . | SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" sops set --value-stdin local/secrets/secrets.yaml '["mac-login-password"]'
```

Then rerun `scripts/setup-remote-mac`.

## `sudo rejected mac-login-password`

The stored value is not the Mac login password. Replace it with the command
above. Storage waits for `sudo` to accept the value, so the script never
persists a wrong password.

## `Screen Sharing did not answer on <MAC_HOST>:5900`

Check System Settings > General > Sharing > Screen Sharing on the Mac, then run
the `launchctl` commands the script prints and rerun. From anix:

```sh
scripts/mac-screen-sharing --check
scripts/mac-screen-sharing --enable
```

`--enable` asks for the Mac admin password on a terminal.

## `the Command Line Tools are missing on the Mac`

Connect with Screen Sharing and run on the Mac:

```sh
xcode-select --install
```

Finish the installer, then rerun `scripts/setup-remote-mac`. Nix needs the
compiler tools before it can install.

## `fdesetup could not start FileVault decryption`

Data Protection asked root for the FileVault password, which the script cannot
enter. Connect with Screen Sharing and run on the Mac:

```sh
sudo fdesetup disable
```

Enter the FileVault password at the prompt. Decryption continues if SSH drops;
rerun the script and it skips the consent question.

## `the Mac is at the login window and auto-login is not verified`

Do not reboot. Connect with Screen Sharing, log in as `<MAC_USER>`, confirm
FileVault is off and the user has a secure token, then rerun the script.

## `auto-login did not start <MAC_USER> after the reboot`

The same fix applies. FileVault on, a missing secure token, or a password that
does not match `/etc/kcpassword` all prevent auto-login.

## `uid <n> is logged in at the console, not <MAC_USER>`

Log the other user out, log in as `<MAC_USER>`, then rerun.

## `the Mac did not come back over SSH`

Connect with Screen Sharing, confirm the Mac booted and is on the tailnet, then
rerun. The script does not retry a dead host indefinitely.

## The first Mac switch fails

- Run `~/anix-first-switch/first-switch.command` in Terminal, not over SSH.
- Complete the Terminal `sudo` prompt.
- Approve Terminal under System Settings > Privacy & Security > App Management,
  then rerun the command.
- Read `~/anix-first-switch/first-switch.log` for the failing step.

The bootstrap retries the switch once after the App Management prompt.

## `Permission denied (publickey)` when attaching to anix

The anix sshd accepts keys only. On a fresh Windows install the helper adds
`%USERPROFILE%\.ssh\*.pub` to `authorized_keys`; if no key was there, attach
locally:

```powershell
wsl -d NixOS -u <ANIX_USER> tmux attach -t anix-install
```

Then add your public key to `~/.ssh/authorized_keys` on anix and retry.

## `the Windows helper needs elevation, and UAC cannot be answered over SSH`

UAC is a local consent. Run the fresh Windows installer once from the desktop,
or prepare Windows first:

```powershell
powershell -ExecutionPolicy Bypass -File bootstrap-windows.ps1 -PrepareOnly -Yes -AnixUser <ANIX_USER>
```

Both write `%LOCALAPPDATA%\anix\windows-ready.json`. Rerun the Ubuntu command;
the migration skips the helper when the marker exists. If a Windows desktop is open
and you can approve the prompt there, rerun with `--allow-uac`.

## The `anix-continue` task did not run

The migration registers a one-shot task to restart WSL when `nfsd` is missing. If
the reconnect command has no tmux session, read:

```text
%TEMP%\anix\anix-continue.log
```

Start the task by hand:

```powershell
schtasks /run /tn anix-continue
```

The task needs the Windows user logged on. If it is missing, restart WSL from
PowerShell and run the Mac phase inside NixOS:

```powershell
wsl --shutdown
wsl -d NixOS -u <ANIX_USER>
```

```sh
cd ~/.config/anix && ./scripts/install --mac --no-switch
```

## The NFS mount is missing

On the Mac:

```sh
sudo anix mount-src
```

Then check:

- anix is running and reachable.
- The launchd log at `/var/log/anix-nfs.log`.
- TCP 2049 from the Mac: `nc -z anix 2049`.
- The Windows host is running, because it forwards the tailnet traffic.

The daemon retries every five minutes.

## The code tunnel is inactive

```sh
systemctl status code-tunnel
```

The service starts only when `~/.vscode/cli/token.json` exists. Log in as the
anix user:

```sh
VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github
```

## `the amac recipient is missing from local/secrets/secrets.yaml`

```sh
sops updatekeys -y local/secrets/secrets.yaml
```

Then rebuild the host that reads the secret. Confirm the recipient line in
`local/.sops.yaml` matches `ssh-to-age < /etc/ssh/ssh_host_ed25519_key.pub` on that
host.

## A secret is missing at runtime

Declare it under `sops.secrets` in the host's `sops.nix`, add the value to
`local/secrets/secrets.yaml`, and rebuild.

## The Herdr sidebar is missing

```sh
herdr plugin link
```

Reopen Herdr. Activation links the patched sidebar on every switch and prints
this command when the link fails.

## `smoke anix` fails the Apple Passwords backup

A `--yes` run, or one without a terminal, installs apw but skips the sign-in.
Run:

```sh
apw login
apw sync
```

Then check the backup with `scripts/apw backup check`. If apw is missing
entirely, run `scripts/install-apw` first.

## Check the repository

After changing scripts or Nix files:

```sh
scripts/check.sh
```

It evaluates the host outputs, parses the PowerShell helper, runs shellcheck
and typos, and runs the local test suites.
