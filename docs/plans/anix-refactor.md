# anix refactor plan

Status: revised after oracle review; no implementation yet.

## Goal and scope

`anix` is a NixOS-first flavor, standalone flake-based distro, and companion CLI, primarily a NixOS installation with optional NixOS-WSL and T2 Mac NixOS support. It supports fresh installs, existing-NixOS conversion, in-OS remote install/reinstall, zero-touch media, and netboot. The live installer can be driven completely remotely when an OS, network boot, or prepared media is available. The existing bare-metal workflow is folded into this design, including Windows coexistence, BitLocker-safe staging, boot health, and initrd recovery.

Deliverables:

- minimal root with purpose-grouped Nix, package, CLI, installer, config, docs, and test areas;
- Den-based profiles/features with a thin `/etc/anix` host flake per machine;
- a clean Rust rewrite of the `anix` CLI for install, conversion, remote install, host configuration, secrets, desktop, netboot, hardware, and Windows/WSL helpers;
- preserved and hardened bare-metal/Windows recovery behavior;
- generic and T2 ISO releases, VM-backed CI, and docs.

Non-goals and removals:

- No nix-darwin, macOS, iOS, Apple Passwords, Homebrew/MacPorts, Mac builder/NFS, or macOS host features. T2 coexistence prerequisite docs for macOS Recovery/Disk Utility are allowed; there is no macOS host support.
- No Herdr integration/plugins/config, Nuvio, `vscode-cli`, `code-tunnel`, VS Code editor configs, or `ttt-editor`.
- No legacy `local/` support or migration command (clean break).
- No remote fleet lifecycle management; `--remote` is limited to install/convert/reinstall orchestration and preflight.
- No native Windows `anix.exe`; Windows helpers are part of the Linux CLI via WSL interop, plus a PowerShell staging helper where Windows-side staging must run before WSL.
- No in-place Ubuntu-WSL bootstrap; Windows bootstraps NixOS-WSL directly. Non-NixOS Linux can be a remote kexec install source but not a converted/config-managed target.
- No Hydra launcher, no Playnite/Wine. Gaming uses Heronite as primary Playnite-like frontend plus Heroic, Lutris, BoilR, and Steam backends.
- Branding is always lowercase `anix` in names, CLI, docs, metadata, and artifacts. `system.nixos.distroName = "anix"`, `system.nixos.distroId = "nixos"`. Fixed FAT partition labels (`ANIXESP`, `ANIXCFG`) and the legacy Windows staging path `C:\ProgramData\awin` are intentional exceptions.

## Repository layout

Root entries are limited to files `flake.nix`, `flake.lock`, `README.md`, `LICENSE`, `.gitignore`, `.gitattributes`, the `.github/` directory, and the directories below.

Directories:

- `nix/` — Den aspects, options, profiles, features, adapters, host builder, templates, generic CI hosts, hardware metadata.
- `pkgs/` — retained Nix packages and overlays.
- `cli/` — Rust `anix` crate, tests, fixtures.
- `installer/` — generic and T2 ISO configs, netboot configs, live modules, `bootstrap.sh`, `windows/bootstrap.ps1`, `windows/stage.ps1`, Windows staging/interop assets.
- `config/` — repo tooling configuration: `.editorconfig`, `.shellcheckrc`, `.vale.ini`, `typos.toml`, `styles/`, `.sops.yaml.example`, `githooks/`, editor/tool config.
- `docs/` — guides, reference, architecture, contributor guidance (including moved `AGENTS.md` content), assets.
- `tests/` — NixOS VM tests, CLI/e2e tests, shell/PowerShell tests, OpenCode plugin tests, fixtures, `check.sh`, value checks.

Root entry fates:

