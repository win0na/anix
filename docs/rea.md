# REA

Installs REA and the native reverse-engineering tools, connects REA to
OpenCode, and prepares the IDA Free MCP plugin on anix and amac.

## Requirements

- The managed packages run on anix, Apple silicon Macs, and Intel Macs.
- Intel Macs have no Ghidra or JADX package in nixpkgs 26.05.
- IDA Free needs your own official installer and a valid licence.
- Analyze only software you own or are authorized to examine. Do not bypass
  DRM or licence checks.

## Install

Run a rebuild on the host.

```sh
anix rebuild
```

The switch installs `rea` 7.1.0, the reverse-engineering toolchain, the `rea`
MCP entry in `~/.config/opencode/opencode.json`, and the real workflow skill
files under `~/.config/opencode/skills/reverse-engineer-anything`. Restart
OpenCode after the switch.

## Prepare IDA Free

Put the official IDA Free installer on the host. The installer can be `.run`,
`.deb`, `.tar.*`, `.zip`, `.dmg`, or `.pkg`.

```sh
anix rea setup --ida-installer PATH_TO_INSTALLER --accept-ida-license
```

Archive installers unpack under `~/.local/share/anix/rea/ida-free`; `.run`
installers run the official silent install. The command downloads and verifies
the pinned `ida-free-mcp` plugin, installs it under `~/.idapro/plugins`, and
writes `~/.local/share/anix/rea/ida-mcp.json`. Without `--accept-ida-license`,
it asks first.

To prepare only the plugin and registration, omit `--ida-installer`. Use
`--dry-run` to see the plan. The command never reads, stores, or activates
licence keys.

Open a binary in IDA Free, start the plugin with Ctrl+Alt+M, and select the
`ida` provider in OpenCode.

## Check the setup

Run the status command after the rebuild.

```sh
anix rea status
```

The report covers REA, the OpenCode entry, the skill, each tool group, and the
IDA plugin and registration. Pass `--json` for one document. Exit 0 passes,
3 needs an action, and 1 fails.

## Limits

- Frida instrumentation needs the optional npm `frida` binding, which the
  pinned Nix package does not build. The `frida` command-line tools are
  installed.
- Binary Ninja is not a REA provider and is not installed.
- `anix rea setup` fetches the IDA plugin from its pinned release. IDA Free
  comes only from an installer you provide.

[Reference](reference.md) lists the managed paths and exit codes.
