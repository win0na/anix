import Foundation

/// The lifecycle status shown by the bootstrap Live Activity.
public enum BootstrapActivityStatus: String, Codable, Hashable, Sendable {
    case running
    case complete
    case failed
}

#if os(iOS) && canImport(ActivityKit)
import ActivityKit

/// The attributes and content state shared by the app and the Live Activity
/// widget extension.
public struct BootstrapActivityAttributes: ActivityAttributes, Codable, Hashable, Sendable {
    public struct ContentState: Codable, Hashable, Sendable {
        public var fraction: Double
        public var message: String
        public var status: BootstrapActivityStatus

        public init(
            fraction: Double,
            message: String,
            status: BootstrapActivityStatus
        ) {
            self.fraction = fraction
            self.message = message
            self.status = status
        }
    }

    public let startedAt: Date

    public init(startedAt: Date) {
        self.startedAt = startedAt
    }
}
#endif