- `.githooks/` moves to `config/githooks/`; docs/agent setup uses `git config core.hooksPath config/githooks`.
- `.ignore` is removed or moved under `config/`; `.vscode/` is removed with VS Code configs.
- Root `install.sh` and `install.ps1` are removed; public bootstrap paths become `installer/bootstrap.sh` and `installer/windows/bootstrap.ps1`; docs and raw URLs update.
- `.github/` stays at root; remove macOS/Ubuntu-WSL action helpers and update workflows.
- `AGENTS.md` content moves under `docs/` so the root whitelist holds.
- `assets/` (empty) and top-level `hosts/`, `modules/`, `home/`, `overlays/`, `scripts/` are removed after migrating content into `nix/`, `pkgs/`, `tests/`, and templates.
- Upstream contains no personal host names or hardware; machines keep their own configs in `/etc/anix`. Upstream ships generic templates and generic CI hosts (`ci-base`, `ci-server`, `ci-t2`, `ci-wsl`).
- Static checks enforce the root whitelist, reject legacy paths, and reject personal names/SSIDs/disk details in upstream files.

## Host and flake architecture

### Upstream flake

- Den + flake-parts under `nix/`; aspects for profiles/features; adapters for NixOS/NixOS-WSL and system/Home Manager.
- `nixpkgs` follows `punktfunk/nixpkgs` globally so Punktfunk packages and `gamescopeHdr` use the cache. `inputs.punktfunk.url = "git+https://git.unom.io/unom/punktfunk?ref=nix-stable"`. Never set `inputs.punktfunk.inputs.nixpkgs.follows`.
- Inputs include anix, Den, flake-parts, nixpkgs (via punktfunk), home-manager, sops-nix, nixos-wsl, nixos-hardware, rex, rust overlay, Heronite, Hyprland plugin pin, retained upstream tool inputs (including `rom` for output prettifier unless replaced). Remove nix-darwin/darwin nixpkgs, nix-homebrew, Herdr/plugin pins, ttt-editor.
- Exports: Den-aware host builder (`anix.lib.mkHostFlake`), NixOS modules, `packages.x86_64-linux.*` (CLI, packages, ISO, T2 ISO, netboot), `checks.x86_64-linux.*`, templates.
- Host builder API contract:
  - thin host flake has input `anix` only (plus any optional inputs the host adds):
    ```nix
    {
      inputs.anix.url = "github:win0na/anix";
      outputs = { self, anix, ... }:
        anix.lib.mkHostFlake {
          host = "host";
          modules = [ ./hosts/host.nix ] ++ (if builtins.pathExists ./hosts/host.custom.nix then [ ./hosts/host.custom.nix ] else []);
        };
    }
    ```
  - outputs: `nixosConfigurations.<host>`, lightweight `anixConfigurations.<host>.json` (typed host options/config snapshot, schema-validated, no full system build) plus optional `formatter`.
  - CLI evaluates `nix eval --json .#anixConfigurations.<host>.json` for read-model and `path:/etc/anix#nixosConfigurations.<host>` for switch/build; it never parses Nix text. Host builder API and input graph are validated in the Pass 1 dependency spike before configuration code is mass-moved.
- `/etc/anix`: root-owned git repo 0755; `/etc/nixos` symlink; `/var/lib/anix` state 0700.
  - `flake.nix`, `flake.lock`, `hosts/<host>.nix` (CLI-managed typed host options: profiles, features, users, ssh keys, secrets declarations, hardware/storage), optional unmanaged `hosts/<host>.custom.nix`, `.sops.yaml`, `secrets/secrets.yaml`.
  - CLI reads current options from `anixConfigurations`, rewrites fully managed host Nix; optional `custom.nix` is imported for overrides. Auto-commit every CLI change: write temp/rename, `git add`, commit with configured identity and optional signing, log hash; commit failure aborts switch/eval unless `--dry-run`; `--dry-run` uses a temporary staging tree/`path:` evaluation without committing. Never stage secrets plaintext (encrypted only).
