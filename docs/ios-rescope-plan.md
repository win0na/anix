# anix iOS and CLI rescope plan

This plan rescopes anix around an iOS app and CLI-first product. The iOS app
supplies the user-mode NixOS userland and the CLI on iPhone and iPad. The CLI
and config repository supply and manage the Nix configuration for all hosts.

The plan lives on branch `plan/ios-rescope`. Implementation work runs on a
single branch, `rewrite/ios-first`, created from `main`. `main` stays clean
until the rewrite is complete and gated.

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
| License | GPLv3-or-later for the runtime and repo. Compatible MIT, BSD, Apache-2.0, and MPL libraries are allowed after license audit. |
| Languages | Rust core and CLI workspace with SwiftUI iOS app. Native terminal uses `libghostty-vt`. |
| App identity | Display name `anix`, bundle ID `moe.winona.anix`, universal iPhone and iPad, iOS 26 and newer. |
| Distribution | Sideload first. CI publishes the IPA, AltStore source, tarballs, and CLI artifacts. No App Store release in v1. |
| iOS build and test | GitHub Actions only, including the simulator. No Mac is available or required. The `xcode-27` runner runs Xcode 27.2 and XcodeGen 2.49.1, with Linux checks in a separate job. |
| Userland | User-mode adapted NixOS modules with userspace activation. Full compatible parity with the existing host tool set. |
| Local builds | First-class single-user Nix builds on device with `sandbox = false` and CPU, memory, and thermal limits. |
| Graphics | Wayland-first with a wlroots-based minimal Wayland server, per-toplevel export to SwiftUI scenes, XWayland in v1, and VirGL plus Venus with software fallback. |
| Desktop scene model | One desktop scene owns the top panel, dock, and workspaces. Each guest window is its own iOS scene with the guest surface and a minimal SwiftUI title bar. |
| Workspaces | Named virtual desktops that group windows. Apps launch into the active workspace, windows move between workspaces, and switching shows or hides the matching scenes. |
| Hosts | Existing WSL host `anix` becomes `awsl`. The future NixOS PC host is named `apc`, and the Windows host and Tailscale node is named `awin`. `amac` and `amac-intel` stay. No host is named `anix`; that name is reserved for the app and project. iOS device hosts get unique `a*` names, with `aphone` and `apad` as defaults. |
| Inventory | Standalone `hosts/inventory.toml` manifest read by Nix, CLI, native core, and app. |
| Secrets | Per-host and per-device age and SSH keys. sops files list recipients explicitly. Device age keys live in Keychain with biometric access and QR recovery. |
| Config repo onboarding | Create a new repo from the app template or clone an existing config repo. One active config repo per device at a time, switchable later. |
| First run | Required local-device wizard, local device only. Remote hosts are onboarded separately later. |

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
  .github/workflows/         # Linux checks, simulator tests, release artifacts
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

### Host inventory

`hosts/inventory.toml` is the single host manifest. Nix reads it with
`builtins.fromTOML`. The CLI and app parse and validate the same schema. Every
host entry is self-contained, carries its own modules, roles, deploy settings,
and secret references, and has no runtime dependency on another host.

The manifest declares repo-managed hosts. Device-local values such as a specific
device identifier, local paths, and uncommitted overrides live in app storage
or a gitignored local override file. The app merges those values over the
manifest and writes back only when the user commits them.

Example shape:

```toml
version = 1

[[hosts]]
name = "awsl"
class = "nixos-wsl"
system = "x86_64-linux"
roles = ["dev", "wsl"]
tags = ["personal"]

[hosts.deploy]
transport = "ssh"

[[hosts]]
name = "apc"
class = "nixos"
system = "x86_64-linux"
roles = ["desktop"]
tags = ["personal"]

[[hosts]]
name = "amac"
class = "darwin"
system = "aarch64-darwin"
roles = ["desktop"]
tags = ["personal"]

[[hosts]]
name = "amac-intel"
class = "darwin"
system = "x86_64-darwin"
roles = ["desktop"]
tags = ["personal"]

[[hosts]]
name = "aphone"
class = "ios"
system = "aarch64-linux"
roles = ["ios-userland"]
tags = ["personal"]

[[hosts]]
name = "awin"
class = "windows"
roles = ["tailscale-endpoint"]
```

