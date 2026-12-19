import Foundation

/// One host receiving a fresh per-host SOPS file during migration.
public struct SecretMigrationHost: Equatable, Sendable {
    public let hostName: String
    public let recipientPublicKey: String

    public init(hostName: String, recipientPublicKey: String) {
        self.hostName = hostName
        self.recipientPublicKey = recipientPublicKey
    }
}

/// A request to move legacy shared secrets into fresh per-host files.
public struct SecretMigrationRequest: Equatable, Sendable {
    public let legacySharedRecipient: String
    public let hosts: [SecretMigrationHost]
    public let legacySecrets: [String]
    public let usage: [String: [String]]

    public init(
        legacySharedRecipient: String,
        hosts: [SecretMigrationHost],
        legacySecrets: [String],
        usage: [String: [String]]
    ) {
        self.legacySharedRecipient = legacySharedRecipient
        self.hosts = hosts
        self.legacySecrets = legacySecrets
        self.usage = usage
    }
}

/// One fresh per-host SOPS file the migration writes.
public struct SecretMigrationFile: Equatable, Sendable {
    public let hostName: String
    public let repositoryPath: String
    public let recipientPublicKey: String
    public let secretNames: [String]

    public init(
        hostName: String,
        repositoryPath: String,
        recipientPublicKey: String,
        secretNames: [String]
    ) {
        self.hostName = hostName
        self.repositoryPath = repositoryPath
        self.recipientPublicKey = recipientPublicKey
        self.secretNames = secretNames
    }
}

/// A complete migration plan. It never copies legacy ciphertext; each file
/// is encrypted only to its host's fresh recipient.
public struct SecretMigrationPlan: Equatable, Sendable {
    public let legacySharedRecipient: String
    public let files: [SecretMigrationFile]
    public let migratedSecrets: [String]
    public let removesLegacySharedRecipient: Bool

    public init(
        legacySharedRecipient: String,
        files: [SecretMigrationFile],
        migratedSecrets: [String],
        removesLegacySharedRecipient: Bool
    ) {
        self.legacySharedRecipient = legacySharedRecipient
        self.files = files
        self.migratedSecrets = migratedSecrets
        self.removesLegacySharedRecipient = removesLegacySharedRecipient
    }
}

public enum SecretMigrationError: LocalizedError, Equatable, Sendable {
    case noHosts
    case invalidLegacyRecipient
    case invalidHostName(String)
    case duplicateHost(String)
    case invalidRecipient(hostName: String)
    case duplicateRecipient(hostName: String)
    case reusedLegacyRecipient(hostName: String)
    case invalidSecretName(String)
    case unknownHostForSecret(secret: String, hostName: String)
    case unmigratedSecrets([String])

    public var errorDescription: String? {
        switch self {
        case .noHosts:
            return "A secret migration needs at least one target host."
        case .invalidLegacyRecipient:
            return "The legacy shared recipient is not a valid age public key."
        case .invalidHostName(let hostName):
            return "The host name \"\(hostName)\" is invalid for secret migration."
        case .duplicateHost(let hostName):
            return "The host \"\(hostName)\" appears more than once."
        case .invalidRecipient(let hostName):
            return "The recipient for \(hostName) is not a valid age public key."
        case .duplicateRecipient(let hostName):
            return "The recipient for \(hostName) is already used by another host."
        case .reusedLegacyRecipient(let hostName):
            return "The recipient for \(hostName) must be fresh, not the legacy shared recipient."
        case .invalidSecretName(let secret):
            return "The secret name \"\(secret)\" is invalid."
        case .unknownHostForSecret(let secret, let hostName):
            return "The secret \(secret) names unknown host \(hostName)."
        case .unmigratedSecrets(let secrets):
            return "These secrets have no target host: \(secrets.joined(separator: ", "))."
        }
    }
}