- Sops optional-secret mechanism: each feature declares its secret schema (name, required/optional, description, prompt type). CLI ensures `.sops.yaml` recipients and encrypted file entries; missing optional secrets are represented by a generated metadata file (`secrets/present.nix` or equivalent) so Nix evaluation never reads decrypted files. Host modules declare only present `sops.secrets.<name>` entries and refer to secret paths, not eval-time plaintext checks. CLI secret commands avoid secret values in argv or temp plaintext (use stdin/TTY/sops edit/exec patterns; 0600 temp only when unavoidable, immediately removed).

## Profiles and features

Validation rules: `remote-desktop` and `desktop` share the Hyprland aspect; `gaming` requires `desktop` (wizard adds it or rejects); `remote-desktop` host is autologin; `desktop`-only prompts at greetd unless `anix.desktop.autologin` override; Windows coexistence requires `recovery` feature; WSL Windows-host Tailscale mode disables in-WSL base Tailscale; invalid combinations fail eval with actionable messages.

### base

- Boot: systemd-boot UEFI, configuration limit 4, boot counting tries=3, kernel params `panic=10`, `watchdog_thresh=30`; TPM2 crypttab option when storage uses LUKS/TPM; initrd modules per hardware.
- Storage defaults: LUKS2 + btrfs root partition with subvolumes `@`, `@home`, `@nix`, `@var`, `@swap`, swapfile + zram, labels `anix-luks`/`ANIXESP`; wizard alternatives ext4, unencrypted, GRUB/BIOS (hybrid ISO supports BIOS and UEFI; tests cover both or wizard hides unsupported path). TPM2 PCR policy documented (PCR7 with Secure Boot off has tampering caveat); separate passphrase keyslot always enrolled; TPM2 failure never aborts install; LUKS passphrase user-chosen or generated, printed once + optional export, not treated as a sops secret.
- Nix settings from current host carried forward generically: experimental features flakes, anix cachix substituter/trusted key, trusted-users, `auto-optimise-store = true`, `build-dir = /var/lib/anix-build`, `TMPDIR = /var/lib/anix-tmp`, `builders-use-substitutes = true`, hourly GC delete older than 3d; tmpfiles create build/tmp dirs 0755/0700 (avoid tmpfs build SIGBUS); remove Mac distributed builder/buildMachines.
- Hardware/graphics: `hardware.graphics.enable`, libva/libva-utils/mesa, Intel media driver, VAAPI/Vulkan support for AMD/Intel, redistributable firmware, CPU microcode; hardware detection via hardware feature/wizard.
- Network: NetworkManager on NixOS/T2; Wi-Fi secret schemas; WSL uses NixOS-WSL networking (below).
- Users/security: primary user (created in wheel; existing groups/sudoers preserved on conversion), `mutableUsers = true`, console password wizard asks conditionally (desktop or opt-in; headless may lock until set). SSH key-only port 22, `PasswordAuthentication = false`, `KbdInteractiveAuthentication = false`, `PermitRootLogin = "no"`, passwordless sudo for wheel.
- Firewall/SSH policy: firewall enabled; `services.openssh.openFirewall = false`; allow TCP 22 only from tailnet interfaces (`networking.firewall.interfaces.tailscale0.allowedTCPPorts = [ 22 ]` or nftables `iifname "tailscale0"` plus IPv4/IPv6 Tailscale ranges); no LAN SSH unless a documented opt-in option; Tailscale SSH disabled. WSL Windows-host Tailscale mode is an explicit exception: Windows owns the tailnet and WSL SSH exposure follows the documented Windows firewall/forwarding rules instead of `tailscale0`. Live ISO policy is separate: allow SSH on a configured bootstrap interface/tailnet for zero-touch; ephemeral keys only, creds RAM-only, never copied to target.
- Tailscale: always-on in base, except explicit WSL Windows-host mode override. Wizard chooses login URL or auth key and whether to store auth key in sops. First-boot auth rules: if installed with auth key/login during wizard, copy authenticated node state into target `/var/lib/tailscale` or use stored key; if no stored key and node not authenticated, first boot runs `tailscale up` and requires console login URL; headless/remote/zero-touch installs require auth key at install (ephemeral key used then discarded unless storing selected); otherwise warn/require opt-in. Zero-touch ephemeral keys never reused as host reusable keys.
- Secrets: sops-nix + age host; encrypted files in `/etc/anix`; host age key `/var/lib/anix/secrets/age.key` 0600; recovery key `/var/lib/anix/secrets/recovery.key` 0600; recovery key print-once + optional `--recovery-out` (0600; explicit overwrite policy) + host copy; avoid secrets in JSON/logs; recovery operations require TTY or explicit path.

