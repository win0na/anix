import CryptoKit
import Foundation

/// Public material handed to another host for enrollment.
///
/// The bundle carries no private keys or secrets. The installer proves
/// possession of the one-time join token by returning a receipt with its
/// bound digest.
public struct EnrollmentBundle: Equatable, Codable, Sendable {
    public let hostName: String
    public let configRepositoryURL: String
    public let configRepositoryRef: String
    public let sshPublicKey: String
    public let agePublicKey: String
    public let joinToken: String

    public init(
        hostName: String,
        configRepositoryURL: String,
        configRepositoryRef: String,
        sshPublicKey: String,
        agePublicKey: String,
        joinToken: String
    ) {
        self.hostName = hostName
        self.configRepositoryURL = configRepositoryURL
        self.configRepositoryRef = configRepositoryRef
        self.sshPublicKey = sshPublicKey
        self.agePublicKey = agePublicKey
        self.joinToken = joinToken
    }
}

/// A receipt returned by the host installer after consuming a join token.
public struct EnrollmentReceipt: Equatable, Codable, Sendable {
    public let hostName: String
    public let tokenHash: String

    public init(hostName: String, tokenHash: String) {
        self.hostName = hostName
        self.tokenHash = tokenHash
    }
}

/// Why a bundle could not be issued.
public enum EnrollmentBundleError: LocalizedError, Equatable, Sendable {
    case invalidHostName(String)
    case invalidRepositoryURL
    case invalidRepositoryRef
    case invalidSSHPublicKey
    case invalidAgePublicKey
    case invalidJoinToken
    case invalidSessionID

    public var errorDescription: String? {
        switch self {
        case .invalidHostName(let reason):
            return reason
        case .invalidRepositoryURL:
            return "The active config repository URL is missing."
        case .invalidRepositoryRef:
            return "The active config repository ref is missing."
        case .invalidSSHPublicKey:
            return "Enter an OpenSSH public key, never a private key."
        case .invalidAgePublicKey:
            return "Enter an age public key."
        case .invalidJoinToken:
            return "The join token must be a URL-safe secret."
        case .invalidSessionID:
            return "The enrollment session identifier is missing."
        }
    }
}

/// The result of checking an installer receipt against a pending token.
public enum EnrollmentReceiptDecision: Equatable, Sendable {
    case accepted
    case expired
    case replayed
    case hostMismatch
    case tokenMismatch
}

/// One pending enrollment. Only public keys and the token digest are kept.
public struct EnrollmentSession: Equatable, Sendable {
    public let hostName: String
    public let configRepositoryURL: String
    public let configRepositoryRef: String
    public let sshPublicKey: String
    public let agePublicKey: String
    public let sessionID: String
    public let tokenHash: String
    public let issuedAt: Date
    public let expiresAt: Date
    public private(set) var isConsumed = false

    public func hasExpired(at date: Date) -> Bool {
        date >= expiresAt
    }

    mutating func markConsumed() {
        isConsumed = true
    }
}

/// Join token generation and binding digests.
public enum EnrollmentToken {
    /// URL-safe random bytes with no padding, suitable for a link or QR code.
    public static func generate(byteCount: Int = 32) -> String {
        var generator = SystemRandomNumberGenerator()
        let bytes = (0..<max(1, byteCount)).map { _ in
            UInt8.random(in: 0...255, using: &generator)
        }
        return Data(bytes)
            .base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    /// A digest bound to the host name and both public keys. The host
    /// installer can recompute it from the bundle without any app state.
    public static func digest(
        token: String,
        hostName: String,
        sshPublicKey: String,
        agePublicKey: String
    ) -> String {
        let payload = [
            hostName,
            sshPublicKey,
            agePublicKey,
            token,
        ].map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.joined(separator: "\n")
        return SHA256.hash(data: Data(payload.utf8))
            .map { String(format: "%02x", $0) }
            .joined()
    }
}

/// Pending enrollment sessions for single-use join tokens.
public struct EnrollmentLedger: Equatable, Sendable {
    public static let tokenLifetime: TimeInterval = 15 * 60

    public private(set) var sessions: [EnrollmentSession] = []

    public init() {}

