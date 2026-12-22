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
        // through its own module map. SwiftPM cannot build the C shim or the
        // Xcode bridging header, so exclude them on this platform.
        .target(
            name: "AnixCore",
            exclude: [
                "Generated",
                "AnixSessionAudioShim.c",
                "AnixSessionAudioShim.h",
                "AnixCore-Bridging.h",
            ]
        ),
        .target(
            name: "AnixShell",
            dependencies: ["AnixCore"],
            path: ".",
            sources: ["Sources/AnixShell", "Shared"]
        ),
        .testTarget(name: "AnixTests", dependencies: ["AnixCore", "AnixShell"]),
    ],
    swiftLanguageModes: [.v6]
)