/// Plans legacy shared-secret migration into per-host SOPS files.
public enum SecretMigrationPlanner {
    public static func plan(_ request: SecretMigrationRequest) throws -> SecretMigrationPlan {
        guard !request.hosts.isEmpty else {
            throw SecretMigrationError.noHosts
        }

        let legacyRecipient = AgeRecipientKey.normalize(request.legacySharedRecipient)
        guard AgeRecipientKey.isValid(legacyRecipient) else {
            throw SecretMigrationError.invalidLegacyRecipient
        }

        var hostsByName: [String: SecretMigrationHost] = [:]
        var recipientOwners: [String: String] = [:]
        var hosts: [SecretMigrationHost] = []
        for rawHost in request.hosts {
            let hostName = rawHost.hostName
                .trimmingCharacters(in: .whitespacesAndNewlines)
                .lowercased()
            do {
                _ = try HostName.validate(hostName)
            } catch {
                throw SecretMigrationError.invalidHostName(rawHost.hostName)
            }
            guard hostsByName[hostName] == nil else {
                throw SecretMigrationError.duplicateHost(hostName)
            }

            let recipient = AgeRecipientKey.normalize(rawHost.recipientPublicKey)
            guard AgeRecipientKey.isValid(recipient) else {
                throw SecretMigrationError.invalidRecipient(hostName: hostName)
            }
            guard recipient != legacyRecipient else {
                throw SecretMigrationError.reusedLegacyRecipient(hostName: hostName)
            }
            guard recipientOwners[recipient] == nil else {
                throw SecretMigrationError.duplicateRecipient(hostName: hostName)
            }
            recipientOwners[recipient] = hostName

            let normalized = SecretMigrationHost(
                hostName: hostName,
                recipientPublicKey: recipient
            )
            hosts.append(normalized)
            hostsByName[hostName] = normalized
        }

        let secrets = try normalizedSecretNames(request.legacySecrets)
        var secretsByHost: [String: Set<String>] = [:]
        for host in hosts {
            secretsByHost[host.hostName] = []
        }

        for secret in secrets {
            let targetNames = request.usage[secret] ?? []
            guard !targetNames.isEmpty else {
                throw SecretMigrationError.unmigratedSecrets([secret])
            }
            for rawTarget in targetNames {
                let target = rawTarget
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                    .lowercased()
                guard hostsByName[target] != nil else {
                    throw SecretMigrationError.unknownHostForSecret(
                        secret: secret,
                        hostName: rawTarget
                    )
                }
                secretsByHost[target, default: []].insert(secret)
            }
        }

        let files = hosts
            .sorted { $0.hostName < $1.hostName }
            .map { host in
                SecretMigrationFile(
                    hostName: host.hostName,
                    repositoryPath: "secrets/\(host.hostName).yaml",
                    recipientPublicKey: host.recipientPublicKey,
                    secretNames: secretsByHost[host.hostName, default: []].sorted()
                )
            }

        return SecretMigrationPlan(
            legacySharedRecipient: legacyRecipient,
            files: files,
            migratedSecrets: secrets,
            removesLegacySharedRecipient: true
        )
    }

    private static func normalizedSecretNames(_ names: [String]) throws -> [String] {
        var seen: Set<String> = []
        var secrets: [String] = []
        for raw in names {
            let name = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !name.isEmpty,
                  !name.contains(where: { $0.isWhitespace || $0 == "/" || $0 == "\\" })
            else {
                throw SecretMigrationError.invalidSecretName(raw)
            }
            if seen.insert(name).inserted {
                secrets.append(name)
            }
        }
        return secrets.sorted()
    }
}

/// What the backend wrote and verified while applying a migration plan.
public struct SecretMigrationReceipt: Equatable, Sendable {
    public let plan: SecretMigrationPlan
    public let writtenFiles: [String]
    public let verifiedHosts: [String]

    public init(
        plan: SecretMigrationPlan,
        writtenFiles: [String],
        verifiedHosts: [String]
    ) {
        self.plan = plan
        self.writtenFiles = writtenFiles
        self.verifiedHosts = verifiedHosts
    }
}
