# anix iOS and CLI rescope plan

This plan rescopes anix around an iOS app and CLI-first product. The iOS app
supplies the user-mode NixOS userland and the CLI on iPhone and iPad. The CLI
and config repository supply and manage the Nix configuration for all hosts.

The plan lives on branch `plan/ios-rescope`. In `anix`, create
`rewrite/ios-first` from current `main` and merge `plan/ios-rescope` into it, so
implementation starts with both histories. `anix-config` gets its own
`rewrite/ios-first` branch from its filtered extraction commit. Both `main`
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
| License | GPLv3-or-later for the `anix` app repository, runtime, CLI, app, and `templates/config/`. The extracted personal `anix-config` keeps MIT for existing files unless relicensed; files copied from the template retain a GPLv3-or-later notice. New config repos created from the template default to GPLv3-or-later. Compatible MIT, BSD, Apache-2.0, MPL, and other GPLv3-compatible libraries are allowed after license audit. |
| Languages | Rust core and CLI workspace with SwiftUI iOS app. Native terminal uses `libghostty-vt`. |
| App identity | Display name `anix`, bundle ID `moe.winona.anix`, universal iPhone and iPad, iOS 26 and newer. |
| Distribution | Sideload first, with unsigned release IPAs for user re-signing through AltStore or SideStore; simulator builds are ad-hoc signed. CI publishes the IPA, bootstrap archive, AltStore source, source tarballs, and CLI artifacts. No App Store release in v1. Capabilities depend on the user's provisioning profile and degrade gracefully. |
| iOS build and test | GitHub Actions only, including the simulator. No Mac is available or required. The `xcode-27` runner runs Xcode 27.2 and XcodeGen 2.49.1, with Linux checks in a separate job. |
| Design and motion workflow | Applicable emilkowalski skills installed in the host config drive design, Swift, layout stress, and motion reviews. Recorded review notes and screenshot or device artifacts gate UI phases; CI does not invoke skills. |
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
  flake.nix                  # app flake: CLI, runtime, userland, iOS dependencies
  flake.lock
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
  .github/actions/ubuntu-wsl/ # generic WSL bootstrap CI action
  install.ps1                # generic Windows and WSL host bootstrapper
  install.sh                 # generic NixOS host bootstrapper
  templates/config/          # Nix config repository template
  nix/                       # Packaging for CLI, runtime, and iOS dependencies
  tests/                     # Rust, node, UI, and e2e tests
  docs/
  scripts/check.sh
```

`anix` owns no personal or default host inventory. It carries the template only.
The app flake exposes CLI, runtime, bootstrap, userland, and iOS dependency
packages; config repositories consume it as a flake input. The app repository
starts new flake history, while the existing personal flake history belongs to
`anix-config`. The template ships with the app and pins the `anix` input by URL
and locked revision and records the supported inventory schema version, so new
config repos match the app that created them. Onboarding validates the pinned
revision and schema version against its app validator.

### `anix-config` config repository

`anix-config` is extracted from the current anix repository with git history
preserved. It contains:

- The existing personal flake and pinned inputs that evaluate host
  configurations, with history preserved from the current repository.
- `hosts/inventory.toml` plus local overrides, registry, and gate files.
- `hosts/`, `modules/`, `home/default/`, `overlays/`, and config-supporting
  packages such as tools used by Home Manager and NixOS hosts.
- sops declarations and public recipient metadata. Private keys never enter the
  repository.
- Config-side documentation and checks.

Host configurations consume the `anix` app repository as a flake input for the
CLI and, for iOS hosts, the runtime or userland packages they need. The app
repository provides a standalone `flake.nix` and `flake.lock` for this input;
the existing personal flake history stays in `anix-config`. The config
repository never contains app source. The app repository never hard-codes the
personal config repository.

### Host checkout and bootstrap

Host checkouts contain only an active config repository. The default checkout
path is `~/.config/anix-config`, overridden by `--config-dir` or
`ANIX_CONFIG_DIR`; on iOS each active config repo lives in its own namespace.
Host commands validate that the checkout has `flake.nix` and
`hosts/inventory.toml`, then evaluate the config flake. The config flake
re-exports the pinned app CLI package and app as `packages.<system>.anix` and
`apps.<system>.anix`, so host scripts run `nix run "$config_dir#anix" -- <command>`
without requiring a second app checkout.

Generic bootstrappers `install.sh` and `install.ps1` from the `anix` app repo
take the config repository explicitly. `install.sh` accepts
`--config-repo <url>` and `--config-ref <branch|tag|sha>`, or
`ANIX_CONFIG_REPO` and `ANIX_CONFIG_REF`. `install.ps1` accepts
`-ConfigRepo`, `-ConfigRef`, and the same environment variables. Both accept
`--config-dir`/`-ConfigDir` and `--host`/`-Host`. They clone or fetch the config
repo into the checkout, verify the requested commit, validate the inventory
schema with the pinned app validator, then run the CLI from that config flake.
No personal repo URL or host name is compiled into the app, CLI, or installers.
The legacy `ANIX_FLAKE` default `github:win0na/anix` is removed and its role is
split into the config repo URL and ref settings. The app provisioning parameter
bundle supplies the active config repo URL and ref, and QR links encode the
same values.

Host selection requires a declared entry. The entry must exist in the config
repo's merged inventory layer before provisioning or `anix install --host <name>`
runs. The app creates the target entry first during provisioning or wizard
flows; CLI users declare or commit the entry in the config repo. If no matching
entry exists, host-taking commands exit 2 with the valid host list. `install`
never invents a hidden host or writes into the config repo without showing the
change. Existing hosts keep their config checkout under Git, and `anix rebuild`
fetches the checkout at its requested ref and uses the config flake's pinned
app input.

### Repository split and branch model

`plan/ios-rescope` holds this plan. In `anix`, create `rewrite/ios-first` from
current `main` and merge `plan/ios-rescope` into it. Let that integration commit
be `R0`. `anix/main` stays at its clean pre-rewrite state.

`anix-config` starts as a new repository extracted from a fresh clone of `anix`
at `R0` with `git filter-repo` using `--path` and `--path-rename` selections for
the config paths in the table below. The filtered result becomes
`anix-config/main`: original config file history plus the ownership layout,
without app source or rewrite changes. Create
`anix-config/rewrite/ios-first` from `anix-config/main`. Both repositories use
signed commits and must pass their own gate before merge.

Tracked ownership is split as follows:

| Content | Repository |
| --- | --- |
| New Rust workspace under `crates/`; `crates/anix` from existing `pkgs/anix-cli` lineage; new app `flake.nix` and `flake.lock` | `anix` |
| `apps/ios/`, committed FFI bindings, `nix/` runtime and iOS packaging, and iOS dependencies | `anix` |
| `templates/config/`; app `.github/workflows/ci.yml` and `.github/actionlint.yaml`; app `docs/reference.md`, `docs/ios.md`, fresh app docs style files, app tests, fresh app `scripts/check.sh`, and release packaging | `anix` |
| Generic host bootstrappers `install.ps1`, `install.sh`, `.github/actions/ubuntu-wsl`, and the installer-to-CLI pin check | `anix` |
| Existing `flake.nix` and `flake.lock` history, `hosts/`, `modules/`, `home/`, `overlays/`, config or userland tool packages under `pkgs/` except the CLI lineage, `.sops.yaml.example`, and tracked `secrets/` | `anix-config` |
| Existing `tests/e2e/` and `tests/opencode/`, existing host/config `docs/` except `docs/ios-rescope-plan.md`, `docs/reference.md`, and `docs/ios.md`, `assets/`, `styles/`, `.vale.ini`, `typos.toml`, `scripts/check-values.nix`, existing `scripts/check.sh` history, existing `.github/workflows/` (`cache.yml`, `check.yml`, `e2e.yml`), `.githooks/`, `.editorconfig`, `.gitattributes`, `.ignore`, `.shellcheckrc`, `.vscode/`, and existing `.gitignore` | `anix-config` |
| Root `LICENSE`, `README.md`, and `AGENTS.md` | `anix`; `anix-config` adds fresh root license, README, and agent notes for its own gate |
| Fresh app `.gitignore` for Cargo, Swift, Xcode, `apps/ios/RustLib/`, generated `.xcodeproj`, and build output | `anix` |
| `local/` overrides and uncommitted files; app device-local storage | untracked or app-local, recreated per checkout or device |

`anix` owns the rewritten app gate. It covers Rust fmt, clippy, and workspace
tests; Swift format and Swift tests where supported; FFI regeneration diff;
app docs budgets, Vale, and typos; actionlint and workflow checks; app shell
and PowerShell checks; installer syntax, PowerShell AST, and installer-to-CLI
pin checks; CLI reference drift; the `apw` self-test; `brew-shim` stays in
`anix-config`, so its tests remain there; and app e2e tests for CLI, terminal,
scenes, and installers using `templates/config/` fixture repos. It does not
evaluate personal host configurations.

`anix-config` owns the host gate. It covers inventory schema and merge rules,
Nix evaluation of every declared host using the class mapping defined under
host inventory with the pinned `anix` flake input, host config shell and
PowerShell checks, `brew-shim` Rust tests, config Node tests, config e2e tests,
config docs budgets and Vale, typos, sops recipient consistency against
`.sops.yaml` and inventory, and the parity matrix. It does not run the CLI
workspace tests, `apw` self-test, CLI reference drift, installer syntax checks,
or installer pin checks; those belong to the `anix` gate. Config e2e scripts
and workflows that invoke the CLI, installers, or `.github/actions/ubuntu-wsl`
check out the `anix` repository at the pinned `anix` input revision into a
sibling checkout named `anix/` and call `anix/install.sh`,
`anix/install.ps1`, `anix/.github/actions/ubuntu-wsl`, and the CLI from that
checkout. No config script refers to a local app path. The config
`check.yml`, `cache.yml`, and `e2e.yml` workflows are rewritten in Phase 0 for
config outputs and that pinned app checkout, while the app `ci.yml` builds and
caches app packages. The config flake re-exports the pinned app CLI package and
app under `packages.<system>.anix` and `apps.<system>.anix` so `nix run .#anix`
works from a config checkout. Each template pins the `anix` flake input URL and
revision and checks the inventory schema version with the app validator. Both
repositories are gated before merge.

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

