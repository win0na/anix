import Foundation

/// A sanitized, bounded snapshot of bootstrap progress for Live Activities.
///
/// The activity payload stays free of raw error text and user file paths, so
/// the system surface only ever receives a coarse message and a clamped
/// fraction.
public struct BootstrapActivityState: Equatable, Sendable {
    public static let maximumMessageLength = 120
    public static let defaultKeepVisibleDuration: TimeInterval = 10
    public static let runningMessage = "Preparing bootstrap"
    public static let completeMessage = "Bootstrap complete"
    public static let failedMessage = "Bootstrap failed"

    public let fraction: Double
    public let message: String
    public let status: BootstrapActivityStatus

    public init(
        fraction: Double,
        message: String,
        status: BootstrapActivityStatus = .running
    ) {
        let clamped: Double
        if fraction.isNaN {
            clamped = 0
        } else {
            clamped = min(max(fraction, 0), 1)
        }
        let redacted = message.replacingOccurrences(
            of: #"(?<![\w:/])/[\w./~-]+"#,
            with: "[path]",
            options: .regularExpression
        )
        let trimmed = redacted.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolved = trimmed.isEmpty ? Self.defaultMessage(for: status) : trimmed
        self.fraction = clamped
        self.message = String(resolved.prefix(Self.maximumMessageLength))
        self.status = status
    }

    public init(progress: BootstrapProgress, status: BootstrapActivityStatus = .running) {
        self.init(fraction: progress.fraction, message: progress.message, status: status)
    }

    public static func defaultMessage(for status: BootstrapActivityStatus) -> String {
        switch status {
        case .running:
            Self.runningMessage
        case .complete:
            Self.completeMessage
        case .failed:
            Self.failedMessage
        }
    }

    public static func complete() -> BootstrapActivityState {
        BootstrapActivityState(
            fraction: 1,
            message: Self.completeMessage,
            status: .complete
        )
    }

    public static func failed(fraction: Double) -> BootstrapActivityState {
        BootstrapActivityState(
            fraction: fraction,
            message: Self.failedMessage,
            status: .failed
        )
    }
}

/// Publishes bootstrap progress to a Live Activity when the feature is
/// available on the device.
@MainActor
public protocol LiveActivityServicing: Sendable {
    func start(startedAt: Date, state: BootstrapActivityState) async throws
    func update(_ state: BootstrapActivityState) async
    func end(_ state: BootstrapActivityState, keepVisibleFor seconds: TimeInterval) async
}

/// A no-op activity service used when Live Activities are unavailable or when
/// a build has no app-target implementation. The optional feature must never
/// block bootstrap.
@MainActor
public final class UnavailableLiveActivityService: LiveActivityServicing {
    public init() {}

    public func start(startedAt: Date, state: BootstrapActivityState) async throws {}

    public func update(_ state: BootstrapActivityState) async {}

    public func end(_ state: BootstrapActivityState, keepVisibleFor seconds: TimeInterval) async {}
}
