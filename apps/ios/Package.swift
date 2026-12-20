// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "AnixCore",
    platforms: [
        .iOS("26.0"),
        .macOS("14.0"),
    ],
    products: [
        .library(name: "AnixCore", targets: ["AnixCore"]),
    ],
    targets: [
        // The Generated directory holds UniFFI output that XcodeGen compiles
        // through its own module map.
        .target(name: "AnixCore", exclude: ["Generated"]),
        .target(
            name: "AnixShell",
            path: ".",
            sources: ["Sources/AnixShell", "Shared"]
        ),
        .testTarget(name: "AnixTests", dependencies: ["AnixCore", "AnixShell"]),
    ],
    swiftLanguageModes: [.v6]
)
