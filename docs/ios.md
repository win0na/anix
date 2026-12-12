# iOS

Builds, tests, and runs an iOS app on a simulator from Linux, and with Xcode on
a Mac. The project is found from the current directory, so run the commands from
the app or pass `--project`.

## Requirements

- Linux with `/dev/kvm`, user namespaces, and a Vulkan driver. simbox falls back
  to software Vulkan, which works without a GPU and is slow.
- A local `Xcode 26.xip` for the iOS SDK. simbox extracts the SDK from the file.
- An iOS project: `project.yml`, an `.xcworkspace`, an `.xcodeproj`, or a
  `Package.swift`.

`anix.simbox.enable` installs `simbox` and `vulkan-tools` on a NixOS host. The
package carries the host libraries the UBI Swift toolchain expects. The module
never installs an SDK or a simulator runtime.

## Install the toolchain

Point setup at the Xcode archive once. The first run builds xtool from source
(about seven minutes) and extracts the SDK. simbox keeps the engine, Swift,
xtool, and the SDK in the user's data directories.

```sh
anix ios setup --xip ~/Downloads/Xcode.xip
```

Check the result before the first build. A failed `engine` or `toolchain` row
stops the build, and setup is safe to rerun.

```sh
anix ios doctor
```

## Build and run

List the simulators, then boot one.

```sh
anix ios devices
anix ios boot ipad-pro-m5
```

Build the Debug configuration and launch the app. `--release` builds the Release
configuration, `--no-build` reuses the last app, and `--start` boots a stopped
simulator first.

```sh
anix ios run --device ipad-pro-m5
```

Build or test without launching. `test` runs XCTest and Swift Testing on the
simulator.

```sh
anix ios build --device ipad-pro-m5
anix ios test --device ipad-pro-m5
```

## Capture a screenshot

A simulator screenshot is the evidence for a UI change. `--scale 2` halves the
image.

```sh
anix ios shot ipad-pro-m5 --out /tmp/c41.png
```


## macOS

On a Mac, the same commands use `xcodebuild` and `xcrun simctl`. Pass the scheme
that Xcode sees, because there is no simbox to derive it.

```sh
anix ios run --scheme c41 --device "iPad Pro 13-inch (M4)"
```

## Limits

- simbox runs Apple's simulators, not the Mac. Device builds and signing are a
  separate step.
- Software Vulkan is enough to check layout and behavior. It does not prove the
  frame rate.
- The engine and runtimes pin to an iOS 27.2 catalog. A build that targets iOS
  26 still installs and runs there.