Supported classes are `nixos`, `nixos-wsl`, `darwin`, `ios`, and `windows`.
The `windows` class records provisioning and Tailscale endpoint metadata for
`awin`. It is not a NixOS host.

Inventory validation runs in the config repo gate and in the CLI. The schema
rejects duplicate host names, missing classes or systems, and references to
unknown modules. The template ships with schema version 1 and one example host
entry per class.

### Host naming and migration

The existing WSL host `anix` is renamed to `awsl`. The future NixOS PC host is
named `apc`, and the Windows host is named `awin`. No host is named `anix`; the
app, project, and CLI keep that name. Host names are disambiguated by command
argument position, as in `anix rebuild apc`.

Migration includes these changes:

- Rename the current `hosts/anix` configuration and inventory entry to `awsl`.
- Update local config keys, default host references, hostnames, and paths that
  currently assume the WSL host is `anix`.
- Update Tailscale and Rex node names derived from the old WSL host so they
  derive from `awsl`. Retire any host-level `anix` names and reserve that name
  for the app and project.
- Keep `amac` and `amac-intel` and their existing host directory.
- Rename the Windows host and Tailscale node `apc` to `awin`.
- Scaffold the future NixOS PC host `apc`.
- Preserve git history during the split into `anix-config`.
- Migrate existing `local/` overrides and secrets declarations without exposing
  secrets in git.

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

- `anix dev` covers local development and GitHub Actions. It drops the
  macOS-only simulator commands because no Mac is available. It dispatches CI
  workflows, follows logs, downloads screenshot and result artifacts, and can
  run an optional Linux `xtool` build with the local SDK. CI owns authoritative
  app builds and tests.
- `anix ios` owns app and device management: pairing, provisioning, bootstrap,
  config, and status.
- Existing host, secrets, macOS, Rex, tools, dev integrations, and Windows/WSL
  command groups remain available. Host arguments replace the hard-coded
  `Anix` and `Amac` enum where they limit multiple hosts.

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
Full compatible parity packages are fetched from a binary cache, a remote
builder, or built locally during setup. The IPA does not embed the full parity
closure.

### CI and simulator

GitHub Actions is the only iOS build, test, and simulator path. No Mac is
available locally, and local simulator support is dropped. The simulator job
runs on the `xcode-27` runner with Xcode 27.2 selected exactly. XcodeGen 2.49.1
reads `apps/ios/project.yml`, and the generated `.xcodeproj` stays ignored.

The workflow has these parts:

- Path filter: skip the simulator job for docs-only changes.
- Linux check job: run Rust format, clippy, and tests, Swift format and Swift
  unit tests where available, Nix checks, the docs gate, and actionlint.
- Simulator job: build the Rust iOS static library for
  `aarch64-apple-ios-sim`, generate the project, and run
  `xcodebuild build-for-testing` for a generic iOS Simulator destination.
- Simulator runs: boot an iPad Pro 13-inch (M5) and an iPhone 18 Pro Max, run
  unit and UI tests, and repeat key UI tests in dark appearance.
- Artifacts: export screenshots and logs for every run, and upload `.xcresult`
  bundles on failure. Stop simulators in an always step.
- Release job: run only after checks pass, and publish the unsigned or ad-hoc
  IPA, AltStore `source.json`, source tarballs, and CLI artifacts.

Builds use ad-hoc signing with no signing certificate or secret. Local Linux
checks run `./scripts/check.sh` and do not need a Mac. The optional Linux
`xtool` build is a quick compile check, not evidence for UI or simulator work.
A passing build is not enough for interface changes. Simulator screenshots or
recorded interactions from CI artifacts are the UI evidence.

### Runtime and userland

The runtime is a clean-room user-mode Linux runtime for iOS. It emulates guest
ARM64 instructions and translates Linux system calls to Darwin services. It runs
guest processes inside the app process model because iOS does not provide
`fork` or `posix_spawn`.

Runtime components:

- ARM64 interpreter as the always-available baseline.
- Optional ARM64 JIT when the device has a usable JIT entitlement or pairing.
  The app detects availability and explains how to enable it. The interpreter
  remains the fallback.
