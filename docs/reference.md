# Reference

This reference is evolving with the NixOS-first rewrite. Command entries below
come from the current CLI help and the host options in `nix/options.nix`.
Mechanisms and planned behavior live in [How it works](how-it-works.md).

Status legend: **implemented** commands run today; **scaffold** commands appear
in `anix --help` and exit 2 with a not-implemented message until their
implementation lands.

## Commands

| Command | Status | What it does |
| --- | --- | --- |
| `anix install [--remote]` | scaffold | Install anix on a fresh machine |
| `anix convert [--remote]` | scaffold | Convert an existing NixOS host to anix |
| `anix reinstall [--remote]` | scaffold | Reinstall anix on an existing host |
| `anix switch` | implemented | Rebuild and switch the current host configuration |
| `anix boot` | implemented | Build and set the next boot generation without switching |
| `anix test` | implemented | Build and activate the configuration without changing the boot default |
| `anix rollback` | implemented | Roll back to the previous system generation |
| `anix update [--no-switch]` | implemented | Update `flake.lock` inputs and switch the host |
| `anix status` | implemented | Show host and installation status |
| `anix doctor` | implemented | Check host health and anix prerequisites |
| `anix profile list` | implemented | List configured profiles |
| `anix profile add <NAME>` | implemented | Add a profile to the current host |
| `anix profile remove <NAME>` | implemented | Remove a profile from the current host |
| `anix feature list` | implemented | List configured features |
| `anix feature enable <NAME>` | implemented | Enable a feature on the current host |
| `anix feature disable <NAME>` | implemented | Disable a feature on the current host |
| `anix secrets` | implemented | Manage host secrets: init, edit, add-host, remove-host, rotate, recovery, and doctor |
| `anix secrets initrd` | scaffold | Manage initrd recovery boot credentials |
| `anix desktop` | implemented | Manage remote desktop integration: status, web, pair guidance, and password |
| `anix hardware detect` | implemented | Detect host hardware and available features on x86_64 Linux |
| `anix netboot` | scaffold | Build and serve netboot artifacts |
| `anix installer` | scaffold | Build installer media and installer configuration |
| `anix windows` | scaffold | Windows and WSL interop helpers: status, firewall, interop, tsshd, tailscale, keepalive, and stage |
| `anix completions <SHELL>` | implemented | Generate shell completions for bash, zsh, fish, powershell, or elvish |

### Global options

| Option | Default | Meaning |
| --- | --- | --- |
| `--json` | off | Emit machine-readable JSON where supported |
| `--yes` | off | Assume yes for confirmation prompts |
| `--dry-run` | off | Preview changes without applying them |
| `-h, --help` | | Print help |
| `-V, --version` | | Print version |

Global flags may appear before or after a subcommand.

### Command options

| Command | Option | Default | Meaning |
| --- | --- | --- | --- |
| `anix install` | `--remote` | off | Run the installation on a remote host over SSH |
| `anix convert` | `--remote` | off | Run the conversion on a remote host over SSH |
| `anix reinstall` | `--remote` | off | Run the reinstall on a remote host over SSH |
| `anix update` | `--no-switch` | off | Update `flake.lock` without switching the host |
| `anix desktop password` | `--rotate` | off | Rotate the Punktfunk web console password |
| `anix secrets recovery` | `--recovery-out <PATH>` | none | Also write the recovery key to PATH with mode 0600 |
| `anix secrets recovery` | `--force` | off | Overwrite an existing recovery key or output file with confirmation unless `--yes` |

`anix profile add|remove` and `anix feature enable|disable` take a required
`NAME`. `anix secrets add-host|remove-host` take a required `HOST`. The
scaffold `anix secrets initrd` command takes optional `init`, `rotate`, `remove`,
or `status` actions. `anix completions` takes a required `SHELL`: `bash`, `zsh`,
`fish`, `powershell`, or `elvish`.

## Host options

These options are defined in `nix/options.nix` and in the managed host file
`/etc/anix/hosts/<host>.nix`.

