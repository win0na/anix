# anix iOS and CLI rescope plan

This plan rescopes anix around an iOS app and CLI-first product. The iOS app
supplies the user-mode NixOS userland and the CLI on iPhone and iPad. The CLI
and config repository supply and manage the Nix configuration for all hosts.

The plan lives on branch `plan/ios-rescope`. Implementation work runs on
`rewrite/ios-first` in each repository: the `anix` branch starts from
`plan/ios-rescope` so this plan is carried into implementation, and `anix-config`
gets its own `rewrite/ios-first` branch from the extraction commit. Both `main`
branches stay clean until the rewrite is complete and gated.

## Outcome

`anix` becomes a product with two repositories:

- `anix`, the app repository, supplies the iOS app, the Rust core, the CLI,
  runtime packaging, CI, and the config template.
- `anix-config`, a separate config repository, supplies Nix host and userland
  configuration, host inventory, secrets declarations, and personal hosts.

Every iOS device and every host is an independent entry. Sharing configuration,
secrets, services, or integrations is optional. An account can define defaults
for new hosts, but each host resolves its own configuration and can override
those defaults.

The iOS app is a desktop and host management hub. On iPad it runs a SwiftUI
desktop shell with top panel, dock, workspaces, guest app windows, a native
terminal, a Files-style browser, a slide-over management sidebar, and a full
host hub. On iPhone and low-memory devices it falls back to a compact hub
launcher.

## Core decisions

| Area | Decision |
| --- | --- |
| Runtime | Clean-room user-mode Linux runtime with ARM64 interpreter and optional JIT. No Linux kernel or systemd. |
| License | GPLv3-or-later for the `anix` app repository, runtime, CLI, and config template. The personal `anix-config` repository keeps its existing MIT license unless its owner relicenses it. Compatible MIT, BSD, Apache-2.0, MPL, and other GPLv3-compatible libraries are allowed after license audit. |
| Languages | Rust core and CLI workspace with SwiftUI iOS app. Native terminal uses `libghostty-vt`. |
| App identity | Display name `anix`, bundle ID `moe.winona.anix`, universal iPhone and iPad, iOS 26 and newer. |
| Distribution | Sideload first, with unsigned or ad-hoc IPAs for user re-signing through AltStore or SideStore. CI publishes the IPA, AltStore source, tarballs, and CLI artifacts. No App Store release in v1. Capabilities depend on the user's provisioning profile and degrade gracefully. |
| iOS build and test | GitHub Actions only, including the simulator. No Mac is available or required. The `xcode-27` runner runs Xcode 27.2 and XcodeGen 2.49.1, with Linux checks in a separate job. |
| Userland | User-mode adapted NixOS modules with userspace activation. Compatible parity tracked by a concrete parity matrix for every host tool group and package. |
| Local builds | First-class single-user Nix builds on device with `sandbox = false` and CPU, memory, and thermal limits. |
| Graphics | Wayland-first with a wlroots-based minimal Wayland server and a runtime host bridge, per-toplevel export to SwiftUI scenes, XWayland in v1, and VirGL plus Venus with software fallback. |
| Desktop scene model | One desktop scene owns the top panel, dock, and workspaces. Each guest window is opened as its own iOS scene with the guest surface and a minimal SwiftUI title bar. iPadOS owns scene placement, Stage Manager, and Split View; the app uses scene opening, activation, and dismissal APIs and does not promise OS-level hiding. |
| Workspaces | Named virtual desktops that group windows. Apps launch into the active workspace, and switching activates the chosen workspace's scenes and marks other workspace content inactive or dismisses those scenes. A single-scene in-app window manager remains the fallback if scene control is limited. |
| Hosts | Existing WSL host `anix` becomes `awsl`. The future NixOS PC host is named `apc`, and the Windows host and Tailscale node are named `awin`. `amac` and `amac-intel` stay. No host is named `anix`; that name is reserved for the app and project. iOS device hosts get unique `a*` names, with `aphone` and `apad` as defaults. |
| Inventory | Standalone `hosts/inventory.toml` manifest read by Nix, CLI, native core, and app. |
| Secrets | Per-host and per-device age X25519 keys plus independent SSH identities. Device user and deploy SSH keys are P-256 ECDSA in Secure Enclave where available, with Keychain-wrapped P-256 fallback. sops files list recipients explicitly. Device age keys live in Keychain with biometric access and QR recovery. |
| Config repo onboarding | Create a new repo from the app template or clone an existing config repo. One active config repo per device at a time, switchable later. |
| First run | Required local-device wizard, local device only. The wizard writes the local iOS entry to device-local storage; committing that entry to the shared inventory is optional. Remote hosts are onboarded separately later. |

## Repositories

### `anix` app repository

`anix` contains the product code and packaging:

```text
anix/
  Cargo.toml                 # Rust workspace
  crates/
    anix/                    # CLI binary `anix`
    anix-host/               # Inventory, config repo, SSH, deploy, provisioning, secrets
    anix-emu/                # Clean-room runtime and host bridges
    anix-ios/                # C FFI and Swift bindings
  apps/ios/                  # SwiftUI/UIKit iOS app
    project.yml              # XcodeGen project; generated .xcodeproj is ignored
    Package.swift            # Shared Swift modules and unit tests
    Sources/AnixCore/Generated/ # committed generated C FFI and Swift bindings
    RustLib/                 # Cargo static libraries staged during builds
  .github/workflows/         # Linux checks, simulator tests, device build, release
  .github/actionlint.yaml    # declares the xcode-27 self-hosted runner label
  templates/config/          # Nix config repository template
  nix/                       # Packaging for CLI, runtime, and iOS dependencies
  tests/                     # Rust, node, UI, and e2e tests
  docs/
  scripts/check.sh
```

`anix` owns no personal or default host inventory. It carries the template only.
The template ships with the app so new config repos match the CLI and runtime
version that created them.

### `anix-config` config repository

`anix-config` is extracted from the current anix repository with git history
preserved. It contains:

- The flake and pinned inputs that evaluate host configurations.
- `hosts/inventory.toml` plus local overrides.
- `hosts/`, `modules/`, `home/default/`, `overlays/`, and config-supporting
  packages such as tools used by Home Manager and NixOS hosts.
- sops declarations and public recipient metadata. Private keys never enter the
  repository.
- Config-side documentation and checks.

Host configurations consume the `anix` app repository as a flake input for the
CLI and, for iOS hosts, the runtime or userland packages they need. The config
repository never contains app source. The app repository never hard-codes the
personal config repository.

### Repository split and branch model

`plan/ios-rescope` holds this plan. The `anix` implementation creates
`rewrite/ios-first` from `plan/ios-rescope`, which carries the plan commits into
implementation history. The `anix-config` extraction has its own
`rewrite/ios-first` branch created from the extraction commit. Neither `main`
branch receives rewrite commits until the rewrite is complete and gated.

The split uses `git filter-repo` with `--path` and `--path-rename` selections so
file history stays with each file. Tracked ownership is split as follows:

