import Foundation

/// User-visible actions recorded in the local audit trail.
public enum AuditAction: String, CaseIterable, Codable, Sendable {
    case bundleIssued
    case hostEnrolled
    case provisioningStarted
    case provisioningSucceeded
    case provisioningFailed
    case sopsRecipientChanged
    case secretRevealed
    case deviceKeyCreated
    case repositorySwitched
    case secretsMigrated
    case secretsMigrationFailed
    case secretLifecycleApplied
    case secretLifecycleFailed

    public var label: String {
        switch self {
        case .bundleIssued: "Enrollment bundle issued"
        case .hostEnrolled: "Host enrolled"
        case .provisioningStarted: "Provisioning started"
        case .provisioningSucceeded: "Provisioning succeeded"
        case .provisioningFailed: "Provisioning failed"
        case .sopsRecipientChanged: "SOPS recipient changed"
        case .secretRevealed: "Secret revealed"
        case .deviceKeyCreated: "Device age key created"
        case .repositorySwitched: "Config repository switched"
        case .secretsMigrated: "Legacy secrets migrated"
        case .secretsMigrationFailed: "Legacy secret migration failed"
        case .secretLifecycleApplied: "Secret lifecycle applied"
        case .secretLifecycleFailed: "Secret lifecycle failed"
        }
    }
}

/// Removes secret material before it reaches an audit record.
public enum AuditRedactor {
    public static let placeholder = "[redacted]"

    private static let sensitiveKeyFragments = [
        "token", "secret", "password", "passwd", "private", "recovery",
        "credential", "join", "authorization", "apikey", "api_key",
    ]

    private static let secretValuePatterns = [
        "-----BEGIN [A-Z ]*PRIVATE KEY-----[\\s\\S]*?-----END [A-Z ]*PRIVATE KEY-----",
        "AGE-SECRET-KEY-1[A-Z0-9]+",
        "gh[pousr]_[A-Za-z0-9_]+",
    ]

    public static func isSensitiveKey(_ key: String) -> Bool {
        let lowered = key.lowercased()
        return sensitiveKeyFragments.contains { lowered.contains($0) }
    }

    public static func redactText(_ text: String) -> String {
        var result = text
        for pattern in secretValuePatterns {
            guard let expression = try? NSRegularExpression(pattern: pattern) else {
                continue
            }
            let range = NSRange(result.startIndex..., in: result)
            result = expression.stringByReplacingMatches(
                in: result,
                range: range,
                withTemplate: NSRegularExpression.escapedTemplate(for: placeholder)
            )
        }
        return result
    }

    public static func redact(_ details: [String: String]) -> [String: String] {
        details.reduce(into: [:]) { redacted, entry in
            redacted[entry.key] = isSensitiveKey(entry.key)
                ? placeholder
                : redactText(entry.value)
        }
    }
}

/// Receives redacted audit actions from onboarding flows.
public typealias AuditHandler = @MainActor (AuditAction, String, [String: String]) -> Void

/// One redacted audit record.
public struct AuditEvent: Codable, Equatable, Sendable, Identifiable {
    public let id: UUID
    public let timestamp: Date
    public let action: AuditAction
    public let hostName: String
    public let details: [String: String]

    public init(
        id: UUID = UUID(),
        timestamp: Date,
        action: AuditAction,
        hostName: String,
        details: [String: String] = [:]
    ) {
        self.id = id
        self.timestamp = timestamp
        self.action = action
        self.hostName = AuditRedactor.redactText(hostName)
        self.details = AuditRedactor.redact(details)
    }
}

/// Bounded local audit trail; newest events stay when capacity is exceeded.
public struct AuditTrail: Codable, Equatable, Sendable {
    public private(set) var events: [AuditEvent]
    public let capacity: Int

    public init(events: [AuditEvent] = [], capacity: Int = 200) {
        self.capacity = max(1, capacity)
        self.events = Array(events.suffix(self.capacity))
    }

    public mutating func record(_ event: AuditEvent) {
        events.append(event)
        if events.count > capacity {
            events.removeFirst(events.count - capacity)
        }
    }

    public func events(forHost hostName: String) -> [AuditEvent] {
        events.filter { $0.hostName == hostName }
    }
}
