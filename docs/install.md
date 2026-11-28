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
4. Imports the distribution as `NixOS`, writes `users.nix`, and runs the first
   boot switch.
5. Clones your fork to `~/.config/anix` and registers the logon task.
6. Runs `scripts/bootstrap --host anix`.
7. Runs `scripts/bootstrap-mac-remote` against the Mac.

Approve the UAC prompt. Enable Remote Login on the Mac before step 7.

## Ubuntu WSL

Run inside Ubuntu WSL:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/<GITHUB_USER>/anix/main/scripts/install)
```

It installs Nix, clones the fork to `~/.config/anix`, runs `scripts/bootstrap
--prepare`, then `scripts/provision`. Provision:

1. Exports Ubuntu to an age-encrypted archive, unless `--skip-backup`.
2. Imports NixOS-WSL beside Ubuntu from the pinned image.
3. Transfers the keys and the project directories you select.
4. Runs the anix bootstrap and switch.
5. Prepares the Mac.
6. Offers to unregister Ubuntu; `--yes` never does.

NixOS and macOS hosts skip provision. `scripts/install` runs
`scripts/bootstrap --host anix` or `--host amac` there.

## The Mac phase

Remote Login is the only Mac prerequisite. Run on anix:

```sh
cd ~/.config/anix && scripts/bootstrap-mac-remote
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
