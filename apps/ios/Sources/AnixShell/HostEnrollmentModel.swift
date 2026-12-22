import Foundation
import Observation

/// Issues one-time host enrollment bundles and checks installer receipts.
@MainActor
@Observable
public final class HostEnrollmentModel {
    public var hostName: String
    public var repositoryURL: String
    public var repositoryRef: String
    public var sshPublicKey: String
    public var agePublicKey: String
    public var receiptHostName = ""
    public var receiptTokenHash = ""

    public private(set) var ledger = EnrollmentLedger()
    public private(set) var bundle: EnrollmentBundle?
    public private(set) var lastDecision: EnrollmentReceiptDecision?
    public private(set) var errorMessage: String?

    private let clock: any Clock
    private let onAudit: AuditHandler?

    public init(
        clock: any Clock,
        hostName: String = "",
        repositoryURL: String = "",
        repositoryRef: String = "main",
        sshPublicKey: String = "",
        agePublicKey: String = "",
        onAudit: AuditHandler? = nil
    ) {
        self.clock = clock
        self.hostName = hostName
        self.repositoryURL = repositoryURL
        self.repositoryRef = repositoryRef
        self.sshPublicKey = sshPublicKey
        self.agePublicKey = agePublicKey
        self.onAudit = onAudit
    }

    public var sessions: [EnrollmentSession] {
        ledger.sessions
    }

    public var pendingSessions: [EnrollmentSession] {
        ledger.sessions.filter { !$0.isConsumed }
    }

    /// Issues a new bundle and records its pending one-time token.
    @discardableResult
    public func issueBundle(
        at date: Date? = nil,
        token: String? = nil
    ) -> EnrollmentBundle? {
        errorMessage = nil
        lastDecision = nil
        do {
            let issued = try ledger.beginSession(
                hostName: hostName,
                configRepositoryURL: repositoryURL,
                configRepositoryRef: repositoryRef,
                sshPublicKey: sshPublicKey,
                agePublicKey: agePublicKey,
                issuedAt: date ?? clock.now,
                token: token
            )
            bundle = issued
            onAudit?(
                .bundleIssued,
                issued.hostName,
                [
                    "repositoryURL": issued.configRepositoryURL,
                    "repositoryRef": issued.configRepositoryRef,
                    "joinToken": issued.joinToken,
                ]
            )
            return issued
        } catch {
            bundle = nil
            errorMessage = error.localizedDescription
            return nil
        }
    }

    /// Checks an installer receipt, consuming its token at most once.
    @discardableResult
    public func consumeReceipt(at date: Date? = nil) -> EnrollmentReceiptDecision {
        let receipt = EnrollmentReceipt(
            hostName: receiptHostName,
            tokenHash: receiptTokenHash
        )
        let decision = ledger.consume(receipt, at: date ?? clock.now)
        lastDecision = decision
        if decision == .accepted {
            let enrolledHost = receipt.hostName.trimmingCharacters(in: .whitespacesAndNewlines)
            onAudit?(.hostEnrolled, enrolledHost, ["decision": "accepted"])
            receiptHostName = ""
            receiptTokenHash = ""
            errorMessage = nil
        } else {
            errorMessage = Self.message(for: decision)
        }
        return decision
    }

    public func isExpired(_ session: EnrollmentSession, at date: Date? = nil) -> Bool {
        session.hasExpired(at: date ?? clock.now)
    }

    public func resetError() {
        errorMessage = nil
        lastDecision = nil
    }

    public static func message(for decision: EnrollmentReceiptDecision) -> String {
        switch decision {
        case .accepted:
            "Enrollment accepted."
        case .expired:
            "The join token has expired. Issue a new bundle."
        case .replayed:
            "This join token was already used."
        case .hostMismatch:
            "No pending enrollment matches that host."
        case .tokenMismatch:
            "The receipt digest does not match a pending token."
        }
    }
}
