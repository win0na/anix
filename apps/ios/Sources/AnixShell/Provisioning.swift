import Foundation

/// A host onboarding flow offered by the Host Hub.
public enum ProvisioningKind: String, CaseIterable, Identifiable, Sendable {
    case freshNixOS
    case macPrep
    case awinWindows
    case awslWSL
    case iosBootstrap

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .freshNixOS: "Fresh NixOS"
        case .macPrep: "Prepare Mac"
        case .awinWindows: "Windows (awin)"
        case .awslWSL: "NixOS WSL (awsl)"
        case .iosBootstrap: "iOS Bootstrap"
        }
    }

    /// Whether the flow installs onto a block device and needs a target disk.
    public var requiresDisk: Bool {
        switch self {
        case .freshNixOS, .awinWindows, .awslWSL:
            true
        case .macPrep, .iosBootstrap:
            false
        }
    }

    public var summary: String {
        switch self {
        case .freshNixOS:
            "Install NixOS over SSH after a read-only preflight and typed disk confirmation."
        case .macPrep:
            "Prepare an existing Mac over SSH with host key verification."
        case .awinWindows:
            "Install the Windows side and a NixOS WSL host from a generic release installer."
        case .awslWSL:
            "Install NixOS WSL from the generic Windows release installer."
        case .iosBootstrap:
            "Set up another iOS device from pinned GitHub Releases artifacts."
        }
    }
}

/// The decision for the first SSH host key seen before a pin is replaced.
public enum HostKeyPinDecision: Equatable, Sendable {
    case matches
    case firstConnection
    case changed
    case invalid
}

/// Host key pinning rules: first use requires out-of-band confirmation, a
/// changed key blocks until the user explicitly replaces the pin.
public enum HostKeyPinning {
    public static func normalize(_ fingerprint: String) -> String {
        fingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    public static func decision(presented: String, pinned: String?) -> HostKeyPinDecision {
        let presented = normalize(presented)
        guard !presented.isEmpty else { return .invalid }
        guard let pinned, !normalize(pinned).isEmpty else { return .firstConnection }
        return presented == normalize(pinned) ? .matches : .changed
    }
}

/// One disk reported by a target host during preflight.
public struct ProvisioningDisk: Identifiable, Equatable, Hashable, Sendable {
    public let path: String
    public let sizeBytes: Int64
    public let isRemovable: Bool

    public var id: String { path }

    public init(path: String, sizeBytes: Int64, isRemovable: Bool = false) {
        self.path = path
        self.sizeBytes = sizeBytes
        self.isRemovable = isRemovable
    }
}

/// Read-only facts gathered before an install starts.
public struct ProvisioningPreflight: Equatable, Sendable {
    public let hostname: String
    public let operatingSystem: String
    public let architecture: String
    public let machineModel: String
    public let disks: [ProvisioningDisk]
    public let networkAvailable: Bool

    public init(
        hostname: String,
        operatingSystem: String,
        architecture: String,
        machineModel: String,
        disks: [ProvisioningDisk],
        networkAvailable: Bool
    ) {
        self.hostname = hostname
        self.operatingSystem = operatingSystem
        self.architecture = architecture
        self.machineModel = machineModel
        self.disks = disks
        self.networkAvailable = networkAvailable
    }
}

/// What the user expects to find and install onto.
public struct ProvisioningTarget: Equatable, Sendable {
    public let kind: ProvisioningKind
    public let expectedHostname: String
    public let expectedArchitecture: String
    public let diskPath: String?
    public let minimumDiskBytes: Int64

    public init(
        kind: ProvisioningKind,
        expectedHostname: String,
        expectedArchitecture: String = "aarch64",
        diskPath: String? = nil,
        minimumDiskBytes: Int64 = 8 * 1024 * 1024 * 1024
    ) {
        self.kind = kind
        self.expectedHostname = expectedHostname
        self.expectedArchitecture = expectedArchitecture
        self.diskPath = diskPath
        self.minimumDiskBytes = minimumDiskBytes
    }
}

/// A reason the preflight does not match the target. Any issue cancels the
/// flow before a destructive install runs.
public enum ProvisioningPreflightIssue: Equatable, Hashable, Sendable {
    case networkUnavailable
    case hostnameMismatch(expected: String, actual: String)
    case architectureMismatch(expected: String, actual: String)
    case targetDiskMissing(path: String)
    case targetDiskTooSmall(path: String, minimumBytes: Int64, actualBytes: Int64)

    public var message: String {
        switch self {
        case .networkUnavailable:
            return "The host is not reachable on the network."
        case .hostnameMismatch(let expected, let actual):
            return "Expected host \(expected), found \(actual)."
        case .architectureMismatch(let expected, let actual):
            return "Expected architecture \(expected), found \(actual)."
        case .targetDiskMissing(let path):
            return "Target disk \(path) was not found."
        case .targetDiskTooSmall(let path, let minimumBytes, let actualBytes):
            return "Target disk \(path) is smaller than the \(ByteCountFormatter.string(fromByteCount: minimumBytes, countStyle: .file)) minimum (found \(ByteCountFormatter.string(fromByteCount: actualBytes, countStyle: .file)))."
        }
    }
}

/// Evaluates a preflight against the target before provisioning.
public enum ProvisioningPreflightEvaluator {
    public static func evaluate(
        _ preflight: ProvisioningPreflight,
        for target: ProvisioningTarget
    ) -> [ProvisioningPreflightIssue] {
        var issues: [ProvisioningPreflightIssue] = []

        if !preflight.networkAvailable {
            issues.append(.networkUnavailable)
        }

        let expectedHost = target.expectedHostname
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let actualHost = preflight.hostname
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if !expectedHost.isEmpty, expectedHost != actualHost {
            issues.append(.hostnameMismatch(expected: expectedHost, actual: actualHost))
        }

        let expectedArch = target.expectedArchitecture
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        let actualArch = preflight.architecture
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        if !expectedArch.isEmpty, expectedArch != actualArch {
            issues.append(.architectureMismatch(expected: expectedArch, actual: actualArch))
        }

        if let rawPath = target.diskPath {
            let path = rawPath.trimmingCharacters(in: .whitespacesAndNewlines)
            if !path.isEmpty {
                if let disk = preflight.disks.first(where: { $0.path == path }) {
                    if disk.sizeBytes < target.minimumDiskBytes {
                        issues.append(
                            .targetDiskTooSmall(
                                path: path,
                                minimumBytes: target.minimumDiskBytes,
                                actualBytes: disk.sizeBytes
                            )
                        )
                    }
                } else {
                    issues.append(.targetDiskMissing(path: path))
                }
            }
        }

        return issues
    }
}

/// Typed confirmation for the hostname and, when applicable, the target disk.
public struct ProvisioningConfirmation: Equatable, Sendable {
    public let expectedHostname: String
    public let expectedDiskPath: String?

    public init(target: ProvisioningTarget) {
        self.expectedHostname = target.expectedHostname
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let diskPath = target.diskPath?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        self.expectedDiskPath = (diskPath?.isEmpty ?? true) ? nil : diskPath
    }

    public func isValid(hostname: String, diskPath: String? = nil) -> Bool {
        let typedHost = hostname.trimmingCharacters(in: .whitespacesAndNewlines)
        guard typedHost == expectedHostname else { return false }
        guard let expectedDiskPath else { return true }
        let typedDisk = diskPath?
            .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return typedDisk == expectedDiskPath
    }
}
