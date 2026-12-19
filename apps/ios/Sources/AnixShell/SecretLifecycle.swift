import Foundation

/// What happened to one host's SOPS recipient.
public enum SecretRecipientChange: Equatable, Sendable {
    case enrolled(hostName: String, publicKey: String)
    case rotated(hostName: String, previousPublicKey: String, publicKey: String)
    case revoked(hostName: String, publicKey: String)
}

/// A recipient change together with the roster and files it touches.
///
/// `repositoryPaths` are files to create or rewrite for enrollment and
/// rotation, and files to remove for revocation.
public struct SecretLifecyclePlan: Equatable, Sendable {
    public let change: SecretRecipientChange
    public let roster: SopsRecipientRoster
    public let repositoryPaths: [String]

    public init(
        change: SecretRecipientChange,
        roster: SopsRecipientRoster,
        repositoryPaths: [String]
    ) {
        self.change = change
        self.roster = roster
        self.repositoryPaths = repositoryPaths
    }
}

/// Errors from planning a recipient lifecycle change.
public enum SecretLifecycleError: LocalizedError, Equatable, Sendable {
    case recipient(SopsRecipientError)
    case invalidRepositoryPath(String)
    case duplicateRepositoryPath(String)

    public var errorDescription: String? {
        switch self {
        case .recipient(let error):
            error.errorDescription
        case .invalidRepositoryPath(let path):
            "The secret repository path \"\(path)\" is not a host file under secrets/."
        case .duplicateRepositoryPath(let path):
            "The secret repository path \"\(path)\" is listed more than once."
        }
    }
}

/// Result of applying a recipient change to the secret repository.
public struct SecretLifecycleReceipt: Equatable, Sendable {
    public let plan: SecretLifecyclePlan
    public let rewrittenFiles: [String]

    public init(plan: SecretLifecyclePlan, rewrittenFiles: [String]) {
        self.plan = plan
        self.rewrittenFiles = rewrittenFiles
    }
}

/// Plans recipient enrollment, rotation, and revocation with the file paths
/// that must be created, rewrapped, or removed.
public enum SecretLifecyclePlanner {
    public static func defaultRepositoryPath(forHost hostName: String) -> String {
        "secrets/\(normalizedHost(hostName)).yaml"
    }

    public static func planEnrollment(
        roster: SopsRecipientRoster,
        hostName: String,
        publicKey: String,
        repositoryPaths: [String] = []
    ) throws -> SecretLifecyclePlan {
        var next = roster
        let recipient: SopsRecipient
        do {
            recipient = try next.add(hostName: hostName, publicKey: publicKey)
        } catch let error as SopsRecipientError {
            throw SecretLifecycleError.recipient(error)
        } catch {
            throw SecretLifecycleError.recipient(.invalidPublicKey)
        }
        let paths = try validatedPaths(repositoryPaths, hostName: recipient.hostName)
        return SecretLifecyclePlan(
            change: .enrolled(hostName: recipient.hostName, publicKey: recipient.publicKey),
            roster: next,
            repositoryPaths: paths
        )
    }

    public static func planRotation(
        roster: SopsRecipientRoster,
        hostName: String,
        newPublicKey: String,
        repositoryPaths: [String] = []
    ) throws -> SecretLifecyclePlan {
        guard let previous = roster.recipient(forHost: hostName) else {
            throw SecretLifecycleError.recipient(
                .hostNotEnrolled(hostName: normalizedHost(hostName))
            )
        }
        var next = roster
        let recipient: SopsRecipient
        do {
            recipient = try next.rotate(hostName: hostName, publicKey: newPublicKey)
        } catch let error as SopsRecipientError {
            throw SecretLifecycleError.recipient(error)
        } catch {
            throw SecretLifecycleError.recipient(.invalidPublicKey)
        }
        let paths = try validatedPaths(repositoryPaths, hostName: recipient.hostName)
        return SecretLifecyclePlan(
            change: .rotated(
                hostName: recipient.hostName,
                previousPublicKey: previous.publicKey,
                publicKey: recipient.publicKey
            ),
            roster: next,
            repositoryPaths: paths
        )
    }

    public static func planRevocation(
        roster: SopsRecipientRoster,
        hostName: String,
        repositoryPaths: [String] = []
    ) throws -> SecretLifecyclePlan {
        var next = roster
        let removed: SopsRecipient
        do {
            removed = try next.remove(hostName: hostName)
        } catch let error as SopsRecipientError {
            throw SecretLifecycleError.recipient(error)
        } catch {
            throw SecretLifecycleError.recipient(.emptyHostName)
        }
        let paths = try validatedPaths(repositoryPaths, hostName: removed.hostName)
        return SecretLifecyclePlan(
            change: .revoked(hostName: removed.hostName, publicKey: removed.publicKey),
            roster: next,
            repositoryPaths: paths
        )
    }

    private static func normalizedHost(_ hostName: String) -> String {
        hostName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }

    private static func validatedPaths(
        _ paths: [String],
        hostName: String
    ) throws -> [String] {
        let candidates = paths.isEmpty
            ? [defaultRepositoryPath(forHost: hostName)]
            : paths
        var result: [String] = []
        for raw in candidates {
            let path = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard isValidPath(path) else {
                throw SecretLifecycleError.invalidRepositoryPath(raw)
            }
            guard !result.contains(path) else {
                throw SecretLifecycleError.duplicateRepositoryPath(path)
            }
            result.append(path)
        }
        return result.sorted()
    }

    private static func isValidPath(_ path: String) -> Bool {
        guard !path.isEmpty,
              !path.contains(where: { $0.isWhitespace || $0 == "\\" || $0 == "\0" })
        else {
            return false
        }
        let parts = path.split(separator: "/", omittingEmptySubsequences: false)
        guard parts.count == 2,
              parts[0] == "secrets",
              parts[1].hasSuffix(".yaml"),
              parts[1].count > ".yaml".count,
              parts[1] != "..",
              parts[1] != "."
        else {
            return false
        }
        return true
    }
}