| Content | Repository |
| --- | --- |
| New Rust workspace under `crates/`; `crates/anix` from the existing `pkgs/anix-cli` lineage | `anix` |
| `apps/ios/`, generated FFI bindings, `nix/` runtime and iOS packaging, and iOS dependencies | `anix` |
| `templates/config/`, app CI in `.github/workflows/`, app tests, app `scripts/check.sh`, app docs, and release packaging | `anix` |
| `flake.nix`, `flake.lock`, `hosts/`, `modules/`, `home/`, `overlays/`, and config or userland tool packages under `pkgs/` except the CLI lineage | `anix-config` |
| Host installers generated for hosts (`install.ps1`, `install.sh` and WSL provisioning scripts), config tests, shell checks, docs, styles, `typos.toml`, `.sops.yaml`, and encrypted `secrets/` | `anix-config` |
| `local/` overrides and uncommitted files | untracked, recreated per checkout as needed |

`anix-config` carries its own gate: inventory schema validation, Nix evaluation
of every declared host, shell and PowerShell checks, config tests, docs checks,
sops recipient consistency against `.sops.yaml` and inventory declarations, and
typos. Its template pins the `anix` flake input URL and revision and checks the
inventory schema version against the app validator. Both repositories use
signed commits and pass their gate before merge.

### Host inventory

`hosts/inventory.toml` is the committed host manifest. Nix reads it with
`builtins.fromTOML`. The CLI, native core, and app parse and validate the same
schema. Every host entry is self-contained: it carries its own class, roles,
modules, optional deploy settings, and secret references, and has no runtime
dependency on another host.

The merged inventory has three layers in order:

1. Committed `hosts/inventory.toml`.
2. An optional gitignored `local/inventory.toml` override file.
3. App device-local storage for the local iOS device entry.

A local layer may override fields of a committed entry by matching `name` or
add a local-only entry. Duplicate names within one layer fail validation.
Every merged entry must pass the same schema. The wizard writes the local iOS
device entry to device-local storage by default. Committing an iOS entry to the
shared inventory is optional and carries no device-local identifier.

| Field | Type | Rule |
| --- | --- | --- |
| `version` | integer | Top-level required value `1`. |
| `name` | string | Required, unique across the merged inventory, lowercase `a*` host name. `anix` is reserved and rejected. |
| `class` | string | Required. One of `nixos`, `nixos-wsl`, `darwin`, `ios`, `windows`. |
| `system` | string | Required for `nixos`, `nixos-wsl`, `darwin`, and `ios`; must be absent for `windows`. |
| `roles` | array of strings | Required. Validated against the config repo role registry, such as `dev`, `desktop`, `wsl`, `ios-userland`, `tailscale-endpoint`. |
| `tags` | array of strings | Optional labels for display and filtering. |
| `modules` | array of strings | Optional, default empty. Validated against the config repo module registry. |
| `secrets` | array of strings | Optional, default empty. Each value names a sops file or secret set declared in the config repo. |
| `deploy` | table | Allowed for `nixos`, `nixos-wsl`, and `darwin`; rejected for `ios` and `windows`. Fields: `transport = "ssh"` required; `user` and `port` optional with default port 22; `host_key` optional until the first verified connection, then pinned as a SHA-256 host key fingerprint. |

Example shape:

```toml
version = 1

[[hosts]]
name = "awsl"
class = "nixos-wsl"
system = "x86_64-linux"
roles = ["dev", "wsl"]
tags = ["personal"]
modules = ["base", "dev"]
secrets = ["hosts/awsl.yaml"]

[hosts.deploy]
transport = "ssh"

[[hosts]]
name = "apc"
class = "nixos"
system = "x86_64-linux"
roles = ["desktop"]
tags = ["personal"]
modules = ["base", "desktop"]
secrets = ["hosts/apc.yaml"]

[hosts.deploy]
transport = "ssh"

[[hosts]]
name = "amac"
class = "darwin"
system = "aarch64-darwin"
roles = ["desktop"]
tags = ["personal"]
modules = ["base", "desktop"]
secrets = ["hosts/amac.yaml"]

[hosts.deploy]
transport = "ssh"

[[hosts]]
name = "amac-intel"
class = "darwin"
system = "x86_64-darwin"
roles = ["desktop"]
tags = ["personal"]
modules = ["base", "desktop"]
secrets = ["hosts/amac-intel.yaml"]

[hosts.deploy]
transport = "ssh"

[[hosts]]
name = "aphone"
class = "ios"
system = "aarch64-linux"
roles = ["ios-userland"]
tags = ["personal"]
modules = ["base", "ios-userland"]
secrets = ["hosts/aphone.yaml"]

[[hosts]]
name = "awin"
class = "windows"
roles = ["tailscale-endpoint"]
tags = ["personal"]
modules = []
secrets = []
```

The `windows` class records provisioning and Tailscale endpoint metadata for
`awin`. It is not a NixOS host and has no `system` or `deploy` table.

Validation runs in the config repo gate and in the CLI. It rejects duplicate
names, unknown classes, missing required systems, systems on `windows`,
unknown roles, modules, or secret declarations, `deploy` tables on unsupported
classes, and the reserved name `anix`. The template ships schema version `1`
with one non-colliding example entry per class using `example-nixos`,
`example-wsl`, `example-darwin`, `example-ios`, and `example-windows` names.

### Host naming and migration

The existing WSL host `anix` is renamed to `awsl`. The future NixOS PC host is
named `apc`, and the Windows host is named `awin`. No host is named `anix`; the
app, project, and CLI keep that name. Host names are disambiguated by command
argument position, as in `anix rebuild apc`.

Host-derived values rename as follows:

| Item | Before | After |
| --- | --- | --- |
| WSL host directory and flake output | `hosts/anix`, `nixosConfigurations.anix` | `hosts/awsl`, `nixosConfigurations.awsl` |
| Host defaults | `anixHost` default, `networking.hostName`, Tailscale `--hostname=anix`, Rex node `rex-anix` | `awsl` values |
| Local configuration | `local/anix.toml` key `anix` | Per-host local override for `awsl` in `anix-config` |
| Windows host and Tailscale node | `apc` | `awin` |
| Shared Mac config | `hosts/amac` used by `amac` and `amac-intel` | Unchanged and still shared |
| App and project identifiers | `anix` CLI, repo paths, `ANIX_*` environment names, `anix-rex-*` launchd labels | Unchanged |

Migration includes these changes:

- Rename the current `hosts/anix` configuration to `hosts/awsl` and rename the
  `nixosConfigurations.anix` output to `nixosConfigurations.awsl`.
- Update host defaults, local config keys, paths, Tailscale hostnames, and Rex
  node names that currently assume the WSL host is `anix`.
- Create `hosts/apc` for the future NixOS PC host and `hosts/awin` metadata for
  the Windows host.
- Add `awsl`, `apc`, `awin`, `amac`, and `amac-intel` entries to
  `hosts/inventory.toml`; add local iOS entries for `aphone` and `apad` through
  device-local storage or an optional committed inventory entry.
- Keep `amac` and `amac-intel` and their existing shared host directory.
- Update CLI code, tests, bats e2e cases, docs, stubs, and `scripts/check.sh`
  references for the renamed host values.
- Preserve git history during the split into `anix-config`.
- Move encrypted secrets from gitignored `local/secrets/secrets.yaml` to
  tracked `secrets/` paths in `anix-config` after rewrapping them for per-host
  and per-device recipients. Private keys never enter git.