- ELF loader and dynamic linker support for aarch64 Linux binaries.
- Linux ABI translation for processes, threads, futexes, signals, memory,
  files, sockets, timers, and common IPC primitives.
- Virtual filesystem rooted in the app container with canonical `/nix/store`
  handling and a metadata layer for hardlink, xattr, and lock behavior that the
  container filesystem cannot provide directly.
- User-mode networking bridge for guest sockets.
- Host bridges for display surfaces, input, clipboard, audio, notifications,
  power and thermal state, and PTYs.
- PTY support for the native terminal and guest terminal applications.

Nix runs single-user without a daemon and with `sandbox = false`. Local builds
are first-class, with job count, memory, CPU, and thermal limits. Substitution
from caches and remote builders is secondary. Systemd and kernel modules are
unavailable. Adapted NixOS modules use userspace activation, a lightweight
service supervisor, and compatible module options shared with NixOS and
nix-darwin where possible.

Full compatible parity means sharing host-agnostic Home Manager and Nix modules
and packages from the existing host configuration. Packages that require
systemd, a kernel, or unavailable iOS APIs are excluded or replaced with
iOS-safe variants. Each omission or replacement is documented in the config
repository.

### Desktop and graphics

The guest runs a Wayland-first graphics stack. A minimal wlroots-based Wayland
server runs inside the guest userland and exports each toplevel surface to the
iOS app. SwiftUI owns all window scenes and desktop decoration. The guest does
not provide its own desktop shell.

The graphics path supports:

- Wayland clients as the primary target.
- XWayland in v1 for X11 applications.
- VirGL with virglrenderer and ANGLE-to-Metal acceleration.
- Venus and Vulkan-to-Metal acceleration where available.
- Software fallback through llvmpipe.
- Input, text input, clipboard, drag and drop, and IME bridging between SwiftUI
  and the guest Wayland stack.
- Audio output and capture bridging to AVAudioEngine.
- Guest notification and Now Playing metadata bridging where the platform
  allows it.

The runtime provides the host-side surface and input transport. The guest
compositor provides Wayland protocol handling.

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
  explicit confirmation of the target disk and destructive action.
- Mac prep over SSH using the existing Mac setup capabilities.
- Windows and WSL by generating a PowerShell installer and QR or link. The user
  runs the installer locally as administrator. It installs WSL and the `awsl`
  NixOS-WSL host and prepares SSH access. The app then connects to `awsl` over
  SSH and manages it.
- Other iOS devices through GitHub Releases artifacts, config instructions, and
  QR or link setup.

The app does not serve caches or artifacts and does not build or stage closures
for other hosts. Those functions remain host, cache, or CI responsibilities.

Git deployment uses per-device ed25519 SSH keys stored in Keychain or Secure
Enclave where available. The user adds the public key to GitHub or another Git
remote. Arbitrary Git remotes are supported.

### Secrets and account defaults

Every host and every device has independent age and SSH keys. sops files list
their recipients explicitly. Sharing a secret with another host or device means
adding that public age key as a recipient of the relevant sops file. The CLI
provides share and recipient editing commands. `.sops.yaml` anchors and creation
rules keep recipient lists consistent across related files.

On iOS, the device age key lives in Keychain behind biometric access. The app
supports QR export and import for recovery. Guest apps cannot read host
Keychain entries, age keys, or SSH keys by default.

Account defaults apply only when creating a new device or host. They include
default Nix modules and packages, default integration settings such as
Tailscale, Rex, cache, and remote builder preferences, Git and authentication
preferences, and default secret references. Each host resolves its own config
and overrides locally. Changing account defaults does not rewrite existing
hosts. Secrets still require explicit recipients and are not shared globally.

### First-run setup

First launch runs a required wizard for the local device only. Remote hosts and
other devices are optional and onboarded separately later.

Wizard steps:

1. Choose a config repository. Create a new repository from the template in the
   app repository or clone an existing repository. One config repository is
   active at a time and can be switched later.
2. Confirm the local device host name. It uses a unique `a*` name with `aphone`
   or `apad` as the default.