### remote-desktop

- Hyprland + UWSM + `xdg-desktop-portal-hyprland`; PipeWire audio; greetd autologin when enabled (override option); headless session startup verified in VM.
- Punktfunk host/web/scripting enabled, GameStream off, `openFirewall = false`; firewall allows required Punktfunk ports only on tailnet (`iifname "tailscale0"` / Tailscale IPv4+IPv6 ranges). Verify exact ports/commands in Pass 1 spike (expected: TCP 47990/47992/47993, UDP 9777/9778/5353); no hand-written nftables where NixOS interface rules compose.
- `desktopSession = true`, `autoStart = true` headless, linger, input/punktfunk groups; virtual displays auto-created; remove Sunshine, `sunshine_sink`, `HEADLESS-0`, `anix-display-mode`.
- HDR/gaming: `gamescopeHdr = true` (exact nixpkgs pin), pin/build punktfunk Hyprland HDR plugin for Hyprland 0.57+; SDR fallback documented.
- Web console password: user-chosen or generated, stored in sops, rendered root-readable (never Nix store); `anix desktop password --rotate`. Pass 1 spike verifies upstream Punktfunk password integration path; fallback documented if upstream lacks direct option.

### desktop

- Local Hyprland desktop shared aspect, UWSM, portals, PipeWire, greetd prompt for desktop-only hosts unless override; local apps/settings carried from generic home config after macOS/Herdr/VS Code cleanup.

### dev (Rex-forward)

- Rex primary; keep Rex, Rex TTT Lua modules, TTT core/settings/plugins (not ttt-editor), OpenCode + Headroom + DCP fix + Rea MCP, Ghostwriter + writing/agent skills, Rea, Blood, Kuna, HLI, rootshell wrappers, retained dev packages.
- Remove all Herdr packages/plugins/config and activation hooks, Herdr OpenCode/UI entries, Nuvio, `vscode-cli`, `code-tunnel` service, `home/default/editors` VS Code configs/extension lists, `ttt-editor`; clean docs/packages for removed items.
- Remove Code Mode agents from OpenCode's config: drop `experimental.codemode_agents` from the OpenCode config and agent instructions; launch OMO Slim agents directly with the `subagent` tool instead of Code Mode `agent()`/`agent.start()`.
- Feature-declared secret schemas for common dev keys (Apify, HCLI, etc.); wizard asks host essentials + common dev keys with skips.

### gaming (optional feature)

- Off by default; enabled in the user's own host configs and in generic CI server/T2 combinations.
- Steam with Gamescope Gaming Mode session, Proton-GE, MangoHud, GameMode, Heronite primary (flake input, module, cache), Heroic, Lutris, BoilR. No Hydra, Playnite/Wine, Pegasus by default. Steam session appears alongside Hyprland; docs for switching/streaming; Heronite youth/fallback documented. Unfree allowance for Steam/Heronite as needed.

### t2 (hardware)

