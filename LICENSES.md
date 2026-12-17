# Third-party licenses

This repository is GPL-3.0-or-later (see [LICENSE](LICENSE)). This page records
the license audit of what the app repository consumes, ships, or fetches at
runtime, and flags anything that needs review before redistribution.

## Compatible

- Root Rust workspace and its crates.io dependencies: permissive licenses
  (MIT, Apache-2.0, MIT/Apache-2.0, Unicode-3.0, Unlicense/MIT, and
  Apache-2.0-with-LLVM-exception). No GPL-2.0-only, LGPL-only, SSPL, BUSL,
  Elastic, Commons Clause, or unlicensed crate.
- `pkgs/herdr-sidebar` lockfile: permissive licenses only. `terminfo`
  (WTFPL) and `termina` (MIT or MPL-2.0) are compatible; `r-efi` offers an MIT
  alternative to its LGPL term.
- Flake inputs `nixpkgs*`, `nix-darwin`, `home-manager*`, `sops-nix*`,
  `nix-homebrew`, `rust-overlay`, `flake-compat`, `frex-src`, `ttt-editor-src`,
  `herdr-bar-src`, `agent-skills-src`, `avoid-ai-writing-src` and
  `emil-skills-src`: MIT. `nixos-wsl` and `herdr-src`: Apache-2.0.
  `brew-src`: BSD-2-Clause. `rom`: EUPL-1.2, whose appendix lists GPL v2/v3
  as compatible.
- Runtime Python MCP tools: `serena-agent` GPL-3.0-or-later, `headroom-ai`
  Apache-2.0. Both are fetched at runtime, not vendored.
- Vendored Node assets: the Catppuccin theme, the `markdown-preview` and ttt
  theme plugins, and the herdr integration files are MIT or Apache-2.0.

## Incompatible or needs review

| Component | License | Where | Note |
| --- | --- | --- | --- |
| `rex` flake input | Proprietary (`unfree`) | `flake.nix`, upstream `flake.nix` | Personal host integration, not part of the iOS app binary. It cannot be redistributed with the GPL-covered app. |
| `nuvio`, `vscode-cli`, `rex-app` | `unfree` | `pkgs/*/default.nix` | Personal tool packages. They move to the personal `anix-config` repo and are not redistributed with the app. |
| `@tarquinen/opencode-dcp` | AGPL-3.0-or-later | runtime npm plugin in `home/default/opencode/opencode.json` | Fetched at `@latest`, not vendored. The local `@winona/opencode-dcp-fix` is independent code (it reads DCP state files but copies no DCP source), so it stays under this repository's license. |
| `opencode-mobile-notifications` | No license field | runtime npm plugin | Unpinned `@latest`; do not redistribute it. |
| `home/default/opencode/plugins/rtk.ts` | No statement | repo plugin | Authored or adapted here; covered by the repository license. |
| `home/default/opencode/plugins/rootshell-push.ts` | No statement | managed extension | Managed extension header, no upstream license text; treat as repository-licensed unless upstream says otherwise. |

Runtime npm plugins are installed from `@latest` and are not part of any release
artifact. Pin them before relying on the audited versions.

## Not determined

- The origin and exact license of `rtk.ts` and `rootshell-push.ts`.
- The third-party contents of the prebuilt proprietary binaries (`rex`,
  `nuvio`, `vscode-cli`, `rex-app`) and the prebuilt `opencode-official` Bun
  binary (declared MIT).
- The full license inventory of a NixOS system closure. nixpkgs itself is MIT,
  but the closure aggregates separate programs under other licenses (the Linux
  kernel is GPL-2.0-only). Aggregation is not linking, but a distributor still
  has to meet each component's terms.