Merge rules are deterministic. Duplicate names within one layer fail
validation. A local entry matches by host `name`; local-only entries append.
For a matched entry, scalar fields replace, arrays replace the whole array,
and nested tables such as `deploy` merge field by field with the local value
winning. `null` is invalid, and the merged entry must pass schema. The device
layer merges last and may only add or override the entry for the local iOS
device host. The wizard writes that entry to device-local storage by default.
Committing an iOS entry to the shared inventory is optional and carries no
device-local identifier.

A git flake cannot see gitignored layers. Nix reads committed
`hosts/inventory.toml` with `builtins.fromTOML` from the git flake. When local
layers exist, the CLI or app writes the merged result to gitignored
`local/inventory.merged.toml` and evaluates with a `path:` flake reference
(`nix ... "path:${repo_root}#..."`), matching how local config evaluates now.
CI evaluates committed inventory with the git flake and evaluates fixture local
merges with path flakes. The app evaluates its device-local layer in the native
parser and includes it in materialized files for host builds.

| Field | Type | Rule |
| --- | --- | --- |
| `version` | integer | Top-level required value `1`. |
| `name` | string | Required, unique across the merged inventory. Lowercase `a` followed by letters, digits, and hyphens, matching `^a[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$`, 1 to 32 characters, no trailing hyphen. `anix` is reserved and rejected. |
| `class` | string | Required. One of `nixos`, `nixos-wsl`, `darwin`, `ios`, `windows`. |
| `system` | string | Required for `nixos`, `nixos-wsl`, `darwin`, and `ios`; must be absent for `windows`. |
| `roles` | array of strings | Required. Validated against the `roles` array in `hosts/registry.toml`, such as `dev`, `desktop`, `wsl`, `ios-userland`, `tailscale-endpoint`. |
| `tags` | array of strings | Optional labels for display and filtering. |
| `modules` | array of strings | Optional, default empty. Each name must key an entry in the `modules` table in `hosts/registry.toml`, which maps the name to a relative module path. |
| `secrets` | array of strings | Optional, default empty. Each value is a relative tracked path `secrets/<name>.yaml` with no `..`; the file must exist and declare matching recipients in `.sops.yaml` and sops metadata. |
| `deploy` | table | Allowed for `nixos`, `nixos-wsl`, and `darwin`; rejected for `ios` and `windows`. Fields: `transport = "ssh"` required; `user`, `port` (default 22), and `host_key` optional until the first verified connection, then pinned as a SHA-256 host key fingerprint; `public_host_key` optional full base64 host public key for Nix `buildMachines.publicHostKey`. `public_host_key` does not replace the fingerprint pin. |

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
secrets = ["secrets/awsl.yaml"]

[hosts.deploy]
transport = "ssh"
port = 4597

[[hosts]]
name = "apc"
class = "nixos"
system = "x86_64-linux"
roles = ["desktop"]
tags = ["personal"]
modules = ["base", "desktop"]
secrets = ["secrets/apc.yaml"]

[hosts.deploy]
transport = "ssh"

[[hosts]]
name = "amac"
class = "darwin"
system = "aarch64-darwin"
roles = ["desktop"]
tags = ["personal"]
modules = ["base", "desktop"]
secrets = ["secrets/amac.yaml"]

[hosts.deploy]
transport = "ssh"

