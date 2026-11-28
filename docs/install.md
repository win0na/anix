# Install

This page sets up both hosts from a fork: first a fresh Windows machine or an
existing Ubuntu WSL distribution, then the Mac. The Mac phase downloads Nix
when missing and offers a large Xcode install.

## Before you start

- Windows 11 with WSL 2.4.4 or later.
- macOS 26 on the Mac, with **Remote Login** enabled under System Settings >
  General > Sharing.
- Tailscale signed in on Windows and on the Mac, with MagicDNS enabled.
- Admin rights on Windows and the Mac.
- An Apple ID for Xcode and iOS builds.

Commands use these placeholders. `users.nix` holds the first three.

| Placeholder | Meaning | Default |
| --- | --- | --- |
| `<ANIX_USER>` | Linux login on anix | current WSL user |
| `<MAC_USER>` | macOS short name | asked on first run |
| `<PROJECT_DIR>` | shared project root | `src` |
| `<MAC_HOST>` | Mac Tailscale name | `amac` |
| `<REPO_URL>` | your fork's clone URL | asked on first run |

The installers write `users.nix` for you. To set it by hand:

```nix
{
  anix = "<ANIX_USER>";
  amac = "<MAC_USER>";
  projectsDir = "<PROJECT_DIR>";
}
```

## Fork the repository

Fork `win0na/anix` on GitHub and keep `main` as the branch the installers read.
The scripts install Nix and the rest of the tools, so a fresh machine needs
nothing else.

## Path A: fresh Windows

Run this block in an elevated PowerShell after forking:

```powershell
irm https://raw.githubusercontent.com/<GITHUB_USER>/anix/main/scripts/bootstrap-windows.ps1 -OutFile "$env:TEMP\anix-bootstrap.ps1"
powershell -ExecutionPolicy Bypass -File "$env:TEMP\anix-bootstrap.ps1"
```

The helper asks for the fork URL, `<ANIX_USER>`, `<MAC_USER>`, `<MAC_HOST>`,
and `<PROJECT_DIR>`, then:

1. Installs WSL when it is missing. If it installs WSL, reboot and run the
   block again.
2. Updates WSL, writes `.wslconfig`, and opens TCP 2049 for the NixOS VM.
3. Downloads NixOS-WSL 2605.7.2 and verifies its SHA-256.
4. Imports the distribution as `NixOS`, writes `users.nix`, and runs the first
   boot switch.
5. Clones your fork to `~/.config/anix` and registers the logon task that
   keeps the distribution running.
6. Runs `scripts/bootstrap --host anix`.
7. Runs `scripts/bootstrap-mac-remote` against the Mac.

Approve the Windows UAC prompt. Enable Remote Login on the Mac before step 7.

## Path B: Ubuntu WSL

Run the installer inside Ubuntu WSL:

```sh
bash <(curl -fsSL https://raw.githubusercontent.com/<GITHUB_USER>/anix/main/scripts/install)
```

It installs Nix, clones the fork to `~/.config/anix`, creates the keys and
secrets with `scripts/bootstrap --prepare`, and starts `scripts/provision`.

Provision then:

1. Exports Ubuntu to an age-encrypted archive, unless you pass `--skip-backup`.
2. Downloads and imports NixOS-WSL beside Ubuntu, using the pinned image.
3. Transfers the keys and the project directories you select.
4. Runs the anix bootstrap and switch.
5. Prepares the Mac.
6. Offers to unregister Ubuntu. It never does that on its own, even with
   `--yes`.

NixOS and macOS hosts skip provision. `scripts/install` runs
`scripts/bootstrap --host anix` or `--host amac` there.

## The Mac phase

Remote Login is the only prerequisite on the Mac. If the Windows or Ubuntu
install stopped before it, or you are setting up the Mac later, run this on
anix:

```sh
cd ~/.config/anix && scripts/bootstrap-mac-remote
```

The script checks SSH and `mac-login-password`, authorizes the builder key,
keeps the Mac awake, enables Screen Sharing, checks the Command Line Tools,
installs Nix when missing, copies the checkout, and adds the Mac host key as a
sops recipient. It then handles FileVault, auto-login, and the first switch.

`mac-login-password` is used for both Mac `sudo` and auto-login. When it is
empty, an interactive run asks for it once and stores it in `sops` after the
first `sudo` succeeds. Under `--yes` it never prompts or stores, and stops with
the `sops set` command to run.

FileVault has to be off for auto-login and for SSH after a reboot. An
interactive run asks before decrypting; pass `--disable-filevault` for an
unattended run. `--yes` alone never opts in. Decryption continues if the SSH
session drops, and a rerun resumes it.

The first `darwin-rebuild` runs inside Terminal, not over SSH, because it
touches protected paths. Approve one Terminal `sudo` prompt and one App
Management request over Screen Sharing. App Management can fail the first
time; the script retries once. The log is
`~/anix-first-switch/first-switch.log` on the Mac.

## After both hosts

Run the read-only checks. `scripts/smoke amac` should end with `smoke: ok`.
`scripts/smoke anix` also checks apw, which is optional, so it reports one
failure until you run `scripts/install-apw`. Then sign in to Xcode on the Mac
with your Apple ID and select a team for iOS builds.

If a step stopped, see [Troubleshooting](troubleshooting.md).