- `nixos-hardware.nixosModules.apple-t2`, `hardware.apple-t2.kernelChannel = "latest"` (verify exact option), Touch Bar support, initrd keyboard/trackpad modules (`t2bce-vhci` etc.), `enableIGPU` for AMD 5300M model, prefer Intel VAAPI for Punktfunk, document AMD dGPU power/heat/PRIME.
- Firmware: `hardware.apple-t2.firmware.enable` with `brcm-firmware` (fixed-output/network fetch from Apple macOS recovery image; unfree; pin version in Pass 1 spike); `nixpkgs.config.allowUnfree` for T2 builds; bundle firmware in T2 ISO by default; build option for no-firmware artifact; licensing/redistribution documented.
- Partitioning: macOS Disk Utility creates free space (APFS is not shrunk by the Linux installer); wizard selects existing free space. Default creates a dedicated new FAT32 ESP labeled `ANIXESP` in that free space and leaves the existing macOS EFI partition untouched; systemd-boot installed there. Pass 1 spike verifies T2 Startup Manager can boot a dedicated ESP; if not, a documented explicit-confirmation fallback adds `EFI/anix` to the existing Apple ESP after backup while preserving all macOS files/boot order (never automatic). T2 never wipes macOS; no whole-disk T2 mode.
- Stay-awake hybrid: AC default lid-close stays awake; battery lid-close suspends unless `stayAwakeOnBattery = true`; critical-battery action; docs battery/thermal/suspend caveats. Opening lid restores local display; closing keeps remote online when allowed.
- One-time local prep: macOS Recovery Startup Security (No Security + allow external boot) and partitioning; optional remote macOS prep instructions/scripts when macOS reachable, noting firmware changes may still need local Recovery. No T2 netboot dependency.

### recovery (optional feature; required for Windows coexistence; enabled in at least one CI host)

