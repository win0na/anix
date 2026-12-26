import CryptoKit
import Foundation

/// Sensitive native operations that require broker approval.
public enum BrokerAction: String, CaseIterable, Codable, Sendable {
    case ageDecrypt
    case ageRewrap
    case sshSign
    case gitCommitSign
    case deployAuthorize
    case provisioningRun

    public var displayName: String {
        switch self {
        case .ageDecrypt: "Decrypt age secret"
        case .ageRewrap: "Rewrap age secret"
        case .sshSign: "Sign SSH request"
        case .gitCommitSign: "Sign Git commit"
        case .deployAuthorize: "Authorize deploy"
        case .provisioningRun: "Run host provisioning"
        }
    }
}

/// One broker request bound to the operation, host, caller, and arguments.
public struct BrokerAuthorizationRequest: Equatable, Sendable {
    public let id: UUID
    public let action: BrokerAction
    public let hostName: String
    public let callerPeer: String
    public let arguments: [String: String]
    public let reason: String

    public init(
        id: UUID = UUID(),
        action: BrokerAction,
        hostName: String,
        callerPeer: String,
        arguments: [String: String] = [:],
        reason: String
    ) {
        self.id = id
        self.action = action
        self.hostName = hostName
        self.callerPeer = callerPeer
        self.arguments = arguments
        self.reason = reason
    }
}

/// The native user's decision as presented for one request.
public struct BrokerApproval: Equatable, Sendable {
    public let requestID: UUID
    public let approved: Bool
    public let action: BrokerAction
    public let hostName: String
    public let reason: String
    public let approvedAt: Date

    public init(
        requestID: UUID,
        approved: Bool,
        action: BrokerAction,
        hostName: String,
        reason: String,
        approvedAt: Date
    ) {
        self.requestID = requestID
        self.approved = approved
        self.action = action
        self.hostName = hostName
        self.reason = reason
        self.approvedAt = approvedAt
    }
}

/// Why a broker request could not be granted.
public enum BrokerAuthorizationError: LocalizedError, Equatable, Sendable {
    case brokerDisabled
    case invalidRequest(field: String)
    case approvalMismatch
    case denied
    case tokenCollision

    public var errorDescription: String? {
        switch self {
        case .brokerDisabled:
            "The secret broker is unavailable for this runtime."
        case .invalidRequest(let field):
            "The broker request has an invalid \(field)."
        case .approvalMismatch:
            "The approval does not match the broker request."
        case .denied:
            "The user denied the broker request."
        case .tokenCollision:
            "The broker capability token is already in use."
        }
    }
}

/// Result of presenting a capability for a sensitive operation.
public enum BrokerRedemption: Equatable, Sendable {
    case authorized
    case invalid
    case mismatch
    case expired
    case replayed
}

/// Single-use capability bound to one request and its arguments.
///
/// Kept out of `Codable` so it is not persisted into the guest filesystem.
public struct BrokerCapability: Equatable, Sendable {
    public let token: String
    public let requestID: UUID
    public let binding: String
    public let issuedAt: Date
    public let expiresAt: Date
    public fileprivate(set) var consumed: Bool
}

/// Token helpers for broker capabilities.
public enum BrokerToken {
    public static func generate(byteCount: Int = 32) -> String {
        let bytes = (0..<max(16, byteCount)).map { _ in UInt8.random(in: 0...255) }
        return Data(bytes)
            .base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }
}

/// In-memory authorizer and single-use capability ledger for sensitive
/// operations.
public struct SecretBrokerAuthorizer: Equatable, Sendable {
    public static let capabilityLifetime: TimeInterval = 60

    private var capabilities: [String: BrokerCapability]

    public init() {
        self.capabilities = [:]
    }

    public var activeTokenCount: Int {
        capabilities.values.filter { !$0.consumed }.count
    }

