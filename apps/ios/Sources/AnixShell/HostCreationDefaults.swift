import Foundation

/// Why account defaults could not seed a new host entry.
public enum HostCreationDefaultsError: LocalizedError, Equatable, Sendable {
    case wrongValueType(field: AccountDefaultField, expected: String)
    case invalidValue(field: AccountDefaultField)
    case invalidHostName(HostNameError)
    case duplicateHostName(String)

    public var errorDescription: String? {
        switch self {
        case .wrongValueType(let field, let expected):
            "The \(field.rawValue) account default must be \(expected)."
        case .invalidValue(let field):
            "The \(field.rawValue) account default contains characters that cannot be stored."
        case .invalidHostName(let error):
            error.errorDescription
        case .duplicateHostName(let name):
            "Host \(name) is already in the inventory."
        }
    }
}

/// Local preferences written under `hosts.<name>` in `local/preferences.toml`
/// when a host entry is created. These values never rewrite existing hosts.
public struct HostPreferencesOverride: Equatable, Sendable {
    public var login: String?
    public var projectsDir: String?
    public var timeZone: String?
    public var remoteMac: String?
    public var tailscale: Bool?
    public var rex: Bool?
    public var cache: Bool?
    public var remoteBuilders: [String]

    public init(
        login: String? = nil,
        projectsDir: String? = nil,
        timeZone: String? = nil,
        remoteMac: String? = nil,
        tailscale: Bool? = nil,
        rex: Bool? = nil,
        cache: Bool? = nil,
        remoteBuilders: [String] = []
    ) {
        self.login = login
        self.projectsDir = projectsDir
        self.timeZone = timeZone
        self.remoteMac = remoteMac
        self.tailscale = tailscale
        self.rex = rex
        self.cache = cache
        self.remoteBuilders = remoteBuilders
    }
}

/// Validated account defaults used only when a new host or device entry is
/// created. Defaults carry inventory paths, never secret material.
public struct HostCreationDefaults: Equatable, Sendable {
    public let linuxLogin: String?
    public let macLogin: String?
    public let projectsDir: String?
    public let timeZone: String?
    public let modules: [String]
    public let secretReferences: [String: String]
    public let tailscale: Bool?
    public let rex: Bool?
    public let cache: Bool?
    public let remoteBuilders: [String]

    public init(
        linuxLogin: String? = nil,
        macLogin: String? = nil,
        projectsDir: String? = nil,
        timeZone: String? = nil,
        modules: [String] = [],
        secretReferences: [String: String] = [:],
        tailscale: Bool? = nil,
        rex: Bool? = nil,
        cache: Bool? = nil,
        remoteBuilders: [String] = []
    ) {
        self.linuxLogin = linuxLogin
        self.macLogin = macLogin
        self.projectsDir = projectsDir
        self.timeZone = timeZone
        self.modules = modules
        self.secretReferences = secretReferences
        self.tailscale = tailscale
        self.rex = rex
        self.cache = cache
        self.remoteBuilders = remoteBuilders
    }

