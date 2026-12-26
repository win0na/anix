#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@Suite("Enrollment bundles")
struct EnrollmentBundleTests {
    private let issuedAt = Date(timeIntervalSince1970: 1_800_000_000)
    private let sshKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey"
    private let ageKey = "age1" + String(repeating: "q", count: 58)

    private func begin(
        ledger: inout EnrollmentLedger,
        hostName: String = "awsl",
        token: String? = "join-token-123",
        sessionID: String = "session-1"
    ) throws -> EnrollmentBundle {
        try ledger.beginSession(
            hostName: hostName,
            configRepositoryURL: "https://example.com/anix-config",
            configRepositoryRef: "main",
            sshPublicKey: sshKey,
            agePublicKey: ageKey,
            issuedAt: issuedAt,
            token: token,
            sessionID: sessionID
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

    private func expectError<T>(
        _ expected: EnrollmentBundleError,
        _ body: () throws -> T
    ) {
        do {
            _ = try body()
            Issue.record("expected \(expected), got success")
        } catch let error as EnrollmentBundleError {
            #expect(error == expected)
        } catch {
            Issue.record("unexpected error \(error)")
        }
    }

    @Test func bundleBindsOnlyPublicMaterial() throws {
        var ledger = EnrollmentLedger()
        let bundle = try begin(ledger: &ledger)

        #expect(bundle.hostName == "awsl")
        #expect(bundle.configRepositoryURL == "https://example.com/anix-config")
        #expect(bundle.configRepositoryRef == "main")
        #expect(bundle.sshPublicKey == sshKey)
        #expect(bundle.agePublicKey == ageKey)
        #expect(bundle.joinToken == "join-token-123")

        let session = try #require(ledger.sessions.last)
        #expect(session.hostName == "awsl")
        #expect(session.sessionID == "session-1")
        #expect(session.tokenHash != bundle.joinToken)
        #expect(session.isConsumed == false)
        #expect(session.expiresAt == issuedAt.addingTimeInterval(15 * 60))
    }

    @Test func digestChangesWithEveryBindingField() {
        let base = EnrollmentToken.digest(
            token: "token",
            hostName: "awsl",
            sshPublicKey: sshKey,
            agePublicKey: ageKey
        )

        #expect(base != EnrollmentToken.digest(
            token: "other",
            hostName: "awsl",
            sshPublicKey: sshKey,
            agePublicKey: ageKey
        ))
        #expect(base != EnrollmentToken.digest(
            token: "token",
            hostName: "awin",
            sshPublicKey: sshKey,
            agePublicKey: ageKey
        ))
        #expect(base != EnrollmentToken.digest(
            token: "token",
            hostName: "awsl",
            sshPublicKey: sshKey + "2",
            agePublicKey: ageKey
        ))
        #expect(base != EnrollmentToken.digest(
            token: "token",
            hostName: "awsl",
            sshPublicKey: sshKey,
            agePublicKey: ageKey + "2"
        ))
    }

    @Test func rejectsInvalidBundleFields() {
        var ledger = EnrollmentLedger()

        expectError(.invalidHostName("The name anix is reserved for the app and project.")) {
            try begin(ledger: &ledger, hostName: "anix")
        }
        expectError(.invalidHostName(
            "Use a lowercase a followed by letters, digits, or hyphens, with no trailing hyphen."
        )) {
            try begin(ledger: &ledger, hostName: "bad_host")
        }
        expectError(.invalidRepositoryURL) {
            try ledger.beginSession(
                hostName: "awsl",
                configRepositoryURL: "",
                configRepositoryRef: "main",
                sshPublicKey: sshKey,
                agePublicKey: ageKey,
                issuedAt: issuedAt,
                token: "token"
            )
        }
        expectError(.invalidRepositoryRef) {
            try ledger.beginSession(
                hostName: "awsl",
                configRepositoryURL: "https://example.com/anix-config",
                configRepositoryRef: "main branch",
                sshPublicKey: sshKey,
                agePublicKey: ageKey,
                issuedAt: issuedAt,
                token: "token"
            )
        }
        expectError(.invalidSSHPublicKey) {
            try ledger.beginSession(
                hostName: "awsl",
                configRepositoryURL: "https://example.com/anix-config",
                configRepositoryRef: "main",
                sshPublicKey: "-----BEGIN PRIVATE KEY-----",
                agePublicKey: ageKey,
                issuedAt: issuedAt,
                token: "token"
            )
        }
        expectError(.invalidAgePublicKey) {
            try ledger.beginSession(
                hostName: "awsl",
                configRepositoryURL: "https://example.com/anix-config",
                configRepositoryRef: "main",
                sshPublicKey: sshKey,
                agePublicKey: "not-an-age-key",
                issuedAt: issuedAt,
                token: "token"
            )
        }
        expectError(.invalidJoinToken) {
            try ledger.beginSession(
                hostName: "awsl",
                configRepositoryURL: "https://example.com/anix-config",
                configRepositoryRef: "main",
                sshPublicKey: sshKey,
                agePublicKey: ageKey,
                issuedAt: issuedAt,
                token: "not safe"
            )
        }
        expectError(.invalidSessionID) {
            try begin(ledger: &ledger, sessionID: "bad session")
        }
        #expect(ledger.sessions.isEmpty)
    }

    @Test func acceptsReceiptOnceWithinExpiry() throws {
        var ledger = EnrollmentLedger()
        let bundle = try begin(ledger: &ledger)
        let tokenReceipt = receipt(for: bundle)

        #expect(ledger.consume(tokenReceipt, at: issuedAt.addingTimeInterval(60)) == .accepted)
        #expect(ledger.sessions.last?.isConsumed == true)
        #expect(ledger.consume(tokenReceipt, at: issuedAt.addingTimeInterval(61)) == .replayed)
    }

    @Test func rejectsExpiredAndMismatchedReceipts() throws {
        var ledger = EnrollmentLedger()
        let bundle = try begin(ledger: &ledger)
        let validReceipt = receipt(for: bundle)

        #expect(ledger.consume(validReceipt, at: issuedAt.addingTimeInterval(15 * 60)) == .expired)
        #expect(ledger.sessions.last?.isConsumed == false)

        #expect(
            ledger.consume(
                EnrollmentReceipt(hostName: "awin", tokenHash: validReceipt.tokenHash),
                at: issuedAt
            ) == .hostMismatch
        )
        #expect(
            ledger.consume(
                EnrollmentReceipt(hostName: "awsl", tokenHash: "wrong-hash"),
                at: issuedAt
            ) == .tokenMismatch
        )
        #expect(ledger.sessions.last?.isConsumed == false)
        #expect(ledger.consume(validReceipt, at: issuedAt.addingTimeInterval(60)) == .accepted)
    }

    @Test func bundleEncodesAndDecodes() throws {
        var ledger = EnrollmentLedger()
        let bundle = try begin(ledger: &ledger)
        let encoded = try JSONEncoder().encode(bundle)
        let decoded = try JSONDecoder().decode(EnrollmentBundle.self, from: encoded)
        let json = try #require(String(data: encoded, encoding: .utf8))

        #expect(decoded == bundle)
        #expect(json.contains("\"joinToken\":\"join-token-123\""))
        #expect(!json.contains("PRIVATE KEY"))
    }

    @Test func generatedTokenIsURLSafeAndUnique() {
        let first = EnrollmentToken.generate()
        let second = EnrollmentToken.generate()

        #expect(first != second)
        #expect(first.count == 43)
        #expect(!first.contains("+"))
        #expect(!first.contains("/"))
        #expect(!first.contains("="))
        #expect(first.unicodeScalars.allSatisfy { scalar in
            let value = scalar.value
            return (48...57).contains(value)
                || (65...90).contains(value)
                || (97...122).contains(value)
                || value == 45
                || value == 95
        })
    }
}
#endif