3. Generate the device age key and show QR recovery.
4. Start background bootstrap of the embedded userland, Nix, and CLI.
5. Show bootstrap progress, network requirements, and retry actions.
6. Open the desktop when the local device setup is ready.

## Desktop UI

### Scenes and windows

The desktop scene owns the top panel, dock, workspaces, and launcher overview.
Each guest window is a separate iOS scene with a minimal SwiftUI title bar and
the guest surface. Native terminal windows use the same scene pattern.

Window placement remains under iPadOS or the active Stage Manager surface, and
Stage Manager and Split View stay available. Switching workspaces focuses or
shows that workspace's scenes and hides the rest.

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
guest home, iCloud Drive mounts, the app container, and remote host files over
SFTP. It provides sidebar favorites and locations, grid and list views,
search, sorting, breadcrumbs, multi-selection, rename, move, copy, delete,
share and export, and drag and drop. System document pickers and Files
integration expose guest folders through security-scoped bookmarks.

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
  drag and drop, security-scoped bookmarks, and iCloud Drive mounts.
- Audio and media: guest audio output and capture, media metadata and Now
  Playing integration where available.
- Automation and status: App Intents, Shortcuts actions, widgets, Live
  Activities for bootstrap and builds, notifications, URL actions, and QR
  setup.
- Multitasking and displays: per-window scenes, Stage Manager and Split View,
  external display output, and window state restoration.
- Background keepalive: `BGContinuedProcessingTask` plus opt-in audio or
  location keepalive. The app releases guest file locks before suspension and
  keeps suspension as the default.
- iCloud: app-managed backup of config snapshots, settings, and selected guest
  home files excluding the Nix store, rootfs, and secrets, plus iCloud Drive
  folder mounts into the guest.

## Security and isolation

Guest Linux apps run in the app container and cannot read host Keychain items,
age keys, SSH keys, or secrets by default. Sharing uses explicit opt-in flows
with biometric confirmation where secrets are involved. Host mutations such as
deploy, rebuild, and provisioning require confirmation. Clipboard and file
mounts share only user-selected content. Secrets never enter logs or config
repository fixtures.

## Implementation phases

All implementation commits go on `rewrite/ios-first`. Each phase leaves a
runnable product state and closes with automated checks and documented
physical-device checkpoints.

### Phase 0: foundations

- Create the `rewrite/ios-first` branch from `main`.
- Establish the Rust workspace crate layout. Retire the macOS-only simulator
  command path and keep `anix dev` for CI workflow dispatch, log and artifact
  helpers, and an optional Linux `xtool` build.
- Add the `anix ios` command skeleton.
- Add `apps/ios/project.yml` for XcodeGen, ignore the generated project, and add
  `.github/workflows/ci.yml` with Linux check, simulator, release, and
  actionlint jobs.
- Define the standalone TOML inventory schema and validators.
- Move config-side content and packages toward `anix-config` with history
  preservation. Move app-side packaging and add `templates/config/`.
- Update documentation, tests, and `scripts/check.sh` for the split.
- Preserve the iOS app identity, bundle ID, and CI scaffolding.

### Phase 1: runtime and minimal shell

- Build the clean-room ARM64 interpreter, Linux ABI layer, virtual filesystem,
  process and thread model, networking bridge, and PTY support.
- Build the embedded bootstrap with runtime, Nix, CLI, and base userland.
- Add single-user Nix build support with limits and userspace activation.
- Build the minimal SwiftUI shell, scene lifecycle, first-run wizard, and
  background bootstrap progress.
- Add `anix-ios` FFI and native terminal with `libghostty-vt`.
- Run Swift unit and UI tests in the GitHub Actions simulator job on iPad and
  iPhone, and publish screenshot and result artifacts.

First physical-device milestone: install the IPA on a real device, complete
bootstrap from the embedded userland, open the native terminal, run a local
shell and Nix command, and complete a local Nix build.

### Phase 2: desktop shell and graphics

- Run the guest wlroots-based minimal Wayland server and surface export.
- Add per-window iOS scenes, SwiftUI title bars, workspaces, top panel, dock,
  launcher overview, slide-over sidebar, command palette, and shortcuts.