| Option | Default | Meaning |
| --- | --- | --- |
| `anix.hostName` | `anix` | Network hostname for this host |
| `anix.primaryUser` | `anix` | Primary login user managed by the host |
| `anix.sshAuthorizedKeys` | `[ ]` | Public SSH keys authorized for the primary user |
| `anix.timeZone` | `UTC` | IANA time zone |
| `anix.stateVersion` | `26.11` | NixOS state version |
| `anix.platform` | `nixos` | Platform adapter: `nixos` or `wsl` |
| `anix.profiles` | `[ "base" ]` | Profile bundles: `base`, `desktop`, `remote-desktop`, `dev`, `t2` |
| `anix.features.gaming.enable` | false | Enable the gaming feature |
| `anix.features.recovery.enable` | false | Enable the recovery feature |
| `anix.desktop.autologin` | null | `null` uses the profile default; true or false overrides greetd autologin |
| `anix.tailscale.authMode` | `login` | `login`, `authkey`, or `windows-host` |
| `anix.tailscale.storeAuthKey` | false | Persist the auth key in sops for reauthentication |
| `anix.tailscale.authKeyFile` | null | Path to an auth key file used in `authkey` mode |
| `anix.tailscale.authKeySecret` | `tailscale-authkey` | Secret name for the Tailscale auth key |
| `anix.t2.stayAwakeOnBattery` | false | Keep a T2 host awake on lid close on battery |
| `anix.t2.enableIGPU` | true | Enable the T2 Intel iGPU |
| `anix.recovery.initrdPort` | `4597` | Initrd remote unlock SSH port |
| `anix.recovery.windowsFallback` | false | Arm Windows fallback outside Windows coexistence mode |
| `anix.secrets.present` | `{ }` | Present optional secrets grouped by feature |
| `anix.windows.enable` | false | Windows coexistence; requires the recovery feature |

## Paths and labels

| Path or label | Meaning |
| --- | --- |
| `/etc/anix` | Root-owned git repository for the host configuration |
| `/etc/anix/hosts/<host>.nix` | Managed host option file |
| `/etc/anix/flake.nix`, `/etc/anix/flake.lock` | Host flake and lockfile |
| `/etc/anix/.sops.yaml`, `/etc/anix/secrets/secrets.yaml` | sops recipient rules and encrypted secrets |
| `/etc/nixos` | Symlink to `/etc/anix` |
| `/var/lib/anix` | Host state directory |
| `/var/lib/anix/secrets/age.key` | Host age key, mode 0600 |
| `/var/lib/anix/secrets/recovery.key` | Recovery key generated by `anix secrets recovery`, mode 0600 |
| `~/.config/punktfunk/web-password` | Punktfunk web console password file (`PUNKTFUNK_UI_PASSWORD=<value>`, mode 0600) |
| `/var/lib/anix/backups/<timestamp>` | Conversion backup of `/etc/nixos`, mode 0700 |
| `/var/lib/anix-build`, `/var/lib/anix-tmp` | Nix build and temp directories |
| `/boot/efi/anix/recovery.conf` | Planned initrd recovery credentials on `ANIXESP` |
| `ANIXESP` | FAT32 ESP label used by anix |
| `ANIXCFG` | FAT32 installer config partition label |
| `anix-installer.toml` | Config file on `ANIXCFG` |
| `%LOCALAPPDATA%\anix` | Windows NixOS-WSL image directory |
| `C:\ProgramData\awin` | Windows staging journal and bundle directory |

## Environment

| Variable | Meaning |
| --- | --- |
| `ANIX_CONFIG_DIR` | Override the configuration root, default `/etc/anix` |
| `ANIX_HOST` | Override the host name used for configuration files |
| `ANIX_FLAKE` | Flake reference used by the bootstrap scripts |
| `ANIX_INSTALL_FALLBACK` | Set to `1` to start `anix-install-fallback.service` when `anix install` fails in the live installer |
| `ANIX_INSTALL_TIMEOUT` | Live installer timeout in seconds, default `14400` |
| `ANIX_STATE_DIR`, `ANIX_VAR_LIB` | Override the state directory, default `/var/lib/anix` |

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | The command finished or every doctor check passed |
| 1 | The command or a doctor check failed |
| 2 | Bad usage, an invalid value, or a command that is still scaffold |

Clap rejects invalid usage with exit 2. `anix doctor` exits 1 when any check
fails; warnings do not fail the report. Scaffold commands exit 2 with
`anix <command> is not implemented in this scaffold`.

## Scripts

| Script | Purpose |
| --- | --- |
| `installer/bootstrap.sh` | Linux bootstrap: installs Nix when missing and runs the flake CLI |
| `installer/windows/bootstrap.ps1` | Windows bootstrap for NixOS-WSL import and install |
| `installer/windows/stage.ps1` | Windows coexistence staging with journal, BitLocker handling, and rollback |
| `tests/check.sh` | Repository gate; `--fast` runs CLI and Node tests, `--docs` runs docs and typos |