## Product architecture

### Rust workspace

The Rust workspace has four role-named crates:

- `anix`: the CLI binary `anix`. It keeps every existing feature group
  first-class and shares core crates with the app.
- `anix-host`: config repository management, inventory parsing, host deployment,
  SSH and Git operations, provisioning engines, Windows installer generation,
  and sops and age key workflows.
- `anix-emu`: the clean-room user-mode runtime, including the ARM64 interpreter,
  optional JIT, Linux ABI translation, virtual filesystem, guest process model,
  networking, and host bridges for input, display surfaces, audio, clipboard,
  and terminal PTYs.
- `anix-ios`: the FFI layer and Swift bindings, including App Intent operations
  and bridges to Keychain, App Group storage, iCloud, scene lifecycle, and
  background tasks.

The CLI runs in two forms on iOS. The aarch64-linux `anix` binary installs in
the guest userland and runs in a terminal. The same Rust core compiles as a
native framework for Swift and App Intents so core operations do not spawn a
guest process.

CLI command changes:

- `anix dev` owns development checks and GitHub Actions integration. It
  dispatches CI workflows, follows logs, downloads screenshot and result
  artifacts, and runs an optional Linux `xtool` build with the local SDK as
  `anix dev build`. CI owns authoritative app builds and tests.
- `anix ios` is reserved for app and device management: pairing, provisioning,
  bootstrap, config, and status.
- The existing macOS simulator subcommands under `anix ios` (`doctor`,
  `devices`, `boot`, `build`, `test`, `run`, and `shot`) are removed. The c-41
  reference name `anix ios build` is not carried over; the optional Linux
  compile check is `anix dev build`.
- Platform scope: `anix dev` runs on Linux workstations and dispatches GitHub
  Actions. Device management through `anix ios` runs natively in the iOS app
  and on Linux or macOS CLI over SSH or the local API where supported. No local
  macOS simulator path exists.
- Existing host, secrets, macOS, Rex, tools, dev integrations, and Windows/WSL
  command groups remain available. Host arguments replace the hard-coded
  `Anix` and `Amac` enum where they limit multiple hosts.

### Secret and SSH broker

Private age X25519 keys and SSH private keys live only in Keychain or Secure
Enclave. They never enter the guest filesystem, guest process memory, logs, or
the config repository. Native `anix-host` and `anix-ios` operations own
secrets, SSH authentication, Git signing, and deploy workflows behind
capability-scoped broker APIs.

The native framework exposes those operations to Swift and App Intents with
biometric confirmation or a short-lived user-approved session. The guest
`anix` CLI keeps local guest work such as Nix, files, local builds, and config
rendering. For secrets, SSH, and deploy operations it connects to the broker
through a guest-visible Unix socket at `/run/anix/broker.sock` with a
per-operation capability token. The broker performs age decryption and
rewrap, SSH agent signing, Git commit signing, and deploy authorization without
returning private key material across the socket.

When userspace activation needs decrypted values, the broker sends them over a
per-operation channel into an ephemeral guest tmpfs path. Activation consumes
and removes that path, and the values are never written to guest home, the
guest store, or logs. Tests verify that guest root cannot read host Keychain
items, private keys, or arbitrary host paths, and that expired or unauthorized
token requests are refused.

### iOS app

The iOS app is a SwiftUI app with UIKit scene lifecycle support. It owns:

- The desktop scene, top panel, dock, workspaces, launcher overview, and
  slide-over management sidebar.
- Per-window scenes for guest surfaces and native terminal windows.
- The native terminal using `libghostty-vt`.
- The unified Files-style file browser.
- The host hub, onboarding wizard, settings, runtime controls, and secret
  management.
- System integration: keyboard, pointer, clipboard, audio, notifications,
  widgets, Live Activities, App Intents, Shortcuts, URL actions, external
  displays, background tasks, and iCloud.

The app launches from an embedded bootstrap stored in the IPA. The bootstrap
contains the runtime, Nix, the CLI, and a base userland with a working shell.
Additional compatible parity packages from the parity matrix are fetched from a
binary cache, a remote builder, or built locally during setup. The IPA does not
embed the full parity closure.

### Testability

The app and `anix-ios` expose injectable protocols for the runtime, bootstrap
installer, secrets broker, config repository store, network and SSH transport,
thermal state, and clock. Debug-only launch arguments load a deterministic
fixture config repository and inventory, skip or stub bootstrap, use an
in-memory secrets broker, and disable biometric, local-network, notification,
and iCloud prompts for simulator runs.

Simulator UI tests cover the shell, navigation, workspaces, wizard, settings
and runtime panel, Files browser with fixture data, and light and dark
appearance. Simulator runs do not claim to validate Nix builds, JIT, GPU
accelerators, audio, iCloud, or external file mounts. Rust tests and physical
device checkpoints cover those paths.

### CI and simulator

GitHub Actions is the only iOS build, test, and simulator path. No Mac is
available locally, and local simulator support is dropped. The workflow mirrors
the `~/src/c-41` pattern: Xcode 27.2 selected and asserted on the `xcode-27`
runner, XcodeGen 2.49.1, generated `.xcodeproj` ignored, and actions pinned by
commit SHA.

The workflow has these jobs:

- Change filter: a `changes` job uses a path filter for `crates/**`,
  `apps/ios/**`, `templates/**`, `nix/**`, `Cargo.toml`, `Cargo.lock`,
  `apps/ios/project.yml`, `apps/ios/Package.swift`, `apps/ios/Package.resolved`,
  `scripts/**`, and `.github/workflows/ci.yml`. Docs-only changes skip the
  simulator and device jobs.
- Linux check job: runs on `ubuntu-24.04` with pinned Swift 6.4.3, Rust stable
  with rustfmt and clippy, and Vale 3.31.0 installed from checksummed archives.
  It caches Cargo and tool caches and runs `./scripts/check.sh`.
- Actionlint job: a separate job runs pinned `raven-actions/actionlint`.
  `.github/actionlint.yaml` declares the `xcode-27` self-hosted runner label.
  The Linux check job does not duplicate actionlint.
- Simulator job: runs on `xcode-27` after `changes`, only when the path filter
  matches, with a 60-minute timeout. It selects
  `sudo xcode-select -s /Applications/Xcode_27.2.app`, asserts
  `xcodebuild -version` starts with `Xcode 27.2`, installs XcodeGen 2.49.1 from
  a checksummed archive, adds the `aarch64-apple-ios-sim` Rust target, runs
  `cargo build --locked --release -p anix-ios --target aarch64-apple-ios-sim`,
  and copies the static library to `apps/ios/RustLib/`. It runs
  `xcodegen generate --spec apps/ios/project.yml` and
  `xcodebuild build-for-testing -scheme anix -destination 'generic/platform=iOS Simulator' -parallel-testing-enabled NO ONLY_ACTIVE_ARCH=YES ARCHS=arm64 ENABLE_MODULE_VERIFIER=NO`.
- Simulator runs: boot an iPad Pro 13-inch (M5) with `simctl bootstatus -b`,
  find the `.xctestrun` in DerivedData, and run unit and UI tests with
  `xcodebuild test-without-building`. Re-run key UI tests in dark appearance
  with `simctl ui ... appearance dark`, export screenshots with
  `xcresulttool export attachments`, shut down simulators in an always step,
  then repeat on an iPhone 18 Pro Max.