- Add the Files-style browser, native terminal tabs and SSH sessions, runtime
  settings panel, and iPhone fallback.
- Add XWayland, VirGL, Venus, and software fallback paths.
- Start performance parity work early with optional JIT detection, interpreter
  tuning, GPU fast paths, and device benchmarks.

### Phase 3: host hub and integrations

- Build the full host hub UI and host onboarding wizards.
- Add provisioning for fresh NixOS over SSH, Mac prep, Windows installer QR
  flow, and iOS GitHub Releases bootstrap.
- Add per-host keys, sops recipient management, QR recovery, and secret sharing
  commands.
- Add config repo creation from template and clone flows, with one active repo
  at a time.
- Add iCloud backup and Drive mounts, background keepalive, App Intents,
  Shortcuts, widgets, Live Activities, notifications, URL and QR actions,
  clipboard and input, Files sharing, audio, multitasking, and external display
  support.

### Phase 4: parity, hardening, and release

- Complete the compatible parity audit for host tools and document exclusions
  and replacements.
- Harden Nix builds on device, thermal and memory limits, jetsam handling, and
  suspension behavior.
- Add performance benchmarks and tune JIT, GPU, and startup paths.
- Complete GitHub Actions with Linux checks, actionlint, simulator unit and UI
  tests on iPad Pro 13-inch (M5) and iPhone 18 Pro Max, light and dark
  screenshot artifacts, and a release job publishing ad-hoc or unsigned IPA,
  AltStore `source.json`, source tarballs, and CLI artifacts. Pin Xcode 27.2,
  XcodeGen 2.49.1, and action commit SHAs.
- Complete the personal migration to `anix-config` with `awsl`, `apc`,
  `amac`, `amac-intel`, and `awin` entries.
- Run the full gate and device checkpoint set. Merge `rewrite/ios-first` to
  `main` only after the rewrite is accepted.

## Verification

All automated iOS builds and tests run on GitHub Actions. Each milestone also
has documented manual physical-device checks:

- Rust unit tests, ABI and syscall conformance tests, virtual filesystem tests,
  PTY tests, and Nix build smoke tests.
- Inventory schema, config repo, CLI, and e2e tests. Existing shell and node
  tests move with the code they cover.
- Swift unit tests, Swift format, and FFI tests run on Linux where supported.
- GitHub Actions simulator job builds the app with Xcode 27.2 and runs unit
  and UI tests on iPad Pro 13-inch (M5) and iPhone 18 Pro Max, including dark
  appearance checks.
- GitHub Actions uploads screenshots, logs, and `.xcresult` failure bundles as
  simulator artifacts. UI changes cite those artifacts; there is no local
  simulator or Mac.
- GitHub Actions Linux checks cover Rust, Nix evaluation, shell, config, docs,
  and actionlint.
- Physical-device checklists for bootstrap, terminal, local Nix build, JIT,
  GPU paths, background keepalive, iCloud, Files mounts, provisioning, and
  secrets.
- Full gate before any merge to `main`. Commits are signed.

## Known limits and risks

- User-mode Linux cannot run a kernel, systemd, or kernel-dependent modules.
  Adapted modules cover the supported subset.
- The interpreter is slower than native code. JIT requires sideloading,
  Developer Mode, StikDebug, TrollStore, or matching pairing support depending
  on iOS version. The interpreter remains the fallback.
- iOS memory jetsam limits, no swap, and thermal throttling limit desktops.
  Devices with 8 GB or more RAM are the first-class target. Lower-memory
  devices use automatic limits and the compact fallback.
- Background execution remains bounded by iOS task and keepalive rules.
- XWayland, GPU acceleration, audio, and input bridges carry the most
  integration risk. Software fallback stays available.
- `libghostty-vt` requires a pinned build and license audit before adoption.
- Sideloaded IPAs require user signing or re-signing through AltStore,
  SideStore, or a developer certificate.
- There is no Mac or local simulator. iOS feedback depends on GitHub Actions
  runners, pinned Xcode and XcodeGen versions, and uploaded artifacts.
- Splitting the current repository into app and config repositories must
  preserve git history and local overrides while keeping `main` untouched
  during the rewrite.