    public mutating func beginSession(
        hostName: String,
        configRepositoryURL: String,
        configRepositoryRef: String,
        sshPublicKey: String,
        agePublicKey: String,
        issuedAt: Date,
        token: String? = nil,
        sessionID: String = UUID().uuidString,
        lifetime: TimeInterval = EnrollmentLedger.tokenLifetime
    ) throws -> EnrollmentBundle {
        let normalizedHost = hostName.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            try HostName.validate(normalizedHost)
        } catch let error as HostNameError {
            throw EnrollmentBundleError.invalidHostName(
                error.errorDescription ?? "Enter a valid host name."
            )
        } catch {
            throw EnrollmentBundleError.invalidHostName("Enter a valid host name.")
        }

        let repositoryURL = configRepositoryURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !repositoryURL.isEmpty, !repositoryURL.contains(where: \.isNewline) else {
            throw EnrollmentBundleError.invalidRepositoryURL
        }

        let repositoryRef = configRepositoryRef.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !repositoryRef.isEmpty, !repositoryRef.contains(where: \.isWhitespace) else {
            throw EnrollmentBundleError.invalidRepositoryRef
        }

        let sshKey = sshPublicKey.trimmingCharacters(in: .whitespacesAndNewlines)
        guard Self.isValidOpenSSHPublicKey(sshKey) else {
            throw EnrollmentBundleError.invalidSSHPublicKey
        }

        let ageKey = agePublicKey.trimmingCharacters(in: .whitespacesAndNewlines)
        guard AgeRecipientKey.isValid(ageKey) else {
            throw EnrollmentBundleError.invalidAgePublicKey
        }

        let normalizedSessionID = sessionID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !normalizedSessionID.isEmpty, !normalizedSessionID.contains(where: \.isWhitespace) else {
            throw EnrollmentBundleError.invalidSessionID
        }

        let joinToken = token ?? EnrollmentToken.generate()
        guard Self.isURLSafeToken(joinToken) else {
            throw EnrollmentBundleError.invalidJoinToken
        }

        let tokenHash = EnrollmentToken.digest(
            token: joinToken,
            hostName: normalizedHost,
            sshPublicKey: sshKey,
            agePublicKey: ageKey
        )
        let session = EnrollmentSession(
            hostName: normalizedHost,
            configRepositoryURL: repositoryURL,
            configRepositoryRef: repositoryRef,
            sshPublicKey: sshKey,
            agePublicKey: ageKey,
            sessionID: normalizedSessionID,
            tokenHash: tokenHash,
            issuedAt: issuedAt,
            expiresAt: issuedAt.addingTimeInterval(lifetime)
        )
        sessions.append(session)

        return EnrollmentBundle(
            hostName: normalizedHost,
            configRepositoryURL: repositoryURL,
            configRepositoryRef: repositoryRef,
            sshPublicKey: sshKey,
            agePublicKey: ageKey,
            joinToken: joinToken
        )
    }

    /// Checks a receipt and consumes its token once. Rejected receipts leave
    /// the pending session unconsumed so a corrected receipt can still win.
    public mutating func consume(
        _ receipt: EnrollmentReceipt,
        at now: Date
    ) -> EnrollmentReceiptDecision {
        let hostName = receipt.hostName.trimmingCharacters(in: .whitespacesAndNewlines)
        let hostSessions = sessions.indices.filter { sessions[$0].hostName == hostName }
        guard !hostSessions.isEmpty else {
            return .hostMismatch
        }
        guard let index = hostSessions.first(where: {
            sessions[$0].tokenHash == receipt.tokenHash
        }) else {
            return .tokenMismatch
        }
        if sessions[index].isConsumed {
            return .replayed
        }
        if sessions[index].hasExpired(at: now) {
            return .expired
        }
        sessions[index].markConsumed()
        return .accepted
    }

    private static func isValidOpenSSHPublicKey(_ key: String) -> Bool {
        guard !key.isEmpty, !key.contains("PRIVATE KEY") else { return false }
        let prefixes = ["ssh-", "ecdsa-", "sk-ssh-", "sk-ecdsa-"]
        guard prefixes.contains(where: { key.hasPrefix($0) }) else { return false }
        let fields = key.split(whereSeparator: \.isWhitespace)
        return fields.count >= 2 && !fields[1].isEmpty
    }

    private static func isURLSafeToken(_ token: String) -> Bool {
        guard !token.isEmpty else { return false }
        for scalar in token.unicodeScalars {
            let value = scalar.value
            let isLetter = (65...90).contains(value) || (97...122).contains(value)
            let isDigit = (48...57).contains(value)
            let isSymbol = value == 45 || value == 95
            guard isLetter || isDigit || isSymbol else { return false }
        }
        return true
    }
}