[[hosts]]
name = "amac-intel"
class = "darwin"
system = "x86_64-darwin"
roles = ["desktop"]
tags = ["personal"]
modules = ["base", "desktop"]
secrets = ["secrets/amac-intel.yaml"]

[hosts.deploy]
transport = "ssh"

[[hosts]]
name = "aphone"
class = "ios"
system = "aarch64-linux"
roles = ["ios-userland"]
tags = ["personal"]
modules = ["base", "ios-userland"]
secrets = ["secrets/aphone.yaml"]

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

Each class evaluates to a defined Nix output:

| Class | Output | Config gate behavior |
| --- | --- | --- |
| `nixos`, `nixos-wsl` | `nixosConfigurations.<name>` | Evaluate the configuration; require the output. |
| `darwin` | `darwinConfigurations.<name>` | Evaluate the configuration; require the output. |
| `ios` | `packages.<system>.<name>-ios-userland` | Evaluate the userland package; require the output. |
| `windows` | None; metadata only | Validate schema, roles, and inventory references only. |

Validation runs in the config repo gate and in the CLI. It rejects duplicate
names, unknown classes, missing required systems, systems on `windows`,
unknown roles, modules, or secret declarations, `deploy` tables on unsupported
classes, and the reserved name `anix`. The template ships schema version `1`
with one non-colliding example entry per class using `atemplate-nixos`,
`atemplate-wsl`, `atemplate-darwin`, `atemplate-ios`, and `atemplate-windows`
names. The config gate includes a template-validation test that creates a repo
from the template, validates every example, and evaluates every declared host
output. Rust/CLI, Nix, and app validators run the same schema fixture vectors.

### Host naming and migration

The existing WSL host `anix` is renamed to `awsl`. The future NixOS PC host is
named `apc`, and the Windows host is named `awin`. No host is named `anix`; the
app, project, and CLI keep that name. Host names are disambiguated by command
argument position, as in `anix rebuild apc`.

Host-derived values and legacy local settings rename as follows:

| Item | Before | After |
| --- | --- | --- |
| WSL host directory and flake output | `hosts/anix`, `nixosConfigurations.anix` | `hosts/awsl`, `nixosConfigurations.awsl` |
| Host defaults and names | `anixHost` default, `networking.hostName`, Tailscale `--hostname=anix`, Rex node `rex-anix` | `awsl` values |
| Linux user login | `local/anix.toml` key `anix` (a login name) | `hosts.awsl.login` and default `linux_login` in gitignored `local/preferences.toml` |
| macOS user login | `local/anix.toml` key `amac` | `hosts.amac.login`, `hosts.amac-intel.login`, and default `mac_login` in `local/preferences.toml` |
| Mac target reference | `local/anix.toml` key `macHost` | Optional `hosts.awsl.remote_mac` integration setting, default `amac` |
| Projects path | `local/anix.toml` key `projectsDir` | `defaults.projects_dir` with per-host `hosts.<name>.projects_dir` overrides |
| Time zone | optional `local/anix.toml` key `timeZone` | `defaults.time_zone` with per-host `hosts.<name>.time_zone` overrides |
| Windows host and Tailscale node | `apc` | `awin` |
| Shared Mac config | `hosts/amac` used by `amac` and `amac-intel` | Unchanged and still shared |
| WSL SSH port | Hard-coded `4597` in `sshd`, CLI, docs, and tests | `sshd` stays on port `4597`, inventory sets `deploy.port = 4597` for `awsl`, and the CLI, docs, and tests read the inventory port |
| Mac host public key | `local/mac-host-key.b64` | `deploy.public_host_key` base64 public host key for Nix `buildMachines.publicHostKey`, plus its SHA-256 fingerprint in `deploy.host_key` |
| Builder authorization public key | `local/mac-builder.pub` | Tracked public `hosts/awsl/mac-builder.pub` authorized key, never a sops secret |
| App and project identifiers | `anix` CLI, repo paths, `ANIX_*` environment names, `anix-rex-*` launchd labels | Unchanged |

`anix` and `amac` in the old file are login names, never host names. Local
preferences live in gitignored `local/preferences.toml` and app storage, not in
committed inventory. Existing `local/anix.toml` is migrated to that file and
then retired; no host field takes the old key names.

Migration runs in this order:

1. Rename the existing Windows Tailscale node from `apc` to `awin` in Tailscale
   and in the generated installer metadata, CLI, tests, and stubs. This frees
   the `apc` host name for the new NixOS PC host.
2. Rename `hosts/anix` to `hosts/awsl` and `nixosConfigurations.anix` to
   `nixosConfigurations.awsl`. Update host defaults, local preference mappings,
   paths, Tailscale hostnames, and Rex node names that assume the WSL host is
   `anix`.
3. Create `hosts/apc` for the NixOS PC host and `hosts/awin` metadata for the
   Windows host. Add inventory entries for `awsl`, `apc`, `awin`, `amac`, and
   `amac-intel`; add local iOS entries for `aphone` and `apad` through
   device-local storage or optional committed entries. Keep WSL `sshd` on port
   `4597`, set `hosts.deploy.port = 4597` for `awsl`, and make the CLI, docs,
   and tests read the inventory port instead of hard-coding it.
4. Keep `amac` and `amac-intel` and their shared host directory. Collect and
   verify the existing SSH host key fingerprints for `awsl`, `amac`, and
   `amac-intel` from `known_hosts` or out of band, and pin them in each host's
   `hosts.deploy.host_key`. Move `local/mac-host-key.b64` to
   `hosts.deploy.public_host_key` for both Mac hosts as the full base64 public
   host key that Nix `buildMachines.publicHostKey` requires. The host private
   key stays on the Mac.
5. Migrate existing Mac key material without copying private keys into the
   repository. `local/mac-builder.pub` is a public authorization key: move it
   to tracked `hosts/awsl/mac-builder.pub` and reference it from the `awsl`
   authorized keys and Mac home configuration, never from sops. `mac-builder-key`
   is its private half and goes into `secrets/awsl.yaml`,
   `secrets/amac.yaml`, and `secrets/amac-intel.yaml`; `mac-login-password` goes
   into `secrets/amac.yaml` and `secrets/amac-intel.yaml`. Update the shared
   `hosts/amac` module to select the per-host secret file for each Darwin
   configuration. Enroll new per-host and per-device public keys in each host's
   `authorized_keys`, verify access, then remove the old shared key and password
   entries after cutover.
6. Create fresh per-host sops files under tracked `secrets/<host>.yaml`, not by
   copying old ciphertext. Decrypt the existing gitignored
   `local/secrets/secrets.yaml` with the old profile, then encrypt each secret
   for its host recipients: `hcli-api-key`, `apify-api-key`, `tailscale-authkey`,
   and `cachix-token` go to each host that reads them; create
   `secrets/awsl.yaml`, `secrets/amac.yaml`, `secrets/amac-intel.yaml`, and
   later `secrets/apc.yaml`. Put `mac-builder-key` in the `awsl` and both Mac
   files, and put `mac-login-password` in both Mac files only. The same secret
   is encrypted separately in each host file for that host's recipients. Update
   module `sops.secrets` references to per-host files, import the old personal
   age key into device Keychain, verify decryption on every host, then remove
   the old shared recipient after all targets have individual keys.