- `recovery.enable` controls hardened paths; boot-health/fallback part of this feature (not base).
- TPM2 unlock plus recovery passphrase; initrd remote unlock over Wi-Fi/Tailscale SSH (default initrd port 4597, configurable) with bounded retries/fallback passphrase.
- Initrd boot credentials design:
  - Separate ephemeral initrd SSH host key and authorized initrd keys (authorized keys from host/user or generated), Wi-Fi PSK supplied from feature secrets, and a separate ephemeral/short-lived Tailscale auth key (never the host's reusable key).
  - Provisioned/rotated/removed via `anix secrets initrd init|rotate|remove|status` (or equivalent subcommand under `anix secrets`), writing config to `/boot/efi/anix/recovery.conf` on ANIXESP with root-only mount permissions (`umask=0077`). TPM2 sealing used when available; on hosts without usable TPM2 (T2), plaintext-on-ESP exposure is explicit and documented; CLI refuses destructive removal without confirmation; missing/rotated credentials tested.
  - Initrd config is read at boot; no secrets in world-readable Nix store; remove clears config; `recovery-hold` honored; initrd fallback one-shot counter reset after successful boot.
- Boot health/trial: verify Tailscale + SSH health; arm NixOS BootNext while pending; return to Windows if unhealthy before promotion; `/var/lib/anix/promote` promotes NixOS first in BootOrder and stops arming; promoted hosts stay on NixOS; matching boot-health and fallback behavior.
- Live installer hardening: bounded install timeout (configurable; default 4h), OnFailure fallback service timeout (~480s) wipes staging secrets and returns to Windows if Windows entry exists and recovery/dual-boot mode is active; zero-touch/headless modes must not fall back to Windows unexpectedly (configurable/no Windows fallback). Recovery hold prevents wipe/reboot.

### WSL and Windows interop

- NixOS-WSL first-class; `installer/windows/bootstrap.ps1` minimal PowerShell downloads pinned NixOS-WSL image, imports/updates/reuses safely (old import/update checks), calls `anix install` inside WSL. No Ubuntu in-place bootstrap.
- No native Windows `anix.exe`; `anix windows ...` runs in WSL and invokes `powershell.exe`/`netsh`/`wsl.exe` through interop with confirmations. Port old helper capabilities: firewall, interop, keepalive, tsshd/tssh helper, Tailscale status/setup, stage.
- WSL Tailscale modes:
  - In-WSL (default): base Tailscale runs inside WSL; preserve old NixOS-WSL DNS design—`wsl.wslConf.network.generateResolvConf = false`, `services.resolved` DNS `10.255.255.254` + fallback `1.1.1.1`/`8.8.8.8`; CLI edits `.wslconfig` network DNS-tunneling/mirrored/NAT settings safely preserving comments/symlinks and requires `wsl --shutdown` checkpoint (exit code/instructions); firewall allows WSL localhost relay source `127.0.0.1` where needed; interop PATH handling documented.
  - Windows-host Tailscale (wizard option): in-WSL Tailscale disabled; Windows node owns tailnet; WSL networking/firewall/port-forwarding requirements and interop diagnostics documented; base always-on Tailscale exception is explicit.
- Windows staging for bare-metal: `installer/windows/stage.ps1` is retained (not reduced to a stub) with `-DryRun`, BitLocker validation/suspend/verify (fail closed on unknown/in-progress), journal, ACL restricted `C:\ProgramData\awin`, `-Reset`, `-ForceRollback`, rollback resume; invoked by `anix windows stage` via interop or run standalone as `stage.ps1` from Windows before WSL exists (not a native `anix.exe`). Boot chain: shrinks C: for dedicated 1GB ESP + 4GB staging partition/free space, writes systemd-boot/EFI to new ESP, stages payload/config on staging (secrets ephemeral/short-lived, RAM-only after load, wiped on exit/failure), arms one-shot BootNext, live installer runs, boot-health returns Windows if unhealthy, promotion switches BootOrder; Windows Boot Manager/ESP preserved; BitLocker resume on rollback. Windows mode requires `recovery` feature. ANIXCFG is not used for Windows staged boot; it remains for USB/zero-touch and netboot config schema.

## CLI (Rust rewrite)

- New crate `cli/`, binary `anix`; clap + gh-style wizard/help; `--yes`, `--dry-run`, `--json`; no secret values in argv/logs; completions.
- Commands (no `migrate`): `install [--remote]`, `convert [--remote]`, `reinstall [--remote]`, `switch`, `boot`, `test`, `rollback`, `update`, `status`, `doctor`, `profile list|add|remove`, `feature list|enable|disable`, `secrets init|edit|add-host|remove-host|rotate|recovery|doctor|initrd ...`, `desktop status|web|pair|password`, `hardware detect`, `netboot build|serve`, `installer media|config`, `windows status|firewall|interop|tsshd|tailscale|keepalive|stage`, `completions`.
- `update` updates `flake.lock` (anix/punktfunk/nixpkgs) then switches by default; `--no-switch`, `--dry-run`, `--json`. `switch` rebuilds current lock; `boot`/`test`; rollback/generations handled via switch/rollback/status.
- `convert`: full takeover; preflight reads existing system config (flake or channel, `hardware-configuration.nix`, eval if available) and preserves existing `fileSystems`, `swapDevices`, LUKS/crypttab/initrd/TPM settings, bootloader, kernel params, initrd settings, primary user groups/wheel and SSH state; rejects unsupported storage/boot with clear message rather than rewriting to default layout. Archives `/etc/nixos` to `/var/lib/anix/backups/<timestamp>` 0700, writes thin `/etc/anix` flake/host, preserves `stateVersion` and existing accounts via `mutableUsers`, copies SSH host keys/authorized_keys, sops/age setup, links `/etc/nixos`, reports old services/packages without importing packages. Tests cover ext4+GRUB, LUKS+btrfs, existing TPM.
- `install --remote`/`convert --remote`/`reinstall --remote`: controller SSHes from any supported controller host; preflight root SSH, x86_64, network, disk/filesystem safety, confirm destructive operations (typed confirm unless `--yes`); conversion runs in-place; reinstall packages artifacts, stages secret config in RAM/tmpfs `/run` (not kernel cmdline), kexecs into installer with controller SSH public key + network config, reconnects to existing address/Tailscale ephemeral node, retries discovery, aborts safely if kexec load fails; failure leaves/recovers old OS where possible; T2 has no netboot fallback; destructive reinstall requires explicit confirmation and wipes. VM kexec test.
- `install` wizard: detects live ISO/zero-touch/current NixOS? Fresh install; profile/feature selection, storage mode (single disk, alongside Windows, T2 free space with dedicated ESP), user/console password conditional, secrets prompts by feature schema, LUKS passphrase user/generate, Tailscale auth mode, recovery setup; writes host config, installs, arms boot, verifies health; zero-touch waits for remote commands.
- `installer media|config`: builds USB/ISO + separate ANIXCFG FAT32 partition or writes config partition; destructive device confirmation, refuses mounted/system/live/ANIXCFG disks, selection by by-id/serial, partition diff shown, ANIXCFG mounted `ro,nosuid,nodev,noexec`, strict TOML schema, public SSH keys only, no private keys; ephemeral Tailscale key.
- `netboot`: `anix netboot build` secret-free Nix store kernel/initrd + output dir outside store with mode-0600 secret config appended as extra initrd cpio, writing the final combined secret-bearing initrd outside the store with mode 0600; `serve` explicit bind address, warns; docs PXE/UEFI HTTP. Embedded config only, no URL fetch. Config schema shared with ANIXCFG.
- `secrets initrd`: provisioning/rotation/removal for optional recovery boot credentials as above.
- `windows`: interop helpers; `stage` calls Windows staging helper; bootstrap PowerShell is minimal for initial import/pre-WSL.
- `installer/bootstrap.sh`: minimal Linux/NixOS bootstrap installing Nix if needed and running flake CLI; refuses unsupported platforms; remote install path documented.
- Feature-declared secrets prompt host essentials + common dev keys; console password conditional.

## Installer, remote, netboot, T2

- Generic x86_64 live ISO (hybrid BIOS/UEFI) with CLI wizard, SSH+Tailscale live access, console; T2 ISO variant (apple-t2 + bundled firmware default, no-firmware build option); netboot artifacts; minimal bootstrap shims.
- ANIXCFG: FAT32 labeled `ANIXCFG` on same USB or separate disk; `anix-installer.toml` schema (host tag, network DHCP/Wi-Fi/static, SSH public keys, ephemeral Tailscale auth key, no private keys); mounted read-only; RAM-only secrets; never copied to target; wiped on reboot. Zero-touch waits for remote operator (`anix-installer-<tag>`) and never changes disks automatically.
- Live installer timeout/fallback behavior bounded as above, with Windows fallback only in compatible mode; staging wipe; no secret leakage.
- Storage wizard defaults and alternatives as base; T2 free-space/dedicated ESP; Windows mode partition chain; disk safety guardrails.
- Direct netboot for hosts whose firmware supports PXE/UEFI HTTP; T2 relies on in-OS conversion/reinstall or one-time local prep/media; zero-touch media covered; remote without physical access to USB explained in docs.
- Punktfunk/T2/gaming docs and manual hardware checks.

## CI, tests, releases

- Local/CI gate: root whitelist/layout; no personal names/SSIDs; nixfmt; cargo fmt/clippy/test; bash -n/shellcheck with explicit config; PowerShell parse/PSScriptAnalyzer/Pester where feasible; docs budgets/Vale/typos; generated reference drift; Nix eval of all CI hosts/profiles; build CLI/packages/ISO/T2 ISO/netboot drvPaths; module assertions.
- VM tests: fresh ISO install smoke; conversion (existing NixOS ext4/GRUB and LUKS/btrfs with TPM via swtpm/OVMF) + reboot assertions; lifecycle switch/test/boot/rollback/generations; user services/Tailscale/SSH; Hyprland config/headless; Punktfunk unit/config presence (no real streaming); kexec remote install VM; profile matrix: `ci-server` (base+remote-desktop+desktop+dev+gaming+recovery), `ci-t2` (+t2), `ci-wsl` (base+dev), `ci-base`; netboot artifact boot where feasible; T2 ISO eval/build + generic UEFI boot only; WSL config eval; no WSL2 on hosted Windows.
- Offline CI strategy for Tailscale: VM tests do not need live tailnet; use config/unit assertions and an optional live-tailnet job or mock/Headscale if feasible; no real secrets in CI artifacts or git; ephemeral test keys only.
- Port legacy invariants: BitLocker unknown-state refusal/suspend/verify/rollback simulations; staging wipe/ACL/journal; initrd fallback/counter/recovery-hold; network/Tailscale bounded retries; boot-health/promotion; PowerShell tests where pwsh available.
- CI jobs split fast (eval/Rust/static/docs/PowerShell) and slow VM jobs on `ubuntu-24.04`; check `/dev/kvm`, retry/limit guests; cache via Cachix/action; tags build generic + T2 ISO (with firmware + no-firmware optional) with checksums; source flake/CLI packages; split >2GB artifacts.
- Cannot test real T2 hardware, real WSL2 import/interop, real Punktfunk/GPU/HDR streaming, real BitLocker Windows install; manual verification docs.

## Delivery passes

- Pass 0: rename branch `refactor/nixos-distro`, close current PR; create layout, root whitelist, move configs/tooling/packages/docs, delete obsolete macOS/Herdr/Nuvio/vscode-cli/local pieces, basic CI/static checks; signed commit.
- Pass 1: dependency/API spikes before mass move: Den host builder + lightweight anixConfigurations eval; punktfunk pin/module/options/ports/password path/HDR plugin; Heronite flake/module/cache; T2 nixos-hardware module/firmware/Touch Bar/ESP Startup Manager; sops optional-secret schema; Tailscale first-boot/WSL config edit; netboot/kexec secret cpio; VM test harness feasibility. Then skeleton flake + CLI dispatch + base/templates/CI hosts + minimal eval gate; signed commit.
- Pass 2a: base + profiles/features (desktop, remote-desktop, dev, gaming, t2, recovery, WSL/Windows), secrets/age/sops/recovery flows, managed /etc/anix config/auto-commit, CLI commands; oracle gate.
- Pass 2b: installer/storage/LUKS/TPM/wizard, conversion full takeover with storage preservation, zero-touch ANIXCFG, netboot build/serve, remote kexec, Windows staging/BitLocker/boot-health/initrd recovery ports; oracle gate.
- Pass 2c: T2 ISO/firmware/stay-awake, WSL/Windows interop helpers, Punktfunk/HDR/gaming polish, docs; oracle gate.
- Pass 2d: VM/CI matrix, compatibility/hardening, release artifacts, docs gates, manual verification docs, final signed commits, open new PR.
- Run gates and signed commits at each pass; push every implementation commit immediately so the user can review remotely (do not wait for CI); continue work after the commit; keep known-issues list.

## Audit and oracle follow-up status

Addressed from oracle review:

- conversion preserves storage/boot/identity rather than applying default layout;
- Windows coexistence boot chain/partition/staging helper/BitLocker/boot-health explicitly defined;
- base firewall/SSH tailnet-only policy and live ISO policy defined;
- Tailscale first-boot rules, WSL DNS/.wslconfig/Windows-host mode defined;
- T2 dedicated ESP/free-space policy and firmware module/unfree details defined with verification spike;
- optional recovery initrd credential provisioning/CLI/schema/security defined;
- netboot secret-free store + CLI secret initrd bundle and kexec handoff/recovery defined;
- host flake builder contract, eval output, git staging/auto-commit, sops optional-secret mechanism defined;
- root whitelist fates including `.githooks`, `.ignore`, `.vscode`, root bootstrap scripts and personal data scrubbing captured;
- base Nix settings/build dirs/GC/graphics/VAAPI/microcode captured;
- CI offline Tailscale/TPM/recovery host, security guardrails, and pass sequencing captured.

Pass 1 spikes still to validate (not user decisions): exact Den host builder API and input follows graph; punktfunk password integration/plugin pin/ports; Heronite package/flake validity; T2 module/firmware/Touch Bar/ESP behavior; sops optional-secret evaluation; Tailscale/WSL `.wslconfig` behavior; kexec/initrd bundle and VM test harness.