    /// Extracts and validates the typed defaults from an account defaults
    /// document. Missing entries keep the field unset.
    public init(accountDefaults document: AccountDefaultsDocument) throws {
        func text(_ field: AccountDefaultField) throws -> String? {
            guard let entry = document.entries[field.rawValue] else { return nil }
            guard case .string(let raw) = entry.value else {
                throw HostCreationDefaultsError.wrongValueType(field: field, expected: "a string")
            }
            return try Self.normalizedText(raw, field: field)
        }

        func flag(_ field: AccountDefaultField) throws -> Bool? {
            guard let entry = document.entries[field.rawValue] else { return nil }
            guard case .bool(let value) = entry.value else {
                throw HostCreationDefaultsError.wrongValueType(field: field, expected: "a boolean")
            }
            return value
        }

        func list(_ field: AccountDefaultField) throws -> [String] {
            guard let entry = document.entries[field.rawValue] else { return [] }
            guard case .strings(let raw) = entry.value else {
                throw HostCreationDefaultsError.wrongValueType(field: field, expected: "a string list")
            }
            var result: [String] = []
            for value in raw {
                guard let trimmed = try Self.normalizedText(value, field: field) else { continue }
                if !result.contains(trimmed) {
                    result.append(trimmed)
                }
            }
            return result
        }

        func map(_ field: AccountDefaultField) throws -> [String: String] {
            guard let entry = document.entries[field.rawValue] else { return [:] }
            guard case .stringMap(let raw) = entry.value else {
                throw HostCreationDefaultsError.wrongValueType(field: field, expected: "a string map")
            }
            var result: [String: String] = [:]
            for (key, value) in raw {
                let trimmedKey = key.trimmingCharacters(in: .whitespacesAndNewlines)
                let trimmedValue = value.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !trimmedKey.isEmpty, !trimmedValue.isEmpty else { continue }
                guard Self.isStorableText(trimmedKey), Self.isStorableText(trimmedValue) else {
                    throw HostCreationDefaultsError.invalidValue(field: field)
                }
                result[trimmedKey] = trimmedValue
            }
            return result
        }

        let linuxLogin = try text(.linuxLogin)
        let macLogin = try text(.macLogin)
        let projectsDir = try text(.projectsDir)
        let timeZone = try text(.timeZone)
        if let projectsDir, projectsDir.contains(where: \.isWhitespace) {
            throw HostCreationDefaultsError.invalidValue(field: .projectsDir)
        }
        if let timeZone, timeZone.contains(where: \.isWhitespace) {
            throw HostCreationDefaultsError.invalidValue(field: .timeZone)
        }
        if let linuxLogin, linuxLogin.contains(where: \.isWhitespace) {
            throw HostCreationDefaultsError.invalidValue(field: .linuxLogin)
        }
        if let macLogin, macLogin.contains(where: \.isWhitespace) {
            throw HostCreationDefaultsError.invalidValue(field: .macLogin)
        }

        self.init(
            linuxLogin: linuxLogin,
            macLogin: macLogin,
            projectsDir: projectsDir,
            timeZone: timeZone,
            modules: try list(.modules),
            secretReferences: try map(.secretReferences),
            tailscale: try flag(.tailscale),
            rex: try flag(.rex),
            cache: try flag(.cache),
            remoteBuilders: try list(.remoteBuilders)
        )
    }

    /// The login default matching the host kind, mirroring Rust preferences.
    public func login(for kind: HostKind) -> String? {
        switch kind {
        case .darwin:
            macLogin
        case .nixos, .nixosWSL, .ios:
            linuxLogin
        case .windows:
            nil
        }
    }

    private static func normalizedText(
        _ raw: String,
        field: AccountDefaultField
    ) throws -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        guard isStorableText(trimmed) else {
            throw HostCreationDefaultsError.invalidValue(field: field)
        }
        return trimmed
    }

    private static func isStorableText(_ value: String) -> Bool {
        !value.contains(where: { $0 == "\n" || $0 == "\r" || $0 == "\0" })
    }
}

/// Initial values for one new host entry before the user reviews it.
public struct HostCreationSeed: Equatable, Sendable {
    public let hostName: String
    public let kind: HostKind
    public let modules: [String]
    public let secretReferences: [String: String]
    public let preferences: HostPreferencesOverride

    public init(
        hostName: String,
        kind: HostKind,
        modules: [String],
        secretReferences: [String: String],
        preferences: HostPreferencesOverride
    ) {
        self.hostName = hostName
        self.kind = kind
        self.modules = modules
        self.secretReferences = secretReferences
        self.preferences = preferences
    }
}

/// Applies account defaults only when creating a new host entry.
public enum HostCreationSeeder {
    public static func seed(
        defaults: HostCreationDefaults,
        hostName: String,
        kind: HostKind,
        existingHostNames: [String] = []
    ) throws -> HostCreationSeed {
        let trimmedName = hostName.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            try HostName.validate(trimmedName)
        } catch let error as HostNameError {
            throw HostCreationDefaultsError.invalidHostName(error)
        } catch {
            throw HostCreationDefaultsError.invalidHostName(.invalidFormat)
        }

        let existing = Set(
            existingHostNames.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        )
        if existing.contains(trimmedName) {
            throw HostCreationDefaultsError.duplicateHostName(trimmedName)
        }

        let preferences = HostPreferencesOverride(
            login: defaults.login(for: kind),
            projectsDir: defaults.projectsDir,
            timeZone: defaults.timeZone,
            remoteMac: nil,
            tailscale: defaults.tailscale,
            rex: defaults.rex,
            cache: defaults.cache,
            remoteBuilders: defaults.remoteBuilders
        )

        return HostCreationSeed(
            hostName: trimmedName,
            kind: kind,
            modules: defaults.modules,
            secretReferences: defaults.secretReferences,
            preferences: preferences
        )
    }
}