- Artifacts: upload a `simulator` artifact with iPad and iPhone light and dark
  screenshots, `xcodebuild.log`, and boot logs on every run. Upload separate
  `.xcresult` bundles such as `simulator-xcresult` on failure. Stop simulators
  in an always step and pin upload actions by commit SHA.
- FFI bindings: generated C headers and Swift bindings from `anix-ios` are
  committed under `apps/ios/Sources/AnixCore/Generated`. CI regenerates them
  with the pinned generator and fails on diff. XcodeGen links the Cargo static
  libraries staged in `apps/ios/RustLib/`.
- Device and release job: runs on a `v*` tag or `workflow_dispatch` after
  checks pass. It selects Xcode 27.2 on `xcode-27`, installs XcodeGen 2.49.1 on
  a fresh runner, adds the `aarch64-apple-ios` Rust target, runs
  `cargo build --locked --release -p anix-ios --target aarch64-apple-ios`,
  copies static libraries to `apps/ios/RustLib/`, and runs
  `xcodegen generate --spec apps/ios/project.yml`. It archives with
  `xcodebuild archive -scheme anix -configuration Release -destination 'generic/platform=iOS' CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY=""`,
  packages the unsigned IPA (`Payload/anix.app` zip) for AltStore or SideStore
  re-signing, records SHA-256 checksums and provenance, creates source tarballs
  with `git archive`, and builds CLI artifacts for `x86_64-unknown-linux-gnu`,
  `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`, and
  `x86_64-apple-darwin`. Windows onboarding uses the generated PowerShell
  installer script from the app; no native Windows CLI binary is required in
  v1.
- Release publication: after device build, simulator, Linux check, and
  actionlint pass, the release job validates and publishes the IPA, source
  tarballs, CLI artifacts, checksums, and AltStore `source.json` with fields
  for name, identifier `moe.winona.anix`, version, `minOSVersion` `26.0`,
  download URL, size, SHA-256, source URL, and date. Job permissions default to
  `contents: read`; only the release job receives `contents: write`.

Simulator builds use ad-hoc signing, and the release IPA is unsigned for user
re-signing. CI holds no signing certificate or secret. Local Linux checks run
`./scripts/check.sh` and do not need a Mac. The optional `anix dev build` Linux
`xtool` compile check is not evidence for UI or simulator work. A passing build
is not enough for interface changes: simulator screenshots or recorded
interactions from CI artifacts are the UI evidence.

### Runtime and userland

The runtime is a clean-room user-mode Linux runtime for iOS. It emulates guest
ARM64 instructions and translates Linux system calls to Darwin services. It runs
guest processes inside the app process model because iOS does not provide
`fork` or `posix_spawn`.

#### Isolation boundary

Guest root maps only to a dedicated per-repository, per-host directory inside
the app container, never the app container root. The guest VFS starts at that
root and applies an explicit mount table:

- Guest storage: rootfs, home, and store directories under the guest root.
- User-approved external folders chosen through the document picker or Files,
  mounted read-write or read-only by security-scoped bookmark grant.
- Approved iCloud Drive folders through security-scoped bookmarks.

The guest VFS never passes through an arbitrary host path. Canonical path
resolution rejects `..` traversal and symlink escapes outside the guest root.
Each emulated process has its own emulated address space unless it shares one
explicitly through guest `clone` semantics, and the runtime tracks memory, CPU,
and process limits per guest. Reset kills all guest processes and frees their
resources.

Every host bridge call is capability-scoped per guest. Display, input,
clipboard, audio, network, file mounts, notifications, PTY, and power state each
require an explicit capability grant, and per-operation permissions apply to
sensitive operations. Darwin Security, Keychain, and host file APIs are absent
from the guest environment. Clipboard and file mounts share only content the
user selects. Malicious-guest tests cover path traversal, symlink escape,
host-path reads, Keychain calls, unapproved mounts, and clipboard access.

Runtime components:

- ARM64 interpreter as the always-available baseline.
- Optional ARM64 JIT when the device has a usable JIT entitlement or pairing.
- ELF loader and dynamic linker support for aarch64 Linux binaries.
- Linux ABI translation for processes, threads, futexes, signals, memory,
  files, sockets, timers, and common IPC primitives.
- Virtual filesystem rooted at the dedicated guest root with canonical
  `/nix/store` handling and a metadata layer for hardlinks, xattrs, links, and
  locks.
- User-mode networking bridge for guest sockets.
- Host bridges for display surfaces, input, clipboard, audio, notifications,
  power and thermal state, and PTYs.
- PTY support for the native terminal and guest terminal applications.

#### JIT enablement

| Mode | Availability | Behavior |
| --- | --- | --- |
| Interpreter | Every device and stock sideload | Always available baseline. |
| Developer JIT | Sideloaded build with `get-task-allow`, Developer Mode, and a debugger attach or pairing path such as StikDebug, LocalDevVPN, or iOS 27 on-device pairing | Enabled after user opt-in and launch probe. May require relaunch or reattach. |
| TrollStore or vulnerable-device JIT | Supported iOS versions and devices where the entitlement path exists | Enabled after launch probe and user opt-in. |
| Simulator | GitHub Actions simulator job | Interpreter only; does not validate device JIT. |
| App Store | Not supported in v1 | No JIT entitlement. |

JIT code lives in bounded per-guest executable memory. Where the entitlement
allows, the runtime allocates a `MAP_JIT` region and toggles write protection
with `pthread_jit_write_protect_np`. Otherwise it writes through a writable
mapping, switches it to executable with `mprotect`, and runs single-threaded
around code publication. Every code publication flushes the instruction cache
with `sys_icache_invalidate` or the platform equivalent, and no region is
writable and executable at the same time.

A launch probe allocates a tiny region, writes and flushes a trivial block,
and marks JIT available only on success. The runtime panel shows the result and
enablement guidance. If the probe fails, or a later protection operation fails,
the runtime disables JIT, records a diagnostic, and continues in the
interpreter. Physical-device checkpoints cover JIT on and off plus benchmark
comparisons; simulator runs cover only the interpreter path.

#### Store, VFS, and bootstrap

`/nix/store` is a canonical path inside the guest VFS mapped to a dedicated
directory under the guest root, never the host `/nix` or host filesystem.
Registered store paths become immutable. The VFS metadata layer covers
hardlinks, symlinks with containment, `renameat2(RENAME_EXCHANGE)` under lock,
`chmod` and `chown` mapped to one guest user and group with setuid and setgid
cleared, `utimensat`, `statx`, extended attributes, temporary files, SQLite
locking, and `flock` and `fcntl` locks with cleanup on process exit or crash.
Nix cache signatures are verified with pinned trusted keys.

Nix runs single-user with no daemon, `sandbox = false`, no build users, and no
build users group. The Nix package is pinned, and its substituters and trusted
public keys come from validated config. The runtime scheduler and memory cap
enforce `max-jobs`, cores, and memory budgets. Thermal state pauses or throttles
builds, memory pressure checkpoints or evicts idle guest state, and background
suspension releases guest file locks, checkpoints state, and pauses builds so
they resume safely. Interrupted builds clean orphan store paths and locks before
a re-run.

