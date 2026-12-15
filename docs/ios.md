# iOS

Builds, tests, and runs an iOS app on a simulator from the Mac. Run these
commands on macOS; they exit 2 on other hosts.

## Requirements

- macOS 15 or newer with Xcode and an iOS simulator runtime.
- `xcodegen` on `PATH` when a `project.yml` project has no `.xcodeproj`.
- An iOS project: `project.yml`, an `.xcworkspace`, an `.xcodeproj`, or a
  `Package.swift`.

`build`, `test`, and `run` find the nearest project above the current directory
and require `--scheme NAME`. Pass `--project DIR` from elsewhere.

## Check Xcode

Run the check from the project.

```sh
anix ios doctor
```

The report covers the project, `xcodebuild`, and the simulator runtimes. Exit
0 means the toolchain is ready; exit 1 names the missing piece.

## Build and run

List the simulators.

```sh
anix ios devices
```

Boot a simulator with a name from that list.

```sh
anix ios boot "iPhone 16"
```

Build the Debug configuration, boot the simulator, and launch the app. Pass
`--release` for the Release configuration and `--no-build` to reuse the last
build.

```sh
anix ios run --scheme App --device "iPhone 16"
```

Build without launching. The build uses a generic simulator destination when
`--device` is omitted.

```sh
anix ios build --scheme App
```

Run the tests on a simulator. Pass the device that should run them.

```sh
anix ios test --scheme App --device "iPhone 16"
```

Stop the simulator when you finish.

```sh
anix ios stop "iPhone 16"
```

## Capture a screenshot

Save the current simulator screen as a PNG.

```sh
anix ios shot "iPhone 16" --out /tmp/app.png
```

## Limits

- The commands target simulators. Device installs and signing stay in Xcode.

[Reference](reference.md) lists every command, flag, and exit code.