7. Update CLI code, tests, bats e2e cases, docs, stubs, and gate scripts for
   the renamed host values and inventory port, then move the extracted config
   content from the old checkout to the `anix-config` checkout. Rotate or revoke
   old shared keys as described under secrets migration. Preserve git history
   during the split into `anix-config`; private keys never enter git.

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

`anix dev` is the Linux and macOS CLI for local checks and GitHub Actions
commands whose tooling exists on the current platform. Other platforms exit 3
when a command needs unavailable tooling:

- `anix dev check [--fast] [--json]` runs the local gate (`./scripts/check.sh`,
  or the iteration gate with `--fast`).
- `anix dev ci [--workflow ci] [--ref <branch|sha>] [--watch] [--json]`
  dispatches a workflow on the active remote and optionally follows its status
  and log summary.
- `anix dev logs <run-id> [--job <name>] [--follow] [--json]` streams selected
  job logs.
- `anix dev artifacts <run-id> [--out <dir>] [--json]` downloads simulator
  screenshots, logs, and `.xcresult` artifacts into `<dir>`.
- `anix dev build [--sdk <path>] [--json]` runs the optional Linux `xtool`
  compile check with a local SDK. It is not UI or simulator evidence.

`anix dev` takes no host selector and does not read a config repository for CI
operations.

`anix ios` is device and app management. It runs natively in the iOS app and
from Linux or macOS CLI over SSH or the local app API. There is no Windows CLI
in v1, and unsupported platforms exit 3:

- `anix ios pair [--host <a*>] [--code <value>] [--json]`
- `anix ios provision [--host <a*>] [--method github|local] [--dry-run] [--json]`
- `anix ios bootstrap [--host <a*>] [--image <path>] [--dry-run] [--json]`
- `anix ios config show [--repo <path>] [--json]`
- `anix ios config validate [--host <a*>] [--json]`
- `anix ios config sync [--repo <path>] [--host <a*>] [--dry-run] [--json]`
- `anix ios status [--host <a*>] [--json]`

Host resolution for every host-taking command (`anix ios`, `install`, `mac`,
`rebuild`, `tailscale`, `rex`, `doctor`, `mount-src`, and `cache push`) is:
`--host <name>` wins; otherwise `ANIX_HOST` names the default host; otherwise
the command uses the local device or active inventory default when one exists;
otherwise it exits 2 with the valid host list. The selected host must exist in
the merged inventory and have a class compatible with the command. No
compile-time default host constant remains, and no host name derives from the
CLI name. Old environment variables that encoded a host name map to `--host` or
`ANIX_HOST`.

Every `--json` command writes one envelope on stdout and no narration:
`{ "ok": bool, "command": string, "data": ..., "error": { "code": string,
"message": string } }`. Human output uses the regular `ui` text. Exit codes are
fixed across new commands: 0 success; 1 operation failed such as a failed gate,
CI run, or remote step; 2 usage, schema, inventory, or host-resolution error;
3 platform, entitlement, or dependency unavailable; 4 authentication, network,
or SSH transport error.

The old `anix ios` simulator subcommands (`doctor`, `devices`, `boot`,
`build`, `test`, `run`, `shot`, and `stop`) are removed from the CLI,
`docs/ios.md`, generated `docs/reference.md`, CLI unit tests, and bats e2e
tests. The c-41 reference name `anix ios build` is not carried over; its
optional Linux compile check is `anix dev build`. Acceptance tests cover
removed old subcommand rejection, command parsing, `--json` envelope shape,
every exit code, host resolution precedence, platform guards, unknown-host
failures, and regenerated reference output.

### Secret and SSH broker

Private keys owned by the iOS app live only in Keychain or Secure Enclave.
These are the device age X25519 key and the device P-256 ECDSA SSH key. They
never enter the guest filesystem, guest process memory, logs, or the config
repository. Host age X25519 keys live only on their host with mode `0400`
outside the repository, host SSH host keys stay in host SSH configuration, and
`authorized_keys` files hold only public keys. The app never receives another
host's private host keys.

Native `anix-host` and `anix-ios` operations own secrets, SSH authentication,
Git signing, and deploy workflows behind capability-scoped broker APIs. The
native framework exposes those operations to Swift and App Intents with
biometric confirmation or a short-lived user-approved session. The guest `anix`
CLI keeps local guest work such as Nix, files, local builds, and config
rendering. For secrets, SSH, and deploy operations it connects to the broker
through a guest-visible Unix socket at `/run/anix/broker.sock`.

Broker authorization uses a native-issued, operation-bound, single-use
capability for each request. Sensitive operations always require native user
approval showing the action, host, and reason. The capability is bound to the
operation arguments and caller peer identity where feasible, expires quickly,
and is never persisted in the guest filesystem; replay, expired, or mismatched
capability requests are refused. The broker performs age decryption and rewrap,
SSH agent signing, Git commit signing, and deploy authorization without
returning private key material across the socket.

When trusted userspace activation needs decrypted values, the broker sends
them over a per-operation channel into an ephemeral guest tmpfs path.
Activation consumes and removes that path, and values are never written to
guest home, the guest store, or logs. Because the guest runs under one guest
root and has no kernel privilege boundary, any process running as guest root
during activation can read those values; they are not protected from guest
root. Untrusted builds run in a separate guest runtime instance with broker
access disabled and no activation mount, which isolates them from secrets.
Tests verify that guest root cannot read host Keychain items, key files, or
arbitrary host paths, that untrusted builds have no broker access, and that
expired, replayed, or unauthorized capability requests fail.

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

