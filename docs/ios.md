# iOS

`anix dev` runs the local gate and the GitHub Actions helpers. `anix ios`
manages devices, apps, and the config repository. Both run on Linux and macOS.
A command that needs tooling the platform lacks exits 3.

## Requirements

- A git checkout of this repository.
- `gh` for the CI commands.
- `xtool` and a local iOS SDK for `anix dev build`.

## Run the local gate

`anix dev check` runs `scripts/check.sh` from the repository root and
streams its output. It exits 0 when the gate passes and 1 when it fails.
`anix dev check --fast` runs the short iteration gate.

## Work with CI

`anix dev ci` dispatches the `ci` workflow on the active remote.
`--workflow NAME` picks another workflow and `--ref REF` picks a branch or
SHA. Add `--watch` to follow the run.

```sh
anix dev ci --watch
```

`anix dev logs <run-id>` streams a run's logs (`--job NAME` narrows them,
`--follow` waits for the run first). `anix dev artifacts <run-id> --out DIR`
downloads its artifacts, such as screenshots, logs, and `.xcresult` files.

## Compile check

On Linux, `anix dev build --sdk PATH` runs `xtool dev build` with `SDKROOT`
set to a local iOS SDK. It is a compile check, not UI or simulator evidence.
The command exits 3 when `xtool` or the SDK is missing.

## Manage devices and apps

Device commands take `--host NAME`; see [Choose a host](#choose-a-host).

```sh
anix ios pair --host aphone
anix ios provision --host aphone --method github
anix ios bootstrap --host aphone --image /path/to/image
anix ios status --host aphone
```

The device transport lives in the anix iOS app. Outside iOS these commands
exit 3 with `requires the anix iOS app` instead of faking success.

## Work with the config repository

`anix ios config show` prints the resolved repository and whether
`hosts/inventory.toml` exists. `anix ios config validate --host aphone`
parses the inventory as TOML and exits 2 on a parse error or an unknown
host. `anix ios config sync` sends the repository to the app, and outside
iOS it exits 3 too.

## Choose a host

`--host NAME` wins, then `ANIX_HOST` (empty is unset), then this machine's
inventory entry or local name (`anix` on Linux, `amac` on macOS). `rebuild`,
`doctor`, and `mac` all accept `--host`.

Names match `^a[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$` and are at most 32
characters. An invalid or undeclared name exits 2, the latter listing the
valid hosts; `anix` stays accepted while this machine uses it.

## JSON output

Every command accepts `--json` and prints one envelope on stdout:

```json
{ "ok": true, "command": "ios status", "data": {}, "error": null }
```

Exit codes are 0 for success, 1 for a failed operation, 2 for a usage or
inventory error, 3 for an unavailable platform or tool, and 4 for a
transport error.

[Reference](reference.md) lists every command, flag, and exit code.
