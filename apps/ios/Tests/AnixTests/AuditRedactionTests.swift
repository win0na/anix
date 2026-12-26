#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@Suite("Audit redaction")
struct AuditRedactionTests {
    @Test func sensitiveDetailKeysAreReplacedAndSafeKeysKept() {
        let redacted = AuditRedactor.redact([
            "joinToken": "abc",
            "recoveryCode": "word-list",
            "privateKey": "material",
            "join_url": "https://example.invalid",
            "action": "started",
            "host": "aphone",
        ])

        #expect(redacted["joinToken"] == AuditRedactor.placeholder)
        #expect(redacted["recoveryCode"] == AuditRedactor.placeholder)
        #expect(redacted["privateKey"] == AuditRedactor.placeholder)
        #expect(redacted["join_url"] == AuditRedactor.placeholder)
        #expect(redacted["action"] == "started")
        #expect(redacted["host"] == "aphone")
    }

    @Test func privateKeyBlocksAreRedacted() {
        let text = "before\n-----BEGIN OPENSSH PRIVATE KEY-----\nabc\nxyz\n-----END OPENSSH PRIVATE KEY-----\nafter"

        let redacted = AuditRedactor.redactText(text)

        #expect(redacted == "before\n\(AuditRedactor.placeholder)\nafter")
    }

    @Test func secretKeyAndTokenValuesAreRedacted() {
        let text = "key AGE-SECRET-KEY-1QQQQQQQQQQQQ and token ghp_abcdef123456"

        let redacted = AuditRedactor.redactText(text)

        #expect(!redacted.contains("AGE-SECRET-KEY-1"))
        #expect(!redacted.contains("ghp_abcdef123456"))
        #expect(redacted == "key \(AuditRedactor.placeholder) and token \(AuditRedactor.placeholder)")
    }

    @Test func eventInitializerRedactsDetails() {
        let event = AuditEvent(
            timestamp: Date(timeIntervalSince1970: 100),
            action: .hostEnrolled,
            hostName: "aphone",
            details: ["joinToken": "secret-token", "note": "AGE-SECRET-KEY-1QQQQ"]
        )

        #expect(event.details["joinToken"] == AuditRedactor.placeholder)
        #expect(event.details["note"] == AuditRedactor.placeholder)
        #expect(event.hostName == "aphone")
    }

    @Test func trailKeepsOnlyNewestEventsWithinCapacity() {
        var trail = AuditTrail(capacity: 2)
        let events = (0..<3).map { index in
            AuditEvent(
                timestamp: Date(timeIntervalSince1970: Double(index)),
                action: .provisioningStarted,
                hostName: "host-\(index)"
            )
        }

        for event in events {
            trail.record(event)
        }

        #expect(trail.events.map(\.hostName) == ["host-1", "host-2"])
    }

    @Test func trailFiltersEventsByHost() {
        let trail = AuditTrail(events: [
            AuditEvent(timestamp: Date(timeIntervalSince1970: 1), action: .bundleIssued, hostName: "aphone"),
            AuditEvent(timestamp: Date(timeIntervalSince1970: 2), action: .hostEnrolled, hostName: "awsl"),
            AuditEvent(timestamp: Date(timeIntervalSince1970: 3), action: .provisioningFailed, hostName: "aphone"),
        ])

        #expect(trail.events(forHost: "aphone").map(\.action) == [.bundleIssued, .provisioningFailed])
        #expect(trail.events(forHost: "missing").isEmpty)
    }

    @Test func encodedAuditDoesNotContainOriginalSecrets() throws {
        let event = AuditEvent(
            timestamp: Date(timeIntervalSince1970: 50),
            action: .secretRevealed,
            hostName: "aphone",
            details: ["recoveryCode": "private-recovery-value"]
        )

        let data = try JSONEncoder().encode(event)
        let text = String(decoding: data, as: UTF8.self)

        #expect(!text.contains("private-recovery-value"))
        #expect(text.contains(AuditRedactor.placeholder))
    }

    @Test func everyActionHasAUniqueLabel() {
        let labels = AuditAction.allCases.map(\.label)
        #expect(Set(labels).count == labels.count)
        #expect(labels.allSatisfy { !$0.isEmpty })
    }
}
#endif
