# Editor

Herdr runs the terminal workspace, ttt opens files, and Rootshell is the iOS and
iPadOS client. Rex serves the same layout; see [Rex editor](rex.md#editor).

## Herdr keys

| Key | Result |
| --- | --- |
| `prefix+i` | IDE layout: sidebar, agent pane, ttt at 35% |
| `prefix+k` | command bar as a full-tab overlay |
| `prefix+s` | sidebar docked on a wide tab, overlay on a narrow one |
| `prefix+e` | ttt in a new pane |

If a plugin link failed at activation, run `herdr plugin link` and retry the key.

## OpenCode

Herdr shows OpenCode's state in its pane. OMO Slim opens
a viewer per subagent in Herdr or Rex (minimized in Rex), except explorer
and librarian.

## Rootshell control mode

Create these Rootshell profiles by hand:

- `anix`: `<ANIX_USER>@anix`, port 4597
- `apc`: `winni@apc`, port 3695
- `amac`: `<MAC_USER>@amac`, port 22

In control mode, Herdr keybindings do not fire. Set the profile's command to
`anix herdr action <ACTION>`.

| Action | Result |
| --- | --- |
| `ide` | build the IDE layout |
| `bar` | open the command bar as an overlay |
| `sidebar` | show or focus the Explorer |
| `ttt` | open ttt in a new pane |

If `anix herdr action` reports `herdr is not on PATH`, set `HERDR_BIN_PATH` to
the binary.

## tssh

- Add a tssh profile named `anix` for `<ANIX_USER>@anix` on port 4597.
- Run `tssh`, pick `anix`, and land in a shell on the host.
- Keep tssh-only options in `~/.ssh/password`, not `~/.ssh/config`. OpenSSH
  ignores `~/.ssh/password`.
- Use `ssh` for scripts and builds.

## ttt

- On Linux, ttt uses `cmd+e`/`ctrl+shift+e`, the IDE `ctrl+b>i`, and the tree
  `cmd+shift+e`/`ctrl+shift+f`. The iPad app keeps `cmd+e` and `cmd+shift+i`
  (composer); use `ctrl+b>i` for the IDE. Inside Herdr, use `prefix+i`.
  See [Rex](rex.md#editor).
- `anix ttt open PATH[:LINE[:COL]]` forwards to this window's ttt on Linux,
  refusing without one (`--new-window` starts one); elsewhere it starts ttt.
- `Enter` and double-click in frex open ttt too; `d` there opens ttt's diff
  through the Rex plugin, or the viewer below when ttt cannot.
- `anix ttt handoff vscode <PATH> [LINE] [COL]` opens a file in VS Code on the
  Mac, exiting 2 outside the root, 1 when either is missing.

## VS Code handoff

1. Install VS Code on the Mac at `/Applications/Visual Studio Code.app`.
2. Sign in to the tunnel once with
   `VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github`.
3. Run `anix ttt handoff vscode src/app/Main.swift 12`; VS Code opens line 12
   in the shared root.

## What stays manual

- Sign in to Xcode with an Apple ID and select a team.
- Approve App Management for Terminal on the first Mac switch.
