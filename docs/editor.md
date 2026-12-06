# Editor

Herdr runs the terminal workspace, ttt opens files, and Rootshell is the iOS and
iPadOS client. The Rootshell and Herdr wiring is in [How it works](how-it-works.md).

## Herdr keys

| Key | Result |
| --- | --- |
| `prefix+i` | IDE layout: sidebar, agent pane, ttt at 35% |
| `prefix+k` | command bar as a full-tab overlay |
| `prefix+s` | sidebar docked on a wide tab, overlay on a narrow one |
| `prefix+e` | ttt in a new pane |

If a plugin link failed at activation, run `herdr plugin link` and try the key
again.

## OpenCode

When OpenCode runs in a Herdr pane, Herdr shows its session and working,
blocked, or idle state. OMO Slim opens a mini viewer pane per subagent in
Herdr or Rex, except explorer and librarian; the scrollbar hides in a narrow or portrait terminal.

## Rootshell control mode

Create these profiles in Rootshell by hand:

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
the Herdr binary.

## tssh

- Add a tssh profile named `anix` for `<ANIX_USER>@anix` on port 4597.
- Run `tssh`.
- Pick `anix`. You land in a shell on the host.
- Keep tssh-only options in `~/.ssh/password`, not `~/.ssh/config`. OpenSSH
  does not read that file.
- Use `ssh` for scripts and builds.

## ttt

- `anix ttt handoff vscode <PATH> [LINE] [COL]` opens that file in VS Code on
  the Mac at the line and column.
- `<PATH>` must be under the shared project root, or the command exits 2.
- The file must exist and the code tunnel must be running, or the command exits
  1.

## VS Code handoff

1. Install VS Code on the Mac at
   `/Applications/Visual Studio Code.app`.
2. Sign in to the tunnel once with
   `VSCODE_CLI_USE_FILE_KEYCHAIN=1 code tunnel user login --provider github`.
3. Run `anix ttt handoff vscode src/app/Main.swift 12`. VS Code opens that file at
   line 12 in the shared root.

## What stays manual

- Sign in to Xcode with an Apple ID.
- Select a team in Xcode.
- Approve App Management for Terminal on the first Mac switch.
