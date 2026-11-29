# Install

Sets up both hosts from a fork.

## Before you start

- Windows 11 with WSL 2.4.4 or later.
- macOS 26, with **Remote Login** enabled under System Settings > General >
  Sharing.
- Tailscale signed in on both machines, with MagicDNS enabled.
- Admin rights on Windows and the Mac.
- An Apple ID for Xcode and iOS builds.

Commands use these placeholders; `users.nix` holds the first three.

| Placeholder | Meaning | Default |
| --- | --- | --- |
| `<ANIX_USER>` | Linux login on anix | current WSL user |
| `<MAC_USER>` | macOS short name | asked on first run |
| `<PROJECT_DIR>` | shared project root | `src` |
| `<MAC_HOST>` | Mac Tailscale name | `amac` |
| `<REPO_URL>` | your fork's clone URL | asked on first run |

## Fork

Fork `win0na/anix`; keep `main` as the branch the installers read. The
installers write `users.nix`. To set it by hand:

```nix
{
  anix = "<ANIX_USER>";
  amac = "<MAC_USER>";
  projectsDir = "<PROJECT_DIR>";
}
```

## Fresh Windows

Run in elevated PowerShell:

```powershell
irm https://raw.githubusercontent.com/<GITHUB_USER>/anix/main/scripts/bootstrap-windows.ps1 -OutFile "$env:TEMP\anix-bootstrap.ps1"
powershell -ExecutionPolicy Bypass -File "$env:TEMP\anix-bootstrap.ps1"
```

The helper asks for the fork URL, `<ANIX_USER>`, `<MAC_USER>`, `<MAC_HOST>`,
and `<PROJECT_DIR>`, then:

1. Installs WSL when missing. If it installs WSL, reboot and rerun.
2. Updates WSL, writes `.wslconfig`, and opens TCP 2049.
3. Downloads NixOS-WSL 2605.7.2 and verifies its SHA-256.
4. Imports the distribution as `NixOS`, writes a temporary `users.nix` into the
   first-switch checkout, and boots it.
5. Clones your fork to `~/.config/anix`, adds any Windows user
   `~/.ssh/*.pub` keys to `authorized_keys`, and registers the logon task.
6. Starts `scripts/install` in a tmux session on anix. It writes the tracked
   `users.nix`, runs the anix bootstrap, then the Mac phase.
7. Prints the SSH command and the local attach command.

Enable Remote Login on the Mac before the Mac phase.

From any device on the tailnet:

```sh
ssh <ANIX_USER>@anix
tmux attach -t anix-install
```

If SSH is refused, attach locally:

```powershell
wsl -d NixOS -u <ANIX_USER> tmux attach -t anix-install
```

The prompts run there, and the session survives a disconnect. With `-Yes`, the
helper runs `scripts/install` in the PowerShell window without prompts.

## Ubuntu WSL

Run inside Ubuntu WSL:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/<GITHUB_USER>/anix/main/scripts/install)
```

It installs Nix, clones the fork to `~/.config/anix`, runs `scripts/bootstrap
--prepare`, then `scripts/migrate`. The migration:

1. Runs the elevated Windows helper, unless the readiness marker or
   `--windows-ready` says Windows is prepared.
2. Exports Ubuntu to an age-encrypted archive, unless `--skip-backup`.
3. Imports NixOS-WSL beside Ubuntu from the pinned image.
4. Transfers the keys and the project directories you select.
5. Runs the anix bootstrap and switch.
6. Prepares the Mac.

If an earlier run already prepared Windows, the migration skips the elevated
helper. The helper records that state in
`%LOCALAPPDATA%\anix\windows-ready.json` after WSL is installed, `.wslconfig`
is written, TCP 2049 is open, and the NixOS image is imported. The marker only
avoids a second UAC prompt; it does not skip the first switch, the transfer, or
the anix bootstrap. The migration ignores the marker if the `NixOS`
distribution is missing.

When the WSL kernel has not loaded `nfsd` yet, the migration registers a one-shot
task named `anix-continue` and starts it. The task restarts WSL, waits for anix,
and starts `scripts/install --mac --no-switch` in a tmux session. It runs
hidden, survives the SSH disconnect, and logs to `%TEMP%\anix\anix-continue.log`.
The restart stops every WSL distribution, and the terminal or SSH session drops.
Reconnect in about a minute.

Reconnect from any device on the tailnet:

```sh
ssh <ANIX_USER>@anix
tmux attach -t anix-install
```

Or attach locally:

```powershell
wsl -d NixOS -u <ANIX_USER> tmux attach -t anix-install
```

UAC cannot be answered over SSH. When the migration needs the Windows helper and
finds an SSH session without elevation, it stops before the prompt. Run the
fresh Windows installer once from the desktop, or prepare Windows first:

```powershell
powershell -ExecutionPolicy Bypass -File bootstrap-windows.ps1 -PrepareOnly -Yes -AnixUser <ANIX_USER>
```

Then rerun the Ubuntu command. Both write the readiness marker, so the rerun
needs no elevation. If a Windows desktop is open and you can approve UAC there,
rerun with `--allow-uac` instead.

Ubuntu stays installed. After the Mac phase passes, remove it with
`wsl.exe --unregister Ubuntu`. The migration offers to unregister Ubuntu only when
the Mac phase runs in the same pass, and `--yes` never does.

NixOS and macOS hosts skip the migration. `scripts/install` runs
`scripts/bootstrap --host anix` or `--host amac` there.

## The Mac phase

Remote Login is the only Mac prerequisite. Run on anix:

```sh
cd ~/.config/anix && scripts/setup-remote-mac
```

The script checks SSH and `mac-login-password`, authorizes the builder key,
keeps the Mac awake, enables Screen Sharing, checks the Command Line Tools,
installs Nix when missing, copies the checkout, and adds the Mac host key as a
sops recipient. It then handles FileVault, auto-login, and the first switch.

`mac-login-password` is the Mac `sudo` password and auto-login value. Empty
value: an interactive run asks once and stores it in sops after the first
`sudo`; `--yes` never prompts or stores. FileVault must be off for auto-login
and SSH after a reboot. Interactive runs ask before decrypting;
`--disable-filevault` opts in unattended, and `--yes` alone never does.

The first `darwin-rebuild` runs in Terminal, not over SSH, because it touches
protected paths. Approve one Terminal `sudo` prompt and one App Management
request over Screen Sharing. App Management can fail once; the script retries.
Log: `~/anix-first-switch/first-switch.log`.

## After both hosts

```sh
scripts/smoke amac
scripts/smoke anix
```

`amac` should end with `smoke: ok`. `anix` also checks the Apple Passwords
backup, so it reports one failure until `apw login` finishes. The bootstrap
installs apw and offers the sign-in at the end; if that step was skipped, run
`apw login` and `apw sync`. Sign in to Xcode with an Apple ID and select a team
for iOS builds.

If a step stops, see [Troubleshooting](troubleshooting.md).