The bootstrap is a sealed compressed archive built in CI with a SHA-256 manifest.
The app verifies the manifest and its code signature before extracting it into a
versioned directory under the app container bootstrap path. Extraction writes
to a temporary directory, verifies contents, then switches an atomic pointer.
The previous bootstrap stays for rollback. Updates accept only verified release
artifacts whose schema version matches the app validator. The app checks free
space and enforces a store quota, manages GC roots, and warns before Nix store
garbage collection removes paths. Tests cover interrupted extraction, corrupt
archives, rollback, quota limits, and lock cleanup.

Nix runs single-user without a daemon and with `sandbox = false`. Local builds
are first-class, with job count, memory, CPU, and thermal limits. Substitution
from caches and remote builders is secondary. Systemd and kernel modules are
unavailable. Adapted NixOS modules use userspace activation, a lightweight
service supervisor, and compatible module options shared with NixOS and
nix-darwin where possible.

#### Compatible parity matrix

Compatible parity is defined by a matrix in the config repo at
`docs/parity.md`, updated alongside host configuration. Rows list every
existing host tool group, module, and package from `home/default`, `modules/`,
and config packages. Columns cover each host class (`nixos`, `nixos-wsl`,
`darwin`, and `ios`) with status `supported`, `replaced`, or `excluded`, plus
the replacement package or reason and iOS-specific notes.

Phase 0 builds the baseline matrix from the current host configuration, Phase 1
records replacements for adapted iOS packages, and Phase 4 completes the audit.
The config gate rejects any existing package missing from the matrix. The app
and CLI read the matrix to show parity status per package and host class.

### Desktop and graphics

The guest runs a Wayland-first graphics stack. A minimal wlroots-based Wayland
server runs inside the guest userland and exports each toplevel surface to the
iOS app. SwiftUI owns all window scenes and desktop decoration. The guest does
not provide its own desktop shell.

#### Host bridge protocols

- Wayland backend and export: wlroots runs with a custom backend that has no
  DRM or evdev dependency and feeds output, seat, and input events through the
  runtime bridge. A private `anix_surface_export` protocol and
  foreign-toplevel metadata carry toplevel identity (`app_id`, title, PID),
  geometry, state (activated, maximized, fullscreen, minimized), popup and
  subsurface parent relationships, configure and resize events, focus, close,
  output scale, and transform. Stable surface IDs map to SwiftUI scene
  identifiers.
- Buffer transport: the guest compositor allocates buffers through the runtime
  bridge. IOSurface-backed shared memory feeds SwiftUI and Metal where
  available, with CPU shared-memory copy as the fallback. Damage rectangles and
  frame callbacks drive redraws, and surface destruction releases the buffers.
  Host pointers never cross into the guest.
- Input and text: SwiftUI sends keyboard, pointer, touch, and trackpad events
  through the seat bridge. Text input and IME bridge between `UITextInput` and
  `zwp_text_input_v3`. Focus and active state follow the SwiftUI scene.
  Clipboard selection and drag and drop require explicit user action, and
  hardware shortcuts reach the guest when its window is focused.
- XWayland: a pinned XWayland binary in the bootstrap runs inside the guest
  userland and shares the compositor. Its X11 windows map to exported
  toplevels through the same bridge, with input, scale, clipboard, and output
  forwarded.
- GPU: the guest Mesa VirGL driver sends virtio-gpu commands through the
  runtime bridge to host virglrenderer, which renders through ANGLE to Metal.
  Venus sends Vulkan commands through virglrenderer to MoltenVK and Metal where
  available. A startup capability probe selects the path, and llvmpipe is the
  software fallback. Guest reset frees host graphics resources and memory
  accounting stays per guest.
- Audio and media: the guest uses PipeWire with PulseAudio and ALSA
  compatibility. A PCM bridge carries output and capture to AVAudioEngine with
  format conversion, route changes, latency buffering, and microphone
  permission prompts. Audio pauses under suspension unless opt-in keepalive is
  active. MPRIS metadata maps to Now Playing, and freedesktop notifications map
  to `UNUserNotificationCenter` behind its permission prompt through scoped
  D-Bus bridges.

Physical-device checkpoints cover each bridge, Wayland and XWayland window
export, GPU paths with software fallback, audio routes, clipboard, and IME.

### Terminal

The native terminal uses `libghostty-vt` as its VT parser and screen engine. It
supports local guest PTY sessions and SSH sessions to hosts. It supports tabs,
multiple windows, reconnect, hardware keyboard input, and clipboard selection.
Guest Linux terminal applications also run as guest windows when installed in
the userland.

### Host hub and provisioning

The host hub is a full native surface. It lists hosts and status, starts
provisioning wizards, runs deploys and rebuilds with live logs, opens SSH
terminal sessions, runs doctor checks, manages secrets, installs configuration,
and edits per-host settings.

The app provisions every host class:

- Fresh NixOS over SSH using a `nixos-anywhere`-style install flow after
  read-only preflight, typed host and disk confirmation, and host key
  verification.
- Mac prep over SSH using the existing Mac setup capabilities, including host
  key confirmation.
- Windows and WSL for the `awin` Windows host and `awsl` NixOS-WSL host. The
  app records `awin` and `awsl` inventory entries, generates a PowerShell
  installer and QR or link, and the user runs the installer locally as
  administrator. It installs WSL and `awsl`, prepares SSH access with public
  enrollment keys, and writes the Windows and Tailscale endpoint metadata for
  `awin`. The app verifies the `awsl` SSH host key before connecting and then
  manages `awsl` over SSH.
- Other iOS devices through GitHub Releases artifacts, config instructions, and
  QR or link setup.

The app does not serve caches or artifacts and does not build or stage closures
for other hosts. Those functions remain host, cache, or CI responsibilities.

#### Provisioning trust and confirmations

- SSH host keys: the first connection shows the server SHA-256 fingerprint for
  out-of-band confirmation. The verified fingerprint is pinned in
  `hosts.deploy.host_key` in inventory or local override. A changed key blocks
  connection until the user explicitly replaces the pin. Post-provision checks
  verify the pinned key.
- Preflight: before any destructive install, the app reads hostname, operating
  system, architecture, machine model and serial, disks and partition sizes, and
  network state. The user confirms by typing the host name and target disk path.
  A mismatch cancels the flow. Privileged steps use the SSH user's `sudo`
  prompt or a temporary install key with explicit approval, never a stored sudo
  password. Temporary install keys are removed afterward.
- Windows installer: the installer comes from a pinned release manifest, and the
  user verifies its SHA-256 digest and signature before running it. It contains
  only public SSH and age enrollment keys plus a short-lived one-time join
  token, never private keys or plaintext secrets. The token expires or is
  revoked after enrollment. The app verifies the `awsl` host key before its
  first connection.
- Host mutations: deploy, rebuild, provisioning, and destructive host actions
  require foreground confirmation and biometry or typed confirmation where the
  platform allows. App Intents, Shortcuts, URL actions, QR codes, and the command
  palette open the same confirmation flow and cannot bypass it. The local audit
  log records the action, host, and artifact digest with secrets redacted.