    /// Issue an operation-bound capability after native approval.
    ///
    /// Untrusted builds have no broker access.
    public mutating func authorize(
        _ request: BrokerAuthorizationRequest,
        approval: BrokerApproval,
        at date: Date = Date(),
        token: String = BrokerToken.generate(),
        untrustedBuild: Bool = false
    ) throws -> BrokerCapability {
        guard !untrustedBuild else { throw BrokerAuthorizationError.brokerDisabled }

        let host = request.hostName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !host.isEmpty,
              !containsWhitespaceOrControl(host)
        else {
            throw BrokerAuthorizationError.invalidRequest(field: "host name")
        }
        let caller = request.callerPeer.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !caller.isEmpty, !containsWhitespaceOrControl(caller) else {
            throw BrokerAuthorizationError.invalidRequest(field: "caller peer")
        }
        let reason = request.reason.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !reason.isEmpty, !reason.contains("\n"), !reason.contains("\r"), !reason.contains("\0") else {
            throw BrokerAuthorizationError.invalidRequest(field: "reason")
        }
        for (key, value) in request.arguments {
            guard !key.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  !key.contains("\0"),
                  !value.contains("\0")
            else {
                throw BrokerAuthorizationError.invalidRequest(field: "arguments")
            }
        }
        let normalizedToken = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !normalizedToken.isEmpty,
              normalizedToken.allSatisfy({ $0.isASCII && !$0.isWhitespace })
        else {
            throw BrokerAuthorizationError.invalidRequest(field: "capability token")
        }

        let approvalHost = approval.hostName.trimmingCharacters(in: .whitespacesAndNewlines)
        let approvalReason = approval.reason.trimmingCharacters(in: .whitespacesAndNewlines)
        guard approval.requestID == request.id,
              approval.action == request.action,
              approvalHost == host,
              approvalReason == reason
        else {
            throw BrokerAuthorizationError.approvalMismatch
        }
        guard approval.approved else { throw BrokerAuthorizationError.denied }
        guard capabilities[normalizedToken] == nil else {
            throw BrokerAuthorizationError.tokenCollision
        }

        let capability = BrokerCapability(
            token: normalizedToken,
            requestID: request.id,
            binding: Self.binding(for: request),
            issuedAt: date,
            expiresAt: date.addingTimeInterval(Self.capabilityLifetime),
            consumed: false
        )
        capabilities[normalizedToken] = capability
        return capability
    }

    /// Redeem a capability once for the exact request it was issued for.
    public mutating func redeem(
        _ token: String,
        for request: BrokerAuthorizationRequest,
        at date: Date = Date()
    ) -> BrokerRedemption {
        let normalizedToken = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let capability = capabilities[normalizedToken] else {
            return .invalid
        }
        guard capability.requestID == request.id,
              capability.binding == Self.binding(for: request)
        else {
            return .mismatch
        }
        if capability.consumed {
            return .replayed
        }
        if date >= capability.expiresAt {
            return .expired
        }
        capabilities[normalizedToken]?.consumed = true
        return .authorized
    }

    /// Remove a capability before it expires.
    public mutating func revoke(_ token: String) {
        capabilities.removeValue(forKey: token.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    /// Digest binding action, host, caller peer, and sorted arguments.
    public static func binding(for request: BrokerAuthorizationRequest) -> String {
        let host = request.hostName.trimmingCharacters(in: .whitespacesAndNewlines)
        let caller = request.callerPeer.trimmingCharacters(in: .whitespacesAndNewlines)
        let reason = request.reason.trimmingCharacters(in: .whitespacesAndNewlines)
        var lines = [
            "request=\(request.id.uuidString.lowercased())",
            "action=\(request.action.rawValue)",
            "host=\(host)",
            "caller=\(caller)",
            "reason=\(reason)",
        ]
        for key in request.arguments.keys.sorted() {
            let value = request.arguments[key] ?? ""
            lines.append("arg=\(key)=\(value)")
        }
        let digest = SHA256.hash(data: Data(lines.joined(separator: "\n").utf8))
        return digest.map { String(format: "%02x", $0) }.joined()
    }

    private func containsWhitespaceOrControl(_ value: String) -> Bool {
        value.unicodeScalars.contains { scalar in
            scalar == "\0" || CharacterSet.whitespacesAndNewlines.contains(scalar)
        }
    }
}
