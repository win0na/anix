#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Host enrollment model")
struct HostEnrollmentModelTests {
    private let issuedAt = Date(timeIntervalSince1970: 1_800_000_000)
    private let sshKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey"
    private let ageKey = "age1" + String(repeating: "q", count: 58)

    private func makeModel(
        clockNow: Date? = nil,
        hostName: String = "awsl"
    ) -> HostEnrollmentModel {
        HostEnrollmentModel(
            clock: FixtureClock(now: clockNow ?? issuedAt),
            hostName: hostName,
            repositoryURL: "https://example.com/anix-config",
            repositoryRef: "main",
            sshPublicKey: sshKey,
            agePublicKey: ageKey
        )
    }

    private func receipt(for bundle: EnrollmentBundle) -> EnrollmentReceipt {
        EnrollmentReceipt(
            hostName: bundle.hostName,
            tokenHash: EnrollmentToken.digest(
                token: bundle.joinToken,
                hostName: bundle.hostName,
                sshPublicKey: bundle.sshPublicKey,
                agePublicKey: bundle.agePublicKey
            )
        )
    }

    @Test func issueBundleUsesTheInjectedClockAndPublicFields() throws {
        let model = makeModel()
        let bundle = try #require(model.issueBundle(token: "join-token-123"))

        #expect(bundle.hostName == "awsl")
        #expect(bundle.configRepositoryURL == "https://example.com/anix-config")
        #expect(bundle.configRepositoryRef == "main")
        #expect(bundle.sshPublicKey == sshKey)
        #expect(bundle.agePublicKey == ageKey)
        #expect(bundle.joinToken == "join-token-123")
        #expect(model.bundle == bundle)
        #expect(model.errorMessage == nil)
        #expect(model.sessions.count == 1)
        #expect(model.pendingSessions.count == 1)

        let session = try #require(model.sessions.first)
        #expect(session.hostName == "awsl")
        #expect(session.issuedAt == issuedAt)
        #expect(session.expiresAt == issuedAt.addingTimeInterval(15 * 60))
        #expect(!session.isConsumed)
    }

    @Test func invalidHostNameSetsAnErrorAndLeavesNoBundle() {
        let model = makeModel(hostName: "anix")

        #expect(model.issueBundle(token: "join-token-123") == nil)
        #expect(model.bundle == nil)
        #expect(model.errorMessage != nil)
        #expect(model.sessions.isEmpty)
    }

    @Test func consumeReceiptAcceptsOnceAndClearsTypedInput() throws {
        let model = makeModel()
        let bundle = try #require(model.issueBundle(token: "join-token-123"))
        let receipt = receipt(for: bundle)
        model.receiptHostName = receipt.hostName
        model.receiptTokenHash = receipt.tokenHash

        #expect(model.consumeReceipt(at: issuedAt.addingTimeInterval(60)) == .accepted)
        #expect(model.lastDecision == .accepted)
        #expect(model.errorMessage == nil)
        #expect(model.receiptHostName.isEmpty)
        #expect(model.receiptTokenHash.isEmpty)
        #expect(model.sessions.first?.isConsumed == true)
        #expect(model.pendingSessions.isEmpty)

        model.receiptHostName = receipt.hostName
        model.receiptTokenHash = receipt.tokenHash
        #expect(model.consumeReceipt(at: issuedAt.addingTimeInterval(120)) == .replayed)
        #expect(model.lastDecision == .replayed)
        #expect(model.errorMessage == HostEnrollmentModel.message(for: .replayed))
        #expect(model.sessions.count == 1)
    }

    @Test func expiredReceiptLeavesTheSessionUnconsumed() throws {
        let model = makeModel()
        let bundle = try #require(model.issueBundle(token: "join-token-123"))
        let receipt = receipt(for: bundle)
        model.receiptHostName = receipt.hostName
        model.receiptTokenHash = receipt.tokenHash

        #expect(model.consumeReceipt(at: issuedAt.addingTimeInterval(15 * 60)) == .expired)
        #expect(model.lastDecision == .expired)
        #expect(model.errorMessage != nil)
        #expect(model.sessions.first?.isConsumed == false)
        #expect(model.receiptHostName == receipt.hostName)

        #expect(model.consumeReceipt(at: issuedAt.addingTimeInterval(15 * 60 - 1)) == .accepted)
        #expect(model.sessions.first?.isConsumed == true)
    }

    @Test func mismatchedHostOrTokenDoesNotConsumeTheSession() throws {
        let model = makeModel()
        let bundle = try #require(model.issueBundle(token: "join-token-123"))
        let receipt = receipt(for: bundle)

        model.receiptHostName = "awin"
        model.receiptTokenHash = receipt.tokenHash
        #expect(model.consumeReceipt(at: issuedAt) == .hostMismatch)
        #expect(model.sessions.first?.isConsumed == false)

        model.receiptHostName = receipt.hostName
        model.receiptTokenHash = "wrong-digest"
        #expect(model.consumeReceipt(at: issuedAt) == .tokenMismatch)
        #expect(model.sessions.first?.isConsumed == false)

        model.receiptTokenHash = receipt.tokenHash
        #expect(model.consumeReceipt(at: issuedAt) == .accepted)
        #expect(model.sessions.first?.isConsumed == true)
    }

    @Test func expiryUsesTheInjectedClock() throws {
        let model = makeModel(clockNow: issuedAt.addingTimeInterval(15 * 60))
        let bundle = try #require(model.issueBundle(at: issuedAt, token: "join-token-123"))
        let session = try #require(model.sessions.first)

        #expect(session.hostName == bundle.hostName)
        #expect(model.isExpired(session))
        #expect(!model.isExpired(session, at: issuedAt))
        #expect(model.isExpired(session, at: issuedAt.addingTimeInterval(15 * 60)))
    }

    @Test func everyReceiptDecisionHasAMessage() {
        let decisions: [EnrollmentReceiptDecision] = [
            .accepted,
            .expired,
            .replayed,
            .hostMismatch,
            .tokenMismatch,
        ]
        let messages = decisions.map(HostEnrollmentModel.message(for:))

        #expect(messages.allSatisfy { !$0.isEmpty })
        #expect(Set(messages).count == decisions.count)
        #expect(HostEnrollmentModel.message(for: .accepted) == "Enrollment accepted.")
    }
}
#endif