- Recovery QR codes: display requires a fresh biometric check, auto-clears
  after a short timeout, blocks screen capture and app-switcher previews, and
  offers optional passphrase encryption. Recovery data never enters the
  clipboard or logs. Compromise triggers key rotation and revocation.

Git deployment uses per-device P-256 ECDSA SSH keys in Secure Enclave where
available, with a Keychain-wrapped P-256 ECDSA fallback. The user adds the
public key in OpenSSH format to GitHub or another Git remote. Arbitrary Git
remotes are supported.

### Secrets and account defaults

Every host and every device has independent age X25519 keys and independent
SSH identities. sops files list their recipients explicitly. Sharing a secret
with another host or device means adding that public age key as a recipient of
the relevant sops file. The CLI and app provide share, recipient editing,
rewrap, rotate, and revoke commands. `.sops.yaml` anchors and creation rules
keep recipient lists consistent across related files.

On iOS, the device age X25519 key lives in Keychain behind biometric access
with `kSecAccessControlBiometryCurrentSet`. The device SSH key is P-256 ECDSA
in Secure Enclave through CryptoKit and SecKey where available. Its private key
is non-exportable, so recovery generates a new SSH key and re-enrolls its public
key. Simulator and older-device fallbacks use a Keychain-wrapped P-256 ECDSA
key with biometric access. Public keys export in OpenSSH format. Host SSH host
keys are pinned separately by fingerprint and may use Ed25519 or ECDSA.

#### Secrets migration and lifecycle

- Existing encrypted secrets in gitignored `local/secrets/secrets.yaml` move to
  tracked `secrets/` paths in `anix-config`. sops metadata lists each file's
  recipients, and the config gate verifies that those recipients match
  `.sops.yaml` and that inventory secret references exist.
- Provisioning generates a host age X25519 key on the host with mode `0400`
  outside the repository and enrolls its public key in `.sops.yaml` and sops
  metadata. The host SSH server key is pinned, and device P-256 SSH public keys
  are enrolled as deploy authorized keys.
- Migration imports an existing personal age key into device Keychain through an
  encrypted QR or import flow after biometric confirmation, rewraps files for
  per-host and per-device recipients, verifies decryption on each target, then
  removes the old shared recipient after every target has its own key. An
  offline recovery backup stays outside the repository.
- Rotation generates a new key, updates `.sops.yaml` and its recipients, rewraps
  affected files, and updates host or repository authorized keys. Revocation
  removes the recipient, rewraps files, removes authorized keys and access, and
  records the action in the redacted audit log.

#### Account defaults and config repository storage

Account defaults live in local app settings and sync through iCloud only where
the signed app has the needed entitlement. Sync conflicts resolve per key with
last-writer-wins plus a conflict copy, and schema versions are validated before
apply. Without iCloud, defaults stay local.

Account defaults apply only when creating a new host or device entry. They
cover default Nix modules and packages, integration preferences such as
Tailscale, Rex, cache, and remote builders, Git and authentication preferences,
and default secret references. Creating an entry copies those values into the
new entry. Later default changes do not rewrite existing entries, and secret
material is never part of defaults.

Each config repository has an isolated namespace keyed by a stable repository
ID. The namespace holds the repo checkout, local override file, guest rootfs,
home, and store for each host, runtime state, logs, and build caches. Git
credentials stay in Keychain scoped to the remote. Device age keys remain
account-level Keychain items.

Switching the active config repository stops guest processes after confirmation
and checkpoints state. It checks for uncommitted repo changes and asks the user
to commit, stash, discard, or cancel. It validates inventory and schema before
switching the active pointer atomically. The previous repository namespace stays
untouched, so overrides, guest data, and secrets stay isolated across repos.

### First-run setup

First launch runs a required wizard for the local device only. Remote hosts and
other devices are optional and onboarded separately later.

Wizard steps:

1. Choose a config repository. Create a new repository from the template in the
   app repository or clone an existing repository. One config repository is
   active at a time and can be switched later.
2. Confirm the local device host name. It uses a unique `a*` name with `aphone`
   or `apad` as the default, and writes the local iOS entry to device-local
   storage.
3. Generate the device age X25519 Keychain key and P-256 ECDSA SSH key, then
   show QR recovery for the age key.
4. Start background bootstrap of the embedded userland, Nix, and CLI.
5. Show bootstrap progress, network requirements, and retry actions.
6. Open the desktop when the local device setup is ready.

## Desktop UI

### Scenes and windows

The desktop scene owns the top panel, dock, workspaces, and launcher overview.
Each guest window opens as its own iOS scene with a stable scene identifier, a
minimal SwiftUI title bar, and the guest surface. Native terminal windows use
the same scene pattern.

The app uses `WindowGroup` and `UIWindowScene` with `openWindow`,
`dismissWindow`, and scene activation. An app-level runtime and model controller
stays alive across scene disconnects, handles scene restoration, and supplies
scene roles such as the desktop scene, guest window scenes, and an external
display scene where the platform supports one. Closing the desktop scene
returns to the launcher or background while the guest runtime remains until
the app suspends or the user stops it. Guest scenes reopen when the desktop
scene reconnects.

iPadOS controls scene placement, Stage Manager, Split View, and visibility. The
app cannot reliably hide arbitrary scenes. Workspace switching opens or
activates the selected workspace's scenes and requests dismissal of other
workspace scenes, or marks their content inactive when dismissal is denied. If
scene control is limited by the OS, the app falls back to a single-scene in-app
window manager inside the desktop scene.

### Top panel

The top panel uses the left and right regions and leaves the center empty:

- Left: workspace switcher, active app name, and clock.
- Right: compact host, network, battery, and memory status plus quick settings.

Clicking a region opens the matching sidebar panel or settings surface. The
compact status items summarize state and link to details.

### Dock

The bottom dock contains pinned guest app icons with running indicators and
system icons for terminal, Files, launcher and workspace overview, and host
manager. Users can pin, unpin, and reorder items.

### Launcher overview

The desktop home surface is a launcher overview rather than a wallpaper with
desktop icons. It uses a two-pane layout:

- One pane holds workspace cards with open windows and a searchable app grid.
- The other pane holds hosts, status, and build widgets.

The top panel and dock frame the overview.

### Workspaces

Workspaces are named virtual desktops that group app windows. Apps launch into
the active workspace. A window menu or overview drag moves windows between
workspaces. Workspaces are created, renamed, and deleted from the top panel or
overview. The overview shows workspace cards with their open windows.

Switching a workspace opens or activates its guest scenes and dismisses or
deactivates the scenes in the previous workspace. iPadOS still owns scene
placement and could show a dismissed scene's residual system chrome in Stage
Manager; the app does not promise OS-level hiding. The single-scene fallback
uses the same workspace list and swaps the window shown in its in-app manager.

### Management sidebar

Hosts, config, secrets, and settings open in a slide-over sidebar on iPad and an
overlay on compact widths. The dock and top panel stay visible. Complex flows
such as provisioning, secret editing, host configuration, and settings open in
full settings views.

### Command palette and shortcuts

