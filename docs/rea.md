# REA

Installs REA and reverse-engineering tools through the `dev` profile and connects
REA to OpenCode.

## Requirements

- x86_64 NixOS with the `dev` profile.
- IDA Free needs a valid licence. HCLI can use `HCLI_API_KEY` or the sops
  secret at `/run/secrets/hcli-api-key`.
- Analyze only software you own or are authorized to examine.

## Install

```sh
anix profile add dev --yes
anix switch
```

The switch installs `rea` 7.1.0 and the managed toolchain in the user profile:
kuna, ghidra, jdk25, rizin, binutils, patchelf, frida-tools, jadx,
jadx-headless-mcp, apktool, mitmproxy, wireshark-cli, binwalk, unblob, pwntools,
hcli, and gdb on Linux. Packages missing for the host are skipped. It also adds
the `rea` MCP server to `~/.config/opencode/opencode.json` and copies the
`reverse-engineer-anything` skill to
`~/.config/opencode/skills/reverse-engineer-anything`. Restart OpenCode after
the switch.

## MCP and tools

The managed `rea` MCP entry sets tool paths for kuna, jadx-headless-mcp,
objdump, rizin, apktool, mitmdump, tshark, capinfos, binwalk, and gdb. It sets
`GHIDRA_INSTALL_DIR`, `JAVA_HOME`, and `REA_IDA_MCP_CONFIG` when those packages
exist. `hcli` reads `/run/secrets/hcli-api-key` when `HCLI_API_KEY` is unset.
See [Reference](reference.md) for paths and [Secrets](secrets.md) for secret
storage.

## IDA Free

The new CLI has no REA setup subcommand. Install IDA Free and any IDA MCP
plugin yourself, and point `REA_IDA_MCP_CONFIG` at the registration JSON if you
use it. Open a binary in IDA Free and select the `ida` provider in OpenCode.

## Limits

- Frida instrumentation needs the optional npm `frida` binding, which the pinned
  Nix package does not build. The `frida` command-line tools are installed.
- Binary Ninja is not a REA provider and is not installed.
- The managed packages run on x86_64 NixOS. Hosts missing a platform package
  skip that tool.
