import Foundation

/// An age recipient enrolled for decrypting one host's SOPS secrets.
public struct SopsRecipient: Identifiable, Equatable, Hashable, Sendable {
    public let hostName: String
    public let publicKey: String

    public var id: String { publicKey }

    public init(hostName: String, publicKey: String) {
        self.hostName = hostName
        self.publicKey = publicKey
    }
}

/// Age public key syntax checks before a recipient reaches `.sops.yaml`.
public enum AgeRecipientKey {
    public static func normalize(_ key: String) -> String {
        key.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// An age X25519 recipient is `age1` plus 58 bech32 characters.
    public static func isValid(_ key: String) -> Bool {
        let key = normalize(key)
        guard key.count == 62, key.hasPrefix("age1") else { return false }
        let data = key.dropFirst(4)
        return data.allSatisfy { bech32.contains($0) }
    }

    private static let bech32 = Set("qpzry9x8gf2tvdw0s3jn54khce6mua7l")
}

/// Errors from recipient roster changes.
public enum SopsRecipientError: Error, Equatable, LocalizedError, Sendable {
    case emptyHostName
    case invalidPublicKey
    case hostAlreadyEnrolled(hostName: String)
    case duplicatePublicKey(hostName: String)
    case hostNotEnrolled(hostName: String)
    case cannotRemoveLastRecipient

    public var errorDescription: String? {
        switch self {
        case .emptyHostName:
            "Enter a host name."
        case .invalidPublicKey:
            "Enter an age public key starting with age1."
        case .hostAlreadyEnrolled(let hostName):
            "\(hostName) already has a recipient. Rotate its key instead."
        case .duplicatePublicKey(let hostName):
            "That public key is already enrolled for \(hostName)."
        case .hostNotEnrolled(let hostName):
            "\(hostName) has no recipient to update or remove."
        case .cannotRemoveLastRecipient:
            "Keep at least one recipient so the repository stays decryptable."
        }
    }
}

/// One age public key per host with add, rotate, and remove rules.
public struct SopsRecipientRoster: Equatable, Sendable {
    public private(set) var recipients: [SopsRecipient]

    public init(recipients: [SopsRecipient] = []) {
        self.recipients = recipients
    }

    public func recipient(forHost hostName: String) -> SopsRecipient? {
        let key = Self.hostKey(hostName)
        return recipients.first { Self.hostKey($0.hostName) == key }
    }

    @discardableResult
    public mutating func add(hostName: String, publicKey: String) throws -> SopsRecipient {
        let host = try Self.validatedHostName(hostName)
        let key = try Self.validatedPublicKey(publicKey)
        if let existing = recipient(forHost: host) {
            throw SopsRecipientError.hostAlreadyEnrolled(hostName: existing.hostName)
        }
        if let owner = recipients.first(where: { $0.publicKey == key }) {
            throw SopsRecipientError.duplicatePublicKey(hostName: owner.hostName)
        }
        let recipient = SopsRecipient(hostName: host, publicKey: key)
        recipients.append(recipient)
        return recipient
    }

    @discardableResult
    public mutating func rotate(hostName: String, publicKey: String) throws -> SopsRecipient {
        let host = try Self.validatedHostName(hostName)
        let key = try Self.validatedPublicKey(publicKey)
        guard let index = recipients.firstIndex(where: {
            Self.hostKey($0.hostName) == Self.hostKey(host)
        }) else {
            throw SopsRecipientError.hostNotEnrolled(hostName: host)
        }
        if let owner = recipients.first(where: {
            $0.publicKey == key && Self.hostKey($0.hostName) != Self.hostKey(host)
        }) {
            throw SopsRecipientError.duplicatePublicKey(hostName: owner.hostName)
        }
        let recipient = SopsRecipient(hostName: host, publicKey: key)
        recipients[index] = recipient
        return recipient
    }

    @discardableResult
    public mutating func remove(hostName: String) throws -> SopsRecipient {
        let host = try Self.validatedHostName(hostName)
        guard let index = recipients.firstIndex(where: {
            Self.hostKey($0.hostName) == Self.hostKey(host)
        }) else {
            throw SopsRecipientError.hostNotEnrolled(hostName: host)
        }
        guard recipients.count > 1 else {
            throw SopsRecipientError.cannotRemoveLastRecipient
        }
        return recipients.remove(at: index)
    }

    private static func validatedHostName(_ hostName: String) throws -> String {
        let host = hostName
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        guard !host.isEmpty else { throw SopsRecipientError.emptyHostName }
        return host
    }

    private static func validatedPublicKey(_ publicKey: String) throws -> String {
        let key = AgeRecipientKey.normalize(publicKey)
        guard AgeRecipientKey.isValid(key) else {
            throw SopsRecipientError.invalidPublicKey
        }
        return key
    }

    private static func hostKey(_ hostName: String) -> String {
        hostName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }
}
