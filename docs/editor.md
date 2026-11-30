# Editor

Herdr owns the terminal workspace, ttt edits, OpenCode runs the agent, and
Rootshell is the iOS and iPadOS client.

## Layout

`prefix+i` builds the IDE layout: Explorer sidebar, agent pane, ttt at 35%.

| Key | Action |
| --- | --- |
| `prefix+i` | IDE layout: sidebar, agent, ttt |
| `prefix+k` | command bar as a full-tab overlay |
| `prefix+s` | sidebar: docked wide, overlay narrow |
| `prefix+e` | open ttt in a new pane |

The sidebar is the patched `herdr-sidebar` build, linked during activation. If
the link fails, run `herdr plugin link`.

## Rootshell control mode

Rootshell and `tssh` use tsshd, which bootstraps from the normal SSH login, so
anix keeps sshd on 4597. The firewall accepts TCP 4597, TCP 2049, and the tsshd
UDP range from the tailnet and the WSL localhost relay.

Control mode sends Herdr raw terminal bytes, so TUI keybindings never fire.
Each shortcut runs `anix herdr action` instead:

| Action | Result |
| --- | --- |
| `ide` | build the IDE layout |
| `bar` | open the command bar as an overlay |
| `sidebar` | show or focus the Explorer |
| `ttt` | open ttt in a new pane |

Point one Rootshell profile at one action. The script finds Herdr on `PATH`,
through `HERDR_BIN_PATH`, or at `~/.local/opt/herdr-rootshell/bin/herdr`.

## ttt

ttt opens in a pane with a mode 700 temporary directory under
`XDG_RUNTIME_DIR`, with `markdown-preview`, `handoff`, and the Catppuccin
Mocha theme.

`handoff` runs `anix ttt handoff vscode <path> [line] [col]`: it resolves the
path under the project root, checks the code tunnel, and opens VS Code on the
Mac at that line. It needs `ANIX_MAC_USER` and `ANIX_MAC_HOME`.

## OpenCode

`home/default/opencode/` supplies `opencode.json`, `cli.json`, the
oh-my-opencode-slim config, quota settings, one command, a theme, and plugins.
Activation installs writable copies and backs up a changed destination under
`~/.local/state/anix/opencode-backups`.

The config expects Headroom on `127.0.0.1:8787`; anix runs it as a user
service, and OpenCode reaches it as an MCP server, a provider, and a plugin.
`fff-mcp` and serena are MCP servers as well. Four plugins run locally:
`herdr-agent-state`, `rootshell-push`, `rtk`, and `dcp-fix`.

## Links

`BROWSER` points at the vendored `xdg-open`, which sends HTTP(S) links to the
device under Herdr or Mosh and falls back to the desktop browser.

`rootshell-open` emits an iTerm2 OSC 1337 `OpenURL` sequence; `--clipboard`
emits OSC 52. Inside tmux the plain variant needs `allow-passthrough`.

## VS Code

Desktop VS Code on the Mac reads `settings.json` and `keybindings.json` from
`home/default/editors/`. The tunnel installs `extensions-remote.txt` and
merges `machine-settings.json` into the server's machine settings.

## What stays manual

- Create the Rootshell profiles: anix 4597, APC 3695, amac 22
- Sign in to the VS Code tunnel once with GitHub
- Sign in to Xcode with an Apple ID and select a team
- Approve App Management for Terminal on the first Mac switch
