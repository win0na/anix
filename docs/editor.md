# Editor

Herdr owns the terminal workspace, ttt is the editor pane, OpenCode runs the
agent, and Rootshell is the client on iOS or iPadOS. This page covers how the
pieces fit and which parts stay manual.

## Layout

`prefix+i` builds the IDE layout in the focused workspace: Explorer sidebar on
the left, agent pane in the center, ttt on the bottom at 35%.

| Key | Action |
| --- | --- |
| `prefix+i` | IDE layout: sidebar, agent, ttt |
| `prefix+k` | command bar as a full-tab overlay |
| `prefix+s` | sidebar: docked on a wide tab, overlay on a narrow one |
| `prefix+e` | open ttt in a new pane |

The sidebar is the patched `herdr-sidebar` build. Home Manager links it during
activation; if the link fails, run `herdr plugin link` and reopen Herdr.

`home/default/herdr/config.toml` hides the tab row, keeps the desktop layout at
phone widths, and turns on kitty graphics. The palette is Catppuccin Mocha.

## Rootshell control mode

Rootshell reaches anix over tssh, its roaming transport. tsshd is the server
half and bootstraps from the normal SSH login, so anix keeps sshd on port 22.
The firewall accepts TCP 22, TCP 2049, and the tsshd UDP range from the
tailnet only.

A control-mode session sends Herdr raw terminal bytes, so TUI keybindings never
fire. Each shortcut you want on the device runs `herdr-action` instead:

| Action | Result |
| --- | --- |
| `ide` | build the IDE layout |
| `bar` | open the command bar as an overlay |
| `sidebar` | show or focus the Explorer |
| `ttt` | open ttt in a new pane |

Point one Rootshell profile at one action. The script finds Herdr on `PATH`,
through `HERDR_BIN_PATH`, or at `~/.local/opt/herdr-rootshell/bin/herdr`.

Creating the profiles and setting tssh to port 22 are device-side steps.

## ttt

ttt opens in a pane with its own temporary directory under
`XDG_RUNTIME_DIR`, mode 700. Three plugins are enabled:
`markdown-preview`, `handoff`, and the Catppuccin Mocha theme.

The handoff plugin calls `ttt-handoff vscode <path> [line] [col]`. It resolves
the path under the project root, checks that the code tunnel is running, then
opens VS Code on the Mac at that line through `tunnel+anix`. It refuses paths
outside the project root and needs `ANIX_MAC_USER` and `ANIX_MAC_HOME`.

## OpenCode

`home/default/opencode/` supplies the agent configuration: `opencode.json`,
`cli.json`, `oh-my-opencode-slim.json`, quota settings, one command, a theme,
and plugins. OpenCode rewrites some of these files, so activation installs
writable copies and backs up a changed destination under
`~/.local/state/anix/opencode-backups`.

The config expects Headroom on `127.0.0.1:8787`. anix runs it as a user
service with `uvx`, and OpenCode reaches it as an MCP server, a provider, and a
plugin. `fff-mcp` and serena are MCP servers as well.

Four plugins run locally: `herdr-agent-state` reports working and blocked
states to Herdr, `rootshell-push` sends completion notifications to the device,
`rtk` rewrites commands for token savings, and `dcp-fix` repairs the dynamic
context plugin.

## Links

`BROWSER` points at the vendored `xdg-open`, which sends HTTP(S) links to the
device when the session runs under Herdr or Mosh, and falls back to the desktop
browser otherwise.

`rootshell-open` emits an iTerm2 OSC 1337 `OpenURL` sequence. The
`--clipboard` variant emits an OSC 52 envelope instead, for clients that put
links on the device clipboard. Inside tmux the plain variant needs
`allow-passthrough` on.

## VS Code

Desktop VS Code on the Mac reads `settings.json` and `keybindings.json` from
`home/default/editors/`. The tunnel on anix installs the extensions in
`extensions-remote.txt` and merges `machine-settings.json` into the server's
machine settings, which the tunnel rewrites.

## What stays manual

- Create the Rootshell profiles and set the tssh port to 22.
- Sign in to the VS Code tunnel once with GitHub.
- Sign in to Xcode with an Apple ID and select a team for iOS builds.
- Approve App Management for Terminal on the first Mac switch.