The shell includes a global command palette on Command-K for apps, workspaces,
hosts, files, secrets, settings, and actions. It also provides iPadOS menu bar
commands and keyboard shortcuts for workspace switching, launcher, host
actions, terminal, files, secrets, and settings. Guest windows receive the
hardware keyboard shortcuts when focused.

### Files

The dock Files icon opens a unified native file browser that mimics the
functionality and interface of the iOS and iPadOS Files app. It covers the
guest home, the app container, remote host files over SFTP, and user-approved
iCloud Drive folders. iCloud Drive access uses the document picker and
security-scoped bookmarks, plus an optional FileProvider extension; it never
assumes an arbitrary direct iCloud Drive path mount. The browser provides
sidebar favorites and locations, grid and list views, search, sorting,
breadcrumbs, multi-selection, rename, move, copy, delete, share and export, and
drag and drop. System document pickers and Files integration expose guest
folders through security-scoped bookmarks.

### Settings and runtime controls

Settings exposes a full runtime panel:

- Guest start, stop, and reset.
- JIT availability, status, and opt-in guidance.
- Memory limit.
- CPU and thermal limits.
- Diagnostics and logs.
- Userland updates.
- Nix build concurrency.
- Per-runtime status.

Host settings sit beside host entries in the sidebar and host hub.

### iPhone and low-memory fallback

On iPhone or low-memory devices, the shell uses a compact hub launcher instead
of the desktop top panel and dock. It shows a single-window host, app, and
workspace list with quick terminal and status and settings controls. Launching
a guest app opens it full screen with no dock or top panel.

### Appearance

The shell follows system light and dark appearance and iOS 26 Liquid Glass by
default. Settings can add an optional wallpaper or backdrop and accent color.
Guest window chrome follows the system appearance.

## Integrations

- Input and clipboard: hardware keyboard, touch, pointer, trackpad, IME,
  clipboard sharing with explicit user action, and clipboard history bridged to
  UIPasteboard where allowed.
- Files and sharing: Files-style browser, system file pickers, share sheet,
  drag and drop, security-scoped bookmarks, and optional FileProvider support.
- Audio and media: guest audio output and capture through AVAudioEngine, media
  metadata and Now Playing integration where available.
- Automation and status: App Intents, Shortcuts actions, widgets, Live
  Activities for bootstrap and builds, notifications, URL actions, and QR
  setup. Mutating actions open the same foreground confirmation flow as the UI.
- Multitasking and displays: per-window scenes, Stage Manager and Split View,
  external display scene output where supported, and window state restoration.
- Background keepalive: `BGContinuedProcessingTask` where the entitlement and
  provisioning profile allow it, plus opt-in audio or location keepalive. The
  expiration handler checkpoints guest state and releases file locks before
  suspension, and suspension stays the default. Background work is best effort,
  and builds pause and resume on foreground when the entitlement is unavailable.
- iCloud: app-managed backup of config snapshots, settings, and selected guest
  home files excluding the Nix store, rootfs, and secrets. Backup files use an
  iCloud Documents or CloudKit container when entitled, with device and iCloud
  account protection, versioned manifests, conflict copies such as
  `name (conflicted copy)`, and surfaced quota errors. Without the entitlement
  the app keeps backups local and says iCloud is unavailable. iCloud Drive
  folder mounts reach the guest only through document-picker security-scoped
  bookmarks or the optional FileProvider extension.

### Distribution and capabilities

Feature availability depends on the signing and provisioning profile that
installs the app. The app probes each capability at runtime and disables
unavailable features with a clear explanation instead of failing at use.

| Distribution | Signing | Capability scope |
| --- | --- | --- |
| CI simulator | Ad-hoc signed, no certificate or secret | Build and UI tests with fixture data; no device-only hardware or services. |
| Unsigned or ad-hoc sideload | Re-signed by AltStore or SideStore with the user's free or paid profile | Keychain and biometrics, local network, App Intents, Shortcuts, widgets, Live Activities, notifications, URL and QR actions where the profile permits. iCloud, CloudKit, App Groups, FileProvider, associated domains, and continued background tasks may need a paid developer profile or specific entitlements. |
| Developer-signed device | Paid developer team profile | All declared capabilities supported by the profile, including iCloud, App Groups, FileProvider, associated domains, and continued background processing. |
| App Store | Not in v1 | No JIT path; deferred. |

Declared capabilities require matching `Info.plist` keys and entitlements:
local-network and microphone usage descriptions, Face ID usage description,
background audio or location modes, background task identifiers, iCloud
containers, App Groups, Keychain access groups, FileProvider, and associated
domains. The app checks entitlement and permission state before enabling each
feature and provides a local-only or disabled fallback when a sideloaded profile
lacks it.

## Security and isolation

Guest processes run under the dedicated guest root and explicit mount table
described in the isolation boundary. They cannot reach the host app container
outside that tree, host Keychain items, Secure Enclave keys, age keys, SSH
private keys, or arbitrary host paths. All host calls pass through
capability-scoped bridges and the broker socket. Private key operations happen
natively and never return key material to the guest.

Sharing uses explicit user opt-in with biometric confirmation where secrets are
involved. Clipboard and file mounts share only user-selected content. Host
mutations such as deploy, rebuild, and provisioning require foreground
confirmation and a redacted audit record. Secrets never enter logs or config
repository fixtures. Tests exercise malicious-guest escape attempts, broker
authorization failures, and mount permission boundaries.

## Implementation phases

Implementation commits go on `rewrite/ios-first` in `anix` and in `anix-config`.
The `anix` branch starts from `plan/ios-rescope`. Each phase leaves a runnable
product state and closes with automated checks and documented physical-device
checkpoints.

### Phase 0: foundations

- Create `rewrite/ios-first` from `plan/ios-rescope` in `anix`, and extract
  `anix-config` with `git filter-repo` history preservation into its own
  `rewrite/ios-first` branch.
- Establish the Rust workspace crate layout. Remove the old macOS simulator
  subcommands from `anix ios`, add `anix dev` CI helpers and `anix dev build`,
  and update `docs/ios.md`, the generated `docs/reference.md` CLI block, CLI
  tests, and bats e2e cases.
- Define the TOML inventory schema, validators, merged local layers, and
  template with non-colliding example entries. Scaffold the `anix-config` gate
  and flake input pin to `anix`.
- Build the baseline compatible parity matrix in `anix-config/docs/parity.md`
  and make the config gate reject missing packages.
- Update the `anix` repository `LICENSE` and README metadata to
  GPLv3-or-later, keep the personal `anix-config` license MIT unless relicensed,
  and audit moved source and dependencies for compatibility.
- Add `apps/ios/project.yml`, `Package.swift`, committed generated bindings
  under `apps/ios/Sources/AnixCore/Generated`, `.github/actionlint.yaml`, and
  `.github/workflows/ci.yml` with change filter, Linux check, actionlint,
  simulator, device build, and release jobs.
- Preserve the iOS app identity, bundle ID, and CI scaffolding. Add the
  `docs/ios-rescope-plan.md` budget exemption to `docs/writing.md` and the docs
  budget comment in `scripts/check.sh`.

### Phase 1: runtime and minimal shell

- Build the clean-room ARM64 interpreter, Linux ABI layer, dedicated guest
  root, VFS metadata layer, process and thread model, networking bridge, and PTY
  support. Add the malicious-guest isolation test suite.
