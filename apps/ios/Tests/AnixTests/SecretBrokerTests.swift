#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@Suite("Secret broker authorization")
struct SecretBrokerTests {
    private let now = Date(timeIntervalSince1970: 1_800_000_000)

    private func request(
        id: UUID = UUID(),
        action: BrokerAction = .ageDecrypt,
        host: String = "anix-host",
        caller: String = "guest-root",
        arguments: [String: String] = ["recipient": "age1fixture", "path": "/etc/anix/secret"],
        reason: String = "Start the host service."
    ) -> BrokerAuthorizationRequest {
        BrokerAuthorizationRequest(
            id: id,
            action: action,
            hostName: host,
            callerPeer: caller,
            arguments: arguments,
            reason: reason
        )
    }

    private func approval(
        for request: BrokerAuthorizationRequest,
        approved: Bool = true,
        action: BrokerAction? = nil,
        host: String? = nil,
        reason: String? = nil,
        at date: Date? = nil
    ) -> BrokerApproval {
        BrokerApproval(
            requestID: request.id,
            approved: approved,
            action: action ?? request.action,
            hostName: host ?? request.hostName,
            reason: reason ?? request.reason,
            approvedAt: date ?? now
        )
    }

    @Test func approvedRequestIssuesAnOperationBoundCapability() throws {
        var authorizer = SecretBrokerAuthorizer()
        let req = request()
        let capability = try authorizer.authorize(
            req,
            approval: approval(for: req),
            at: now,
            token: "token-one"
        )

        #expect(capability.token == "token-one")
        #expect(capability.requestID == req.id)
        #expect(capability.issuedAt == now)
        #expect(capability.expiresAt == now.addingTimeInterval(60))
        #expect(capability.consumed == false)
        #expect(capability.binding == SecretBrokerAuthorizer.binding(for: req))
        #expect(authorizer.activeTokenCount == 1)
    }

    @Test func deniedRequestIssuesNoCapability() {
        var authorizer = SecretBrokerAuthorizer()
        let req = request()

        #expect(throws: BrokerAuthorizationError.denied) {
            try authorizer.authorize(req, approval: approval(for: req, approved: false), at: now, token: "denied")
        }
        #expect(authorizer.activeTokenCount == 0)
    }

    @Test func mismatchedApprovalDoesNotGrant() {
        var authorizer = SecretBrokerAuthorizer()
        let req = request()

        #expect(throws: BrokerAuthorizationError.approvalMismatch) {
            try authorizer.authorize(req, approval: approval(for: req, host: "other-host"), at: now, token: "host-mismatch")
        }
        #expect(throws: BrokerAuthorizationError.approvalMismatch) {
            try authorizer.authorize(req, approval: approval(for: req, action: .sshSign), at: now, token: "action-mismatch")
        }
        #expect(throws: BrokerAuthorizationError.approvalMismatch) {
            try authorizer.authorize(req, approval: approval(for: req, reason: "Different reason."), at: now, token: "reason-mismatch")
        }
        #expect(throws: BrokerAuthorizationError.approvalMismatch) {
            try authorizer.authorize(req, approval: approval(for: request()), at: now, token: "id-mismatch")
        }
        #expect(authorizer.activeTokenCount == 0)
    }

    @Test func invalidRequestsAndUntrustedBuildsAreRefusedBeforeApproval() {
        var authorizer = SecretBrokerAuthorizer()
        let req = request()

        #expect(throws: BrokerAuthorizationError.brokerDisabled) {
            try authorizer.authorize(
                req,
                approval: approval(for: req),
                at: now,
                token: "untrusted",
                untrustedBuild: true
            )
        }
        let badHost = request(host: "bad host")
        #expect(throws: BrokerAuthorizationError.invalidRequest(field: "host name")) {
            try authorizer.authorize(badHost, approval: approval(for: badHost), at: now, token: "bad-host")
        }
        let badReason = request(reason: "line\nbreak")
        #expect(throws: BrokerAuthorizationError.invalidRequest(field: "reason")) {
            try authorizer.authorize(badReason, approval: approval(for: badReason), at: now, token: "bad-reason")
        }
        let badArguments = request(arguments: ["": "value"])
        #expect(throws: BrokerAuthorizationError.invalidRequest(field: "arguments")) {
            try authorizer.authorize(badArguments, approval: approval(for: badArguments), at: now, token: "bad-args")
        }
    }

    @Test func capabilityIsSingleUseAndRejectsReplay() throws {
        var authorizer = SecretBrokerAuthorizer()
        let req = request()
        let capability = try authorizer.authorize(req, approval: approval(for: req), at: now, token: "single-use")

        #expect(authorizer.redeem("single-use", for: req, at: now.addingTimeInterval(5)) == .authorized)
        #expect(authorizer.activeTokenCount == 0)
        #expect(authorizer.redeem(capability.token, for: req, at: now.addingTimeInterval(6)) == .replayed)
        #expect(authorizer.redeem("unknown", for: req, at: now) == .invalid)
    }

    @Test func capabilityExpiresAtTheLifetimeBoundary() throws {
        var authorizer = SecretBrokerAuthorizer()
        let req = request()
        try authorizer.authorize(req, approval: approval(for: req), at: now, token: "expiring")

        #expect(authorizer.redeem("expiring", for: req, at: now.addingTimeInterval(60)) == .expired)
        #expect(authorizer.redeem("expiring", for: req, at: now.addingTimeInterval(59)) == .authorized)
    }

    @Test func changedArgumentsOrCallerPeerDoNotRedeem() throws {
        var authorizer = SecretBrokerAuthorizer()
        let req = request()
        try authorizer.authorize(req, approval: approval(for: req), at: now, token: "bound")

        let changedArguments = request(
            id: req.id,
            arguments: ["recipient": "age1fixture", "path": "/etc/anix/other"],
            reason: req.reason
        )
        #expect(authorizer.redeem("bound", for: changedArguments, at: now) == .mismatch)
        let changedCaller = request(
            id: req.id,
            caller: "guest-builder",
            arguments: req.arguments,
            reason: req.reason
        )
        #expect(authorizer.redeem("bound", for: changedCaller, at: now) == .mismatch)
        let changedAction = request(
            id: req.id,
            action: .sshSign,
            arguments: req.arguments,
            reason: req.reason
        )
        #expect(authorizer.redeem("bound", for: changedAction, at: now) == .mismatch)
        #expect(authorizer.activeTokenCount == 1)
        #expect(authorizer.redeem("bound", for: req, at: now) == .authorized)
    }

    @Test func revokedCapabilityAndDuplicateTokenAreRefused() throws {
        var authorizer = SecretBrokerAuthorizer()
        let req = request()
        try authorizer.authorize(req, approval: approval(for: req), at: now, token: "same-token")

        #expect(throws: BrokerAuthorizationError.tokenCollision) {
            try authorizer.authorize(req, approval: approval(for: req), at: now, token: "same-token")
        }
        authorizer.revoke("same-token")
        #expect(authorizer.redeem("same-token", for: req, at: now) == .invalid)
        #expect(authorizer.activeTokenCount == 0)
    }

    @Test func tokensAreURLSafeAndActionsHaveLabels() {
        let first = BrokerToken.generate()
        let second = BrokerToken.generate()

        #expect(first != second)
        #expect(first == first.trimmingCharacters(in: .whitespacesAndNewlines))
        #expect(!first.contains("="))
        #expect(first.allSatisfy { $0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" })
        for action in BrokerAction.allCases {
            #expect(!action.displayName.isEmpty)
        }
    }
}
#endif
