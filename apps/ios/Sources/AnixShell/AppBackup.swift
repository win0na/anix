import Foundation

/// Where a completed backup was written.
public enum BackupDestination: String, Codable, Equatable, Sendable {
    case iCloud
    case local

    public var displayName: String {
        switch self {
        case .iCloud: "iCloud"
        case .local: "Local"
        }
    }
}

/// One guest home file recorded in a versioned backup manifest.
public struct BackupFile: Codable, Equatable, Sendable {
    public let path: String
    public let sizeBytes: Int64
    public let modifiedAt: Date

    public init(path: String, sizeBytes: Int64, modifiedAt: Date) {
        self.path = path
        self.sizeBytes = sizeBytes
        self.modifiedAt = modifiedAt
    }
}

/// Versioned metadata for a config, settings, and selected guest home backup.
///
/// File contents stay in the app-managed backup container; this manifest
/// records which files and settings a version contains without secrets.
public struct BackupManifest: Codable, Equatable, Sendable {
    public static let currentSchemaVersion = 1

    public let schemaVersion: Int
    public let createdAt: Date
    public let configRepositoryLocation: String?
    public let runtimeSettings: RuntimeSettings
    public let files: [BackupFile]

    public var totalBytes: Int64 {
        files.reduce(0) { $0 + $1.sizeBytes }
    }

    public init(
        schemaVersion: Int = BackupManifest.currentSchemaVersion,
        createdAt: Date,
        configRepositoryLocation: String?,
        runtimeSettings: RuntimeSettings,
        files: [BackupFile]
    ) {
        self.schemaVersion = schemaVersion
        self.createdAt = createdAt
        self.configRepositoryLocation = configRepositoryLocation
        self.runtimeSettings = runtimeSettings
        self.files = files
    }
}

/// Result of storing one backup manifest.
public struct BackupReceipt: Equatable, Sendable {
    public let manifest: BackupManifest
    public let destination: BackupDestination
    public let fileName: String
    public let isConflictCopy: Bool
    public let iCloudUnavailableReason: String?
    public let totalBytes: Int64

    public init(
        manifest: BackupManifest,
        destination: BackupDestination,
        fileName: String,
        isConflictCopy: Bool,
        iCloudUnavailableReason: String?,
        totalBytes: Int64
    ) {
        self.manifest = manifest
        self.destination = destination
        self.fileName = fileName
        self.isConflictCopy = isConflictCopy
        self.iCloudUnavailableReason = iCloudUnavailableReason
        self.totalBytes = totalBytes
    }
}

public enum BackupError: LocalizedError, Equatable, Sendable {
    case noBackupableFiles
    case outsideGuestHome(String)
    case invalidPath(String)
    case unsupportedSchemaVersion(Int)
    case quotaExceeded(limitBytes: Int64, requestedBytes: Int64)

    public var errorDescription: String? {
        switch self {
        case .noBackupableFiles:
            return "Select guest home files that are not secrets or runtime images."
        case .outsideGuestHome(let path):
            return "\(path) is outside the guest home backup scope."
        case .invalidPath(let path):
            return "\(path) is not a valid guest home file path."
        case .unsupportedSchemaVersion(let version):
            return "Backup manifest schema version \(version) is not supported."
        case .quotaExceeded(let limitBytes, let requestedBytes):
            return "The backup needs \(requestedBytes) bytes but only \(limitBytes) bytes are available."
        }
    }
}

/// Builds manifests and keeps excluded runtime and secret paths out of them.
public enum BackupPlanner {
    public static let defaultGuestHomeRoot = "/home/guest"

    public static func isExcluded(_ path: String) -> Bool {
        if path == "/nix/store" || path.hasPrefix("/nix/store/") {
            return true
        }
        if path == "/rootfs" || path.hasPrefix("/rootfs/") {
            return true
        }
        let components = path.split(separator: "/").map(String.init)
        if components.contains("secrets") || components.contains(".ssh") {
            return true
        }
        guard let name = components.last else { return false }
        return name == "age.key" || name == "id_ed25519" || name == "id_rsa"
    }

    public static func files(
        from entries: [FileEntry],
        guestHomeRoot: String = defaultGuestHomeRoot
    ) throws -> [BackupFile] {
        let root = guestHomeRoot.hasSuffix("/") && guestHomeRoot != "/"
            ? String(guestHomeRoot.dropLast())
            : guestHomeRoot
        let prefix = root == "/" ? "/" : root + "/"
        var byPath: [String: BackupFile] = [:]

        for entry in entries where !entry.isDirectory {
            guard entry.path.hasPrefix("/"), !entry.path.contains("/../") else {
                throw BackupError.invalidPath(entry.path)
            }
            guard !isExcluded(entry.path) else { continue }
            guard entry.path.hasPrefix(prefix) else {
                throw BackupError.outsideGuestHome(entry.path)
            }
            byPath[entry.path] = BackupFile(
                path: entry.path,
                sizeBytes: entry.sizeBytes,
                modifiedAt: entry.modifiedAt
            )
        }

        let files = byPath.values.sorted { $0.path < $1.path }
        guard !files.isEmpty else {
            throw BackupError.noBackupableFiles
        }
        return files
    }

    public static func plan(
        entries: [FileEntry],
        guestHomeRoot: String = defaultGuestHomeRoot,
        configRepositoryLocation: String?,
        runtimeSettings: RuntimeSettings,
        createdAt: Date
    ) throws -> BackupManifest {
        BackupManifest(
            createdAt: createdAt,
            configRepositoryLocation: configRepositoryLocation,
            runtimeSettings: runtimeSettings,
            files: try files(from: entries, guestHomeRoot: guestHomeRoot)
        )
    }
}

/// Recursively reads guest home entries through the file browser service.
public enum BackupHarvester {
    public static func collectGuestHomeFiles(
        using browser: any FileBrowserServicing,
        guestHomeRoot: String = BackupPlanner.defaultGuestHomeRoot
    ) async throws -> [FileEntry] {
        var pending = [guestHomeRoot]
        var files: [FileEntry] = []

        while let directory = pending.popLast() {
            guard !BackupPlanner.isExcluded(directory) else { continue }
            let children = try await browser.listDirectory(directory)
            for entry in children {
                if entry.isDirectory {
                    if !BackupPlanner.isExcluded(entry.path) {
                        pending.append(entry.path)
                    }
                } else {
                    files.append(entry)
                }
            }
        }
        return files
    }
}

/// Avoids overwriting an existing backup by naming a conflict copy.
public enum BackupNameResolver {
    public static func availableName(baseName: String, existing: [String]) -> String {
        guard existing.contains(baseName) else { return baseName }

        let existingNames = Set(existing)
        let nsName = baseName as NSString
        let ext = nsName.pathExtension
        let stem = ext.isEmpty ? baseName : nsName.deletingPathExtension
        var copy = 1
        while true {
            let suffix = copy == 1
                ? " (conflicted copy)"
                : " (conflicted copy \(copy))"
            let candidate = ext.isEmpty
                ? stem + suffix
                : stem + suffix + "." + ext
            if !existingNames.contains(candidate) {
                return candidate
            }
            copy += 1
        }
    }
}