Swift code follows the `write-swift` skill. Interactive surfaces apply the
design, gesture, layout, and motion skills listed under
[Implementation workflow and skills](#implementation-workflow-and-skills).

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
commit SHA. Tool versions, URLs, and SHA-256 checksums live in
`nix/toolchains.lock` for XcodeGen, Swift 6.4.3, Rust, Vale 3.31.0, the UniFFI
binding generator, and simulator companions. The Swift formatter is the
`swift format` tool shipped in the pinned Swift 6.4.3 toolchain.

The workflow has these jobs:

- Change filter: a `changes` job on `ubuntu-latest` evaluates path globs
  `crates/**`, `apps/ios/**`, `templates/**`, `nix/**`, `Cargo.toml`,
  `Cargo.lock`, `apps/ios/project.yml`, `apps/ios/Package.swift`,
  `apps/ios/Package.resolved`, `scripts/**`, and `.github/workflows/ci.yml`.
  For `v*` tags and `workflow_dispatch` with `mode=release`, the job sets
  `run_full=true`, which forces every required job regardless of changed paths.
  Docs-only pushes and pull requests skip simulator and device jobs; a release
  tag or release dispatch never skips them.
- Linux check job: runs on `ubuntu-24.04` with pinned Swift 6.4.3, Rust stable
  with rustfmt and clippy, and Vale 3.31.0 installed from checksummed archives.
  It caches Cargo and tool caches and runs `./scripts/check.sh`.
- Actionlint job: a separate job runs pinned `raven-actions/actionlint`.
  `.github/actionlint.yaml` declares the `xcode-27` self-hosted runner label.
  The Linux check job does not duplicate actionlint.
- Bootstrap job: runs on the pinned Linux runner after the app sources are
  available. It builds the sealed `aarch64-linux` bootstrap archive containing
  runtime, Nix, CLI, and base userland; emits the compressed archive, SHA-256
  manifest, and schema version; generates `BootstrapManifest.generated.swift`
  with the archive hash and schema version; and runs an extraction and
  verification test. It uploads `bootstrap` artifacts used by the device job
  and release publication.
- Native CLI jobs: build the CLI on native runners rather than the macOS Xcode
  runner. `cli-linux-x86_64` runs on `ubuntu-24.04`, `cli-linux-aarch64` runs
  on `ubuntu-24.04-arm`, and macOS `aarch64-apple-darwin` and
  `x86_64-apple-darwin` builds run on the pinned macOS runner images. Each uses
  `cargo build --locked --release -p anix --target <target>`, records the
  target and checksum, and uploads its artifact.
- Simulator job: runs on `xcode-27` after `changes` when paths match or
  `run_full` is true, with a 60-minute timeout. It selects
  `sudo xcode-select -s /Applications/Xcode_27.2.app`, asserts
  `xcodebuild -version` starts with `Xcode 27.2`, installs XcodeGen 2.49.1 and
  the pinned toolchain archives from checksummed copies, adds the
  `aarch64-apple-ios-sim` Rust target, runs
  `cargo build --locked --release -p anix-ios --target aarch64-apple-ios-sim`,
  and copies the static library to `apps/ios/RustLib/`. It downloads and
  embeds the bootstrap artifact for app resources, runs
  `xcodegen generate --spec apps/ios/project.yml`, and runs
  `xcodebuild build-for-testing -scheme anix -destination 'generic/platform=iOS Simulator' -parallel-testing-enabled NO ONLY_ACTIVE_ARCH=YES ARCHS=arm64 ENABLE_MODULE_VERIFIER=NO`.
- Simulator runs: boot an iPad Pro 13-inch (M5) with `simctl bootstatus -b`,
  find the `.xctestrun` in DerivedData, and run unit and UI tests with
  `xcodebuild test-without-building`. Re-run key UI tests in dark appearance
  with `simctl ui ... appearance dark`, export screenshots with
  `xcresulttool export attachments`. Start `xcrun simctl io <device> recordVideo`
  around selected interaction flows and before-and-after layout-shift captures,
  and stop each recording when its flow finishes. Shut down simulators in an
  always step, then repeat on an iPhone 18 Pro Max. Simulator tests use fixture
  data and do not require device capabilities.
- Artifacts: upload a `simulator` artifact with iPad and iPhone light and dark
  screenshots, interaction and layout-shift recordings, `xcodebuild.log`, and
  boot logs on every run. Upload separate `.xcresult` bundles such as
  `simulator-xcresult` on failure. Always upload available logs, stop
  recordings and simulators, and pin upload actions by commit SHA.
- FFI bindings: generated C headers and Swift bindings from UniFFI are
  committed under `apps/ios/Sources/AnixCore/Generated`. CI regenerates them
  with the pinned UniFFI generator from `nix/toolchains.lock`, runs
  `swift format lint --strict` from the pinned Swift toolchain, and fails on
  any diff. XcodeGen links the Cargo static libraries staged in
  `apps/ios/RustLib/`.
- Device job: runs on `v*` tags or `workflow_dispatch` `mode=release`, after
  Linux check, actionlint, bootstrap, native CLI matrix, and simulator pass.
  It selects Xcode 27.2 on `xcode-27`, installs pinned XcodeGen from checksum,
  adds the `aarch64-apple-ios` Rust target, runs
  `cargo build --locked --release -p anix-ios --target aarch64-apple-ios`,
  copies static libraries to `apps/ios/RustLib/`, downloads the bootstrap
  artifact and embeds it, and runs
  `xcodegen generate --spec apps/ios/project.yml`. It archives with
  `xcodebuild archive -scheme anix -configuration Release -destination 'generic/platform=iOS' CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO CODE_SIGN_IDENTITY=""`,
  verifies the embedded bootstrap hash matches the compiled manifest, packages
  the unsigned IPA (`Payload/anix.app` zip) for AltStore or SideStore
  re-signing, and uploads IPA, bootstrap archive and manifest, source tarballs
  from `git archive`, CLI artifacts, SHA-256 checksums, and provenance data.
- Release publication: after all required jobs pass, the release job publishes
  the IPA, bootstrap archive and manifest, source tarballs, CLI artifacts,
  checksums, GitHub artifact provenance attestation, and AltStore `source.json`
  with fields for name, identifier `moe.winona.anix`, version, `minOSVersion`
  `26.0`, download URL, size, SHA-256, source URL, and date. Job permissions
  default to `contents: read`; only the release job receives `contents: write`,
  `id-token: write`, and `attestations: write` for build provenance.

Trust root and signing are explicit. The embedded bootstrap is verified against
the SHA-256 and schema version compiled into the app's generated
`BootstrapManifest` and covered by the IPA bundle after user re-signing.
External bootstrap and release artifacts are accepted only when their SHA-256
matches the published release checksum and GitHub build provenance attestation;
CLI and developer workflows can verify them with `gh attestation verify`.
Simulator builds use ad-hoc signing, and the release IPA is unsigned for user
re-signing. CI holds no signing certificate or long-lived signing secret. Local
Linux checks run `./scripts/check.sh` and do not need a Mac. The optional
`anix dev build` Linux `xtool` compile check is not evidence for UI or
simulator work. A passing build is not enough for interface changes: simulator
screenshots or recorded interactions from CI artifacts are the UI evidence.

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
  app records `awin` and `awsl` inventory entries and creates a per-host
  parameter bundle delivered by QR or link. The parameter bundle carries only
  the host name, active config repo URL and ref, public enrollment keys, and a
  one-time join token, never private keys or secrets. The static PowerShell installer is a generic release
  artifact from pinned app CI, not generated per host. The user verifies its
  SHA-256 and provenance, downloads it from the pinned `anix` release, and runs
  it locally as administrator with the parameter bundle. It installs WSL and
  `awsl`, prepares SSH access with the public enrollment keys, and writes
  `awin` Windows and Tailscale endpoint metadata. The app verifies the `awsl`
  SSH host key before connecting, validates the enrollment receipt, and
  consumes the token once; it then manages `awsl` over SSH.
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
- Windows installer: the generic PowerShell installer is built from app repo
  source and published from a pinned release with a SHA-256 digest and GitHub
  build provenance attestation; the user verifies them before running. The
  per-host parameter bundle contains only the host name, active config repo URL
  and ref, public SSH and age enrollment keys, and a one-time join token, never
  private keys or plaintext secrets. The app
  stores a hash of the token bound to the host name, public keys, and enrollment
  session, with a 15-minute expiry and single use. The installer refuses an
  expired token and writes a receipt containing the token hash. The app
  verifies the `awsl` host key, checks the receipt against the pending token,
  consumes the token once, and rejects expired, replayed, or mismatched
  receipts. The installer contains no signing key or reusable secret.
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
  tracked per-host files `secrets/<host>.yaml` in `anix-config`. Migration
  decrypts the old file and creates fresh sops files encrypted to per-host
  recipients; it does not copy old ciphertext. Inventory secret references use
  `secrets/<host>.yaml` paths. `hcli-api-key`, `apify-api-key`, `cachix-token`,
  and `tailscale-authkey` go to each host file whose modules read them,
  creating `secrets/awsl.yaml`, `secrets/amac.yaml`, `secrets/amac-intel.yaml`,
  and later `secrets/apc.yaml`. `mac-builder-key` appears in `secrets/awsl.yaml`
  and both Mac host files; `mac-login-password` appears in both Mac host files
  only. Shared modules receive the host secret-file path as an argument, or
  use `sops.secrets.<name>.sopsFile = ../../secrets/<host>.yaml`. The config
  gate verifies that inventory paths exist, `.sops.yaml` creation rules match,
  and sops metadata recipients match declared keys. Public keys such as
  `local/mac-builder.pub` move to tracked public files in `anix-config`, never
  into sops files.
- Provisioning generates a host age X25519 key on the host with mode `0400`
  outside the repository and enrolls its public key in `.sops.yaml` and sops
  metadata. The host SSH server key is pinned, and device P-256 SSH public keys
  are enrolled as deploy authorized keys. Private host age keys and SSH host
  keys stay on their hosts and never enter the app or config repository.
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
seed the creation form and files; they do not add fields the inventory schema
lacks. Defaults cover modules and secret references supported by the inventory
schema, plus local host preferences for login names, `projects_dir`,
`time_zone`, and integrations such as Tailscale, Rex, cache, and remote
builders. Creating an entry copies chosen defaults into inventory fields and
gitignored `local/preferences.toml`; the user reviews the entry before commit.
Later default changes do not rewrite existing entries, and secret material is
never part of defaults.

`local/preferences.toml` holds `defaults` (`linux_login`, `mac_login`,
`projects_dir`, `time_zone`) and per-host `hosts.<name>` overrides (`login`,
`projects_dir`, `time_zone`, optional `remote_mac`, and integration options).
Legacy `local/anix.toml` keys map to these entries as described under host
migration; `anix` and `amac` there are login names, never host names.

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

### Design and motion baseline

The shell uses native iOS 26 components, materials, typography, and controls
as the starting point. Custom chrome stays secondary to the desktop content.
The design and motion reviews use the adopted skills in
[Implementation workflow and skills](#implementation-workflow-and-skills).

- Chrome follows the system appearance, liquid glass materials, optical type
  settings, and Dynamic Type. Restraint and spatial consistency outrank
  decoration.
- Motion serves state changes and orientation. It does not run on high-frequency
  surfaces, keyboard actions, live data, or decorative elements without a
  stated reason.
- Gestures stay attached to the finger and remain interruptible. Sheets,
  drawers, window moves, workspace drags, and sidebar transitions can be caught,
  reversed, or dismissed halfway.
- Coordinated transitions share direction and timing across related elements.
  Workspace switches, scene transitions, dock changes, and window state changes
  read as one movement instead of separate effects.
- Reduce Motion swaps spatial transitions for reduced or crossfade equivalents
  while keeping state feedback. VoiceOver, Switch Control, and Dynamic Type
  layouts remain usable.
- Layouts reserve space for status changes, loading, headers, and counters so
  arriving content does not shift hit targets. Worst-case strings, numbers,
  empty states, long labels, non-Latin text, and emoji are part of review
  fixtures.

### Scenes and windows

The desktop scene owns the top panel, dock, workspaces, and launcher overview.
Each guest window opens as its own iOS scene with a stable scene identifier, a
minimal SwiftUI title bar, and the guest surface. Native terminal windows use
the same scene pattern.

The app uses `WindowGroup` and `UIWindowScene` with `openWindow`,
`dismissWindow`, and scene activation. An app-level runtime and model controller
stays alive across scene disconnects, handles scene restoration, and supplies
scene roles such as the desktop scene, guest window scenes, and one external
display scene where the platform supports one. The external display extends the
desktop scene and does not create a second workspace. Closing the desktop scene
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
  one external display scene extending the desktop where supported, and window
  state restoration.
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

Guest containment, broker authorization, and activation limits are defined in
the isolation boundary and secret and SSH broker sections. The acceptance
properties are: guest processes can reach only the dedicated guest root and
approved bookmarks; host Keychain items, app-owned private keys, and host key
files are not reachable from the guest; sensitive broker operations require
native approval and reject expired, replayed, or mismatched capabilities; and
untrusted builds run in a separate guest runtime instance without broker access
or activation mounts. Activation values are visible to guest root during the
brief activation window, as noted in the broker section, and are never
persisted to the guest store or home.

Sharing uses explicit user opt-in with biometric confirmation where secrets are
involved. Clipboard and file mounts share only user-selected content. Host
mutations such as deploy, rebuild, and provisioning require foreground
confirmation and a redacted audit record. Secrets never enter logs or config
repository fixtures. Tests exercise malicious-guest escape attempts, broker
authorization failures, activation cleanup, and mount permission boundaries.

## Implementation workflow and skills

The host config installs the emilkowalski skills globally and grants them
through the OMO Slim presets. They support implementation work and do not ship
inside the `anix` app repository, runtime, or config template.

### Adopted skills

| Skill | Use in this plan |
| --- | --- |
| `apple-design` | Review SwiftUI surfaces for materials and depth, typography, feedback, gesture-driven controls, spatial consistency, restraint, and reduced motion. |
| `emil-design-eng` | Review component interactions: press and hover states, popover origin, tooltip timing, transitions, drag details, and polish tradeoffs. |
| `write-swift` | Write and review Swift: value types, Swift 6 concurrency, actors and task groups, protocols and generics, API design, ARC, performance, testing, and macros. |
| `gestures` | Build and fix drag, swipe, sheet, drawer, reorder, sidebar, drag-and-drop, and hold interactions that track the pointer and stay interruptible. |
| `break-ui` | Stress layouts with worst-case data: long names and emails, long labels, huge counts, extreme numbers, zero items, non-Latin text, and emoji. |
| `fix-layout-shift` | Find and fix content jumps on load, refresh, data arrival, and status updates; record before and after behavior. |
| `choreograph` | Coordinate transitions across related elements: workspace switches, scene changes, dock and panel updates, launch states, and window moves. |
| `interrupt-ui` | Interrupt animations and gestures halfway; fix jumps, restarts, ignored clicks, and blocking transitions. |
| `improve-animations` | Run a read-only motion audit and produce a prioritized implementation list for the next UI pass. |
| `review-animations` | Review motion purpose, easing, duration, interruption, and reduced-motion behavior on UI changes. |
| `remove-animations` | Subtract motion from keyboard actions, high-frequency surfaces, functional data, and decoration. |
| `find-animation-opportunities` | Survey for missing useful motion before a polish pass and reject motion that should not exist. |
| `animation-vocabulary` | Look up exact motion terms when naming findings in review notes and design discussion; glossary only, not a design or build pass. |

The remaining host skills (`animate`, `animate-expo`, `animation-performance`,
`ask-emil`, `ask-sonner`, `learn-taste`, `mobile-native`, `pick-ui-library`,
`prototype`) stay installed but are not phase requirements for this native
SwiftUI plan.

Several adopted skills use web examples and browser tooling. Apply their
principles through native iOS equivalents; do not copy browser APIs or
measurement tools literally. `apple-design` maps CSS, Pointer Events, and
Motion examples to SwiftUI controls, materials, animations, and UIKit
gestures. `gestures` maps React drag examples to SwiftUI and UIKit gestures,
sheets, reorder, and drag-and-drop with touch and pointer tracking.
`review-animations` maps CSS transition and `prefers-reduced-motion` checks to
SwiftUI animation and transition review and the system Reduce Motion setting.
`fix-layout-shift` maps browser throttling, layout-instability observers, and
viewport widths to fixture-driven slow data updates, before-and-after
screenshots or recordings, and compact and regular size classes on simulator
and device.

### Required reviews and evidence

Each UI phase covers five required lanes: design (`apple-design`,
`emil-design-eng`), Swift (`write-swift`), interaction (`gestures`,
`choreograph`, `interrupt-ui`), layout stress (`break-ui`,
`fix-layout-shift`), and motion review (`improve-animations`,
`find-animation-opportunities`, `review-animations`, `remove-animations`,
`animation-vocabulary`).

- Design lane applies `apple-design` and `emil-design-eng` to shell, windows,
  panels, sheets, dialogs, and settings surfaces.
- Swift lane applies `write-swift` to every Swift change and Swift Testing
  suite.
- Interaction lane applies `gestures`, `choreograph`, and `interrupt-ui` to
  gesture, sheet, drag, window move, and workspace switching changes.
- Layout stress lane applies `break-ui` and `fix-layout-shift` to fixture
  screens, status items, lists, forms, and panels at compact and regular widths.
- Motion review runs `improve-animations` and `find-animation-opportunities` at
  the start of Phase 2 and Phase 4 UI passes, uses `animation-vocabulary` to
  name findings, applies `review-animations` to motion-bearing changes, and
  subtracts excess with `remove-animations` during polish.
- Each UI phase records review notes in its PR or phase checklist for all five
  lanes: skills applied, findings fixed, intentional motion kept, skipped
  skills with a reason, and links to GitHub Actions screenshots, simulator
  interaction recordings, or device checkpoint output. Missing lane notes block
  phase exit. CI does not invoke skills automatically.

## Implementation phases

Implementation commits go on `rewrite/ios-first` in `anix` and in `anix-config`.
In `anix`, create `rewrite/ios-first` from current `main` and merge
`plan/ios-rescope` into it; let that integration commit be `R0`. Extract
`anix-config` from `anix` at `R0` with `git filter-repo` history preservation,
then create `anix-config/rewrite/ios-first` from `anix-config/main`. Each phase
leaves a runnable product state and closes with automated checks and documented
physical-device checkpoints.

### Phase 0: foundations

- Create `anix` `rewrite/ios-first` from current `main`, merge
  `plan/ios-rescope` into it as `R0`, and extract `anix-config` from `anix` at
  `R0` with its `rewrite/ios-first` branch created from `anix-config/main`.
- Establish the Rust workspace crate layout. Remove the old macOS simulator
  subcommands from `anix ios`, add `anix dev` CI helpers and `anix dev build`,
  and update `docs/ios.md`, the generated `docs/reference.md` CLI block, CLI
  tests, and bats e2e cases.
- Implement the host checkout and bootstrap contract: config flake input
  re-export of `anix`, `install.sh` and `install.ps1` config repo and ref
  flags, default checkout path, host entry validation, and removal of the
  personal `ANIX_FLAKE` default. Rewrite config `check.yml`, `cache.yml`,
  `e2e.yml`, config e2e scripts, and config `scripts/check.sh` to consume the
  pinned app checkout or flake input, and add app gate checks plus template
  fixture e2e tests.
- Define the TOML inventory schema, validators, merged local layers, and
  template with non-colliding example entries. Scaffold the `anix-config` gate
  and flake input pin to `anix`.
- Build the baseline compatible parity matrix in `anix-config/docs/parity.md`
  and make the config gate verify the matrix is complete from Phase 0. Phase 4
  completes statuses and exclusions, not the gate itself.
- Update the `anix` repository `LICENSE` and README metadata to
  GPLv3-or-later. The extracted personal `anix-config` keeps MIT for existing
  files unless relicensed; template-derived files retain GPLv3-or-later notices,
  and new config repos created from the template default to GPLv3-or-later.
  Audit moved source and dependencies for compatibility.
- Add `apps/ios/project.yml`, `Package.swift`, committed generated bindings
  under `apps/ios/Sources/AnixCore/Generated`, `.github/actionlint.yaml`, and
  `.github/workflows/ci.yml` with change filter, Linux check, actionlint,
  simulator, device build, and release jobs.
- Preserve the iOS app identity, bundle ID, and CI scaffolding. Add the
  `docs/ios-rescope-plan.md` budget exemption to `docs/writing.md` and the docs
  budget comment in `scripts/check.sh`.
- Add the skill-review checklist to the PR template and phase exit template.
  Use `write-swift` for Swift scaffolding.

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
  background bootstrap progress. Cover all five required review lanes: design
  with `apple-design` and `emil-design-eng`, Swift with `write-swift`,
  interaction with `gestures`, `choreograph`, and `interrupt-ui` as features
  apply, layout stress with `break-ui` and `fix-layout-shift`, and motion
  review with `review-animations`, `remove-animations`, and
  `animation-vocabulary`. Record notes with simulator screenshots and
  reduced-motion behavior.
- Add the secret and SSH broker with Keychain and Secure Enclave P-256 keys,
  plus guest broker socket authorization.
- Add the injectable test protocols and debug fixture launch arguments for
  simulator UI tests.
- Add `anix-ios` FFI and native terminal with `libghostty-vt`.
- Run Swift unit and UI tests in the GitHub Actions simulator job on iPad and
  iPhone, and publish screenshot and result artifacts.

Exit criteria: the minimal shell, wizard, and bootstrap progress pass recorded
design, Swift, interaction, layout stress, and motion review notes;
worst-case fixture checks; reduced-motion checks; and the simulator UI suite.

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
- Apply all five required review lanes to the desktop shell and compact
  fallback: design (`apple-design`, `emil-design-eng`), Swift (`write-swift`),
  interaction (`gestures`, `choreograph`, `interrupt-ui`), layout stress
  (`break-ui`, `fix-layout-shift`), and motion review (`improve-animations`,
  `find-animation-opportunities`, `review-animations`, `remove-animations`,
  `animation-vocabulary`).
- Apply `gestures`, `choreograph`, and `interrupt-ui` to workspace switching,
  scene transitions, window moves, sheets, sidebar, dock, and Files
  drag-and-drop. Verify interruption halfway through each transition.
- Apply `break-ui` and `fix-layout-shift` to shell chrome, launcher cards,
  workspace cards, dock badges, status items, and compact hub fixtures with
  long labels, non-Latin text, emoji, zero items, and large counts.
- Apply `apple-design` and `emil-design-eng` to shell chrome, launcher, dock,
  sidebar, sheets, dialogs, and compact hub; apply `write-swift` to all Swift
  changes.
- Run `improve-animations` and `find-animation-opportunities` at the start of
  the phase, use `animation-vocabulary` to name findings, apply
  `review-animations` to motion-bearing changes, and use `remove-animations` to
  subtract excess. Record kept, removed, and rejected motion.

Exit criteria: a physical device opens Wayland and XWayland sample apps as
guest scenes, workspace switching uses scene activation or the single-scene
fallback without pretending OS-level hide, the GPU probe selects VirGL, Venus,
or llvmpipe and renders a test frame, an audio route plays and captures, the
iPhone compact hub fallback passes simulator UI tests with fixture data, and
light and dark screenshot artifacts cover the shell and compact layout. Design
(`apple-design`, `emil-design-eng`), Swift (`write-swift`), interaction
(`gestures`, `choreograph`, `interrupt-ui`), layout stress (`break-ui`,
`fix-layout-shift`), and motion review (`improve-animations`,
`find-animation-opportunities`, `review-animations`, `remove-animations`,
`animation-vocabulary`) notes cover the shell with simulator screenshots,
interaction recordings, and reduced-motion checks.

### Phase 3: host hub and integrations

- Build the full host hub UI and host onboarding wizards.
- Apply all five required review lanes to host hub, provisioning forms, live
  logs, secret dialogs, settings, and Files surfaces: design (`apple-design`,
  `emil-design-eng`), Swift (`write-swift`), interaction (`gestures`,
  `choreograph`, `interrupt-ui`), layout stress (`break-ui`,
  `fix-layout-shift`), and motion review (`improve-animations`,
  `find-animation-opportunities`, `review-animations`, `remove-animations`,
  `animation-vocabulary`). Test modal and sheet interruption plus worst-case
  host names, paths, and log values.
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

Exit criteria: a provisioning dry run and a real test host pass preflight,
typed confirmation, host-key pinning, and post-install verification; the
Windows installer bundle flow accepts one enrollment token and rejects expiry,
replay, and host mismatch; broker tests approve and deny sensitive operations
as specified; repository switching preserves per-repo namespaces and checks
dirty state; iCloud, background keepalive, and capability fallbacks work or are
explicitly marked unavailable on the current provisioning profile; and audit
records redact secrets. Design (`apple-design`, `emil-design-eng`), Swift
(`write-swift`), interaction (`gestures`, `choreograph`, `interrupt-ui`),
layout stress (`break-ui`, `fix-layout-shift`), and motion review
(`improve-animations`, `find-animation-opportunities`, `review-animations`,
`remove-animations`, `animation-vocabulary`) notes cover host hub, provisioning,
logs, dialogs, settings, and Files surfaces.

### Phase 4: parity, hardening, and release

- Complete the compatible parity matrix audit for host tools and document
  exclusions and replacements. Update the config gate so every existing package
  has a status.
- Harden Nix builds on device, thermal and memory limits, jetsam handling, and
  suspension behavior.
- Add performance benchmarks and tune JIT, GPU, and startup paths.
- Apply all five required review lanes to the final UI pass: design
  (`apple-design`, `emil-design-eng`), Swift (`write-swift`), interaction
  (`gestures`, `choreograph`, `interrupt-ui`), layout stress (`break-ui`,
  `fix-layout-shift`), and motion review (`improve-animations`,
  `find-animation-opportunities`, `review-animations`, `remove-animations`,
  `animation-vocabulary`). At the start of the pass, run
  `improve-animations` and `find-animation-opportunities` with
  `animation-vocabulary` naming findings; close with `review-animations` and
  `remove-animations`.
- Confirm every UI phase has recorded notes for design, Swift, interaction,
  layout stress, and motion review linked to screenshots, interaction
  recordings, or device checkpoints.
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

Exit criteria: every parity matrix row has a status, both repository gates are
green, CI release publishes the signed-provenance artifacts and validated
AltStore `source.json`, migration of `awsl`, `apc`, `awin`, `amac`,
`amac-intel`, and iOS entries is complete, every UI phase has recorded design,
Swift, interaction, layout stress, and motion review notes with artifact
evidence, the manual device checklist is checked off, and the merge is
approved.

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
  Files browser, compact hub fallback states, capability fallback states, and
  the single-scene fallback.
- GitHub Actions uploads screenshots, interaction and layout-shift
  recordings, logs, and separate `.xcresult` failure bundles as simulator
  artifacts. UI changes cite those artifacts; there is no local simulator or
  Mac.
- GitHub Actions Linux checks cover Rust, Swift where available, Nix
  evaluation, shell, config, docs, and generated CLI blocks. A separate
  actionlint job validates the workflow. The device job validates IPA structure,
  checksums, source tarballs, CLI artifacts, and `source.json` before release.
- Each UI phase keeps recorded design, Swift, interaction, layout stress, and
  motion review notes from the adopted skills, with findings, kept or removed
  motion decisions, and artifact links. Missing notes block phase exit. CI
  uploads screenshots and logs but does not invoke skills.
- Physical-device checklists for bootstrap, terminal, local Nix build, JIT on
  and off, GPU paths and software fallback, Wayland and XWayland export, audio,
  input and IME, background keepalive, iCloud backup and bookmark mounts, Files,
  external display scene, provisioning trust flows, and secrets broker
  behavior.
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
  in Stage Manager. External display support is one scene extending the desktop,
  not a second workspace.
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
