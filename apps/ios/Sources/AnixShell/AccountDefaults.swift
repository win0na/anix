import Foundation

/// Typed values stored in account defaults.
///
/// Defaults seed a new host or device entry. Secret material is never stored
/// here; `secretReferences` holds inventory paths only.
public enum AccountDefaultValue: Codable, Equatable, Sendable {
    case string(String)
    case bool(Bool)
    case strings([String])
    case stringMap([String: String])
}

/// Fields covered by account defaults.
public enum AccountDefaultField: String, CaseIterable, Hashable, Sendable {
    case linuxLogin
    case macLogin
    case projectsDir
    case timeZone
    case modules
    case secretReferences
    case tailscale
    case rex
    case cache
    case remoteBuilders
}

/// One default value with the time it was last changed.
public struct AccountDefaultsEntry: Codable, Equatable, Sendable {
    public var value: AccountDefaultValue
    public var updatedAt: Date

    public init(value: AccountDefaultValue, updatedAt: Date) {
        self.value = value
        self.updatedAt = updatedAt
    }
}

/// The account defaults document synced through iCloud when available.
public struct AccountDefaultsDocument: Codable, Equatable, Sendable {
    public static let currentSchemaVersion = 1

    public var schemaVersion: Int
    public var entries: [String: AccountDefaultsEntry]

    public init(
        schemaVersion: Int = AccountDefaultsDocument.currentSchemaVersion,
        entries: [String: AccountDefaultsEntry] = [:]
    ) {
        self.schemaVersion = schemaVersion
        self.entries = entries
    }

    public mutating func set(
        _ value: AccountDefaultValue,
        for field: AccountDefaultField,
        at date: Date
    ) {
        entries[field.rawValue] = AccountDefaultsEntry(value: value, updatedAt: date)
    }

    public func value(for field: AccountDefaultField) -> AccountDefaultValue? {
        entries[field.rawValue]?.value
    }
}

/// Why account defaults sync can or cannot run.
public enum AccountDefaultsSyncAvailability: Equatable, Sendable {
    case available
    case localOnly(reason: String)

    public var isAvailable: Bool {
        self == .available
    }
}

/// A schema problem found before applying defaults.
public enum AccountDefaultsError: LocalizedError, Equatable, Sendable {
    case invalidSchemaVersion(source: String, version: Int)
    case unsupportedSchema(source: String, version: Int, supported: Int)

    public var errorDescription: String? {
        switch self {
        case .invalidSchemaVersion(let source, let version):
            return "The \(source) account defaults have an invalid schema version \(version)."
        case .unsupportedSchema(let source, let version, let supported):
            return "The \(source) account defaults use schema version \(version), newer than supported version \(supported)."
        }
    }
}

/// Result of syncing local and remote account defaults.
public struct AccountDefaultsSyncResult: Equatable, Sendable {
    public let document: AccountDefaultsDocument
    public let conflictCopyKeys: [String]
    public let didSync: Bool

    public init(
        document: AccountDefaultsDocument,
        conflictCopyKeys: [String],
        didSync: Bool
    ) {
        self.document = document
        self.conflictCopyKeys = conflictCopyKeys
        self.didSync = didSync
    }
}

/// Per-key sync rules for account defaults.
///
/// Conflicts resolve per key with last-writer-wins plus a conflict copy so the
/// losing value is never dropped. Schema versions are validated before apply.
/// Without iCloud entitlement the local document is returned unchanged.
public enum AccountDefaultsSync {
    public static let localOnlyReason =
        "iCloud is unavailable for this build, so account defaults stay local."

    public static func availability(
        iCloudEntitled: Bool
    ) -> AccountDefaultsSyncAvailability {
        iCloudEntitled ? .available : .localOnly(reason: localOnlyReason)
    }

    public static func validate(
        _ document: AccountDefaultsDocument,
        source: String
    ) throws {
        guard document.schemaVersion >= 1 else {
            throw AccountDefaultsError.invalidSchemaVersion(
                source: source,
                version: document.schemaVersion
            )
        }
        guard document.schemaVersion <= AccountDefaultsDocument.currentSchemaVersion else {
            throw AccountDefaultsError.unsupportedSchema(
                source: source,
                version: document.schemaVersion,
                supported: AccountDefaultsDocument.currentSchemaVersion
            )
        }
    }

    public static func reconcile(
        local: AccountDefaultsDocument,
        remote: AccountDefaultsDocument,
        iCloudEntitled: Bool
    ) throws -> AccountDefaultsSyncResult {
        guard iCloudEntitled else {
            try validate(local, source: "local")
            return AccountDefaultsSyncResult(
                document: local,
                conflictCopyKeys: [],
                didSync: false
            )
        }
        return try merge(local: local, remote: remote)
    }

    public static func merge(
        local: AccountDefaultsDocument,
        remote: AccountDefaultsDocument
    ) throws -> AccountDefaultsSyncResult {
        try validate(local, source: "local")
        try validate(remote, source: "remote")

        var merged = local
        merged.schemaVersion = max(local.schemaVersion, remote.schemaVersion)
        var conflictCopyKeys: [String] = []

        let localKeys = Set(local.entries.keys)
        let remoteKeys = Set(remote.entries.keys)

        // Insert remote-only keys first so conflict copy names see every
        // existing key before they allocate a suffix.
        for key in remoteKeys.subtracting(localKeys) {
            merged.entries[key] = remote.entries[key]
        }

        for key in localKeys.intersection(remoteKeys).sorted() {
            guard let localEntry = local.entries[key],
                  let remoteEntry = remote.entries[key]
            else {
                continue
            }
            if localEntry.value == remoteEntry.value {
                merged.entries[key] = remoteEntry.updatedAt > localEntry.updatedAt
                    ? remoteEntry
                    : localEntry
            } else if remoteEntry.updatedAt >= localEntry.updatedAt {
                merged.entries[key] = remoteEntry
                let copyKey = uniqueConflictKey(for: key, in: merged.entries)
                merged.entries[copyKey] = localEntry
                conflictCopyKeys.append(copyKey)
            } else {
                merged.entries[key] = localEntry
                let copyKey = uniqueConflictKey(for: key, in: merged.entries)
                merged.entries[copyKey] = remoteEntry
                conflictCopyKeys.append(copyKey)
            }
        }

        return AccountDefaultsSyncResult(
            document: merged,
            conflictCopyKeys: conflictCopyKeys,
            didSync: true
        )
    }

    private static func uniqueConflictKey(
        for key: String,
        in entries: [String: AccountDefaultsEntry]
    ) -> String {
        let base = "\(key) (conflicted copy)"
        guard entries[base] == nil else {
            var copy = 2
            while entries["\(key) (conflicted copy \(copy))"] != nil {
                copy += 1
            }
            return "\(key) (conflicted copy \(copy))"
        }
        return base
    }
}