- Build the sealed embedded bootstrap with runtime, Nix, CLI, and base userland,
  including verification, versioned extraction, rollback, and quota checks.
- Add single-user Nix build support with pinned Nix config, limits, userspace
  activation, lock cleanup, and interruption recovery.
- Add the JIT launch probe, write-protection and cache-flush paths, fallback
  behavior, and runtime status reporting.
- Build the minimal SwiftUI shell, scene lifecycle, first-run wizard, and
  background bootstrap progress. Add the secret and SSH broker with Keychain
  and Secure Enclave P-256 keys, plus guest broker socket authorization.
- Add the injectable test protocols and debug fixture launch arguments for
  simulator UI tests.
- Add `anix-ios` FFI and native terminal with `libghostty-vt`.
- Run Swift unit and UI tests in the GitHub Actions simulator job on iPad and
  iPhone, and publish screenshot and result artifacts.

First physical-device milestone: install the IPA on a real device, complete
bootstrap from the embedded userland, open the native terminal, run a local
shell and Nix command, and complete a local Nix build.

### Phase 2: desktop shell and graphics

- Run the guest wlroots custom backend, `anix_surface_export` protocol, and
  host surface bridge.
- Add per-window iOS scenes with stable identifiers, restoration, shared
  runtime lifetime, SwiftUI title bars, workspaces, top panel, dock, launcher
  overview, slide-over sidebar, command palette, shortcuts, and the
  single-scene fallback window manager.
- Add the Files-style browser with document-picker bookmarks, native terminal
  tabs and SSH sessions, runtime settings panel, and iPhone fallback.
- Add XWayland, the VirGL and Venus bridge paths, llvmpipe fallback, audio and
  notification bridges, and capability probes.
- Start performance parity work early with interpreter tuning, GPU fast paths,
  and device benchmarks.

### Phase 3: host hub and integrations

- Build the full host hub UI and host onboarding wizards.
- Add provisioning for fresh NixOS over SSH, Mac prep, the `awin` Windows and
  `awsl` WSL installer flow, and iOS GitHub Releases bootstrap with preflight,
  host key pinning, typed destructive confirmations, and installer
  verification.
- Add per-host key generation and enrollment, sops recipient management, secret
  migration, rewrap, rotate, revoke, QR recovery, and the secret broker flows.
- Add config repository creation from template and clone flows, per-repo
  namespaces, safe repo switching, and account default storage with iCloud
  conflict handling.
- Add entitlement checks and graceful fallbacks for distribution capabilities.
- Add iCloud backup and Drive bookmark mounts, background keepalive
  checkpoints, App Intents, Shortcuts, widgets, Live Activities, notifications,
  URL and QR actions, clipboard and input, Files sharing, audio, multitasking,
  and external display support.

### Phase 4: parity, hardening, and release

- Complete the compatible parity matrix audit for host tools and document
  exclusions and replacements. Update the config gate so every existing package
  has a status.
- Harden Nix builds on device, thermal and memory limits, jetsam handling, and
  suspension behavior.
- Add performance benchmarks and tune JIT, GPU, and startup paths.
- Complete the GitHub Actions workflow with pinned Swift, Rust, Vale, XcodeGen,
  and action SHAs; Linux checks and actionlint; simulator unit and UI tests on
  iPad Pro 13-inch (M5) and iPhone 18 Pro Max with light and dark screenshot
  artifacts; device archive and unsigned IPA packaging; checksums and
  provenance; CLI artifacts; and validated AltStore `source.json`.
- Complete the license and dependency audit, including `libghostty-vt`, and
  provide GPLv3 source and installation information with IPA and CLI releases.
- Complete the personal migration to `anix-config` with `awsl`, `apc`, `amac`,
  `amac-intel`, `awin`, and optional committed iOS entries, and migrate
  encrypted secrets to `secrets/` with explicit per-host recipients.
- Run the full gate and device checkpoint set. Merge `rewrite/ios-first` to
  `main` only after the rewrite is accepted.

## Verification

All automated iOS builds and tests run on GitHub Actions. Each milestone also
has documented manual physical-device checks:

- Rust unit tests, ABI and syscall conformance tests, virtual filesystem and
  malicious-guest isolation tests, broker authorization tests, bootstrap
  verification tests, PTY tests, and Nix build smoke tests.
- Inventory schema, config repo, sops recipient consistency, CLI, and e2e tests.
  Existing shell and node tests move with the code they cover.
- Swift unit tests, Swift format, and FFI tests run on Linux where supported.
  CI verifies committed generated bindings match a fresh regeneration.
- GitHub Actions simulator job builds the app with Xcode 27.2 and runs unit and
  UI tests on iPad Pro 13-inch (M5) and iPhone 18 Pro Max, including light and
  dark appearance checks, the first-run wizard, shell and workspace switching,
  Files browser, capability fallback states, and the single-scene fallback.
- GitHub Actions uploads screenshots, logs, and separate `.xcresult` failure
  bundles as simulator artifacts. UI changes cite those artifacts; there is no
  local simulator or Mac.
- GitHub Actions Linux checks cover Rust, Swift where available, Nix
  evaluation, shell, config, docs, and generated CLI blocks. A separate
  actionlint job validates the workflow. The device job validates IPA structure,
  checksums, source tarballs, CLI artifacts, and `source.json` before release.
- Physical-device checklists for bootstrap, terminal, local Nix build, JIT on
  and off, GPU paths and software fallback, Wayland and XWayland export, audio,
  input and IME, background keepalive, iCloud backup and bookmark mounts, Files,
  provisioning trust flows, and secrets broker behavior.
- Full gate before any merge to `main`. Commits are signed.

## Known limits and risks

- User-mode Linux cannot run a kernel, systemd, or kernel-dependent modules.
  Adapted modules cover the supported subset.
- The interpreter is slower than native code. JIT requires sideloading,
  Developer Mode, StikDebug, TrollStore, or matching pairing support depending
  on iOS version. Simulator runs cannot validate device JIT.
- iOS memory jetsam limits, no swap, and thermal throttling limit desktops.
  Devices with 8 GB or more RAM are the first-class target. Lower-memory
  devices use automatic limits and the compact fallback.
- iPadOS controls scene visibility and placement. Workspaces can open, activate,
  and request dismissal of scenes, but the app cannot guarantee OS-level hiding
  in Stage Manager.
- Sideloaded capability support varies with the user's provisioning profile.
  iCloud, CloudKit, App Groups, FileProvider, associated domains, and continued
  background tasks may be unavailable without a paid profile.
- Background execution remains bounded by iOS task and keepalive rules.
- XWayland, GPU acceleration, audio, and input bridges carry the most
  integration risk. Software fallback stays available.
- `libghostty-vt` requires a pinned build and license audit before adoption.
  The GPLv3 license change also requires dependency and distribution compliance
  review.
- Sideloaded IPAs require user signing or re-signing through AltStore,
  SideStore, or a developer certificate.
- There is no Mac or local simulator. iOS feedback depends on GitHub Actions
  runners, pinned Xcode and XcodeGen versions, and uploaded artifacts.
- Splitting the current repository into app and config repositories must
  preserve git history and local overrides while keeping `main` untouched
  during the rewrite.
