import Foundation
import Observation

public enum NotificationAuthorization: String, Equatable, Sendable {
    case notDetermined
    case denied
    case authorized

    public var displayName: String {
        switch self {
        case .notDetermined: "Not Determined"
        case .denied: "Denied"
        case .authorized: "Authorized"
        }
    }
}

public struct AppNotification: Identifiable, Equatable, Sendable {
    public let id: UUID
    public let title: String
    public let body: String
    public let createdAt: Date

    public init(
        id: UUID = UUID(),
        title: String,
        body: String,
        createdAt: Date
    ) {
        self.id = id
        self.title = title
        self.body = body
        self.createdAt = createdAt
    }
}

public enum NotificationPolicy {
    public static let maxTitleLength = 80
    public static let maxBodyLength = 500
    public static let maxHistoryEntries = 20

    public static func validate(
        title: String,
        body: String
    ) throws -> (title: String, body: String) {
        let trimmedTitle = title.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedBody = body.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedTitle.isEmpty else {
            throw NotificationError.emptyTitle
        }
        guard trimmedTitle.count <= maxTitleLength else {
            throw NotificationError.titleTooLong(maxTitleLength)
        }
        guard !trimmedBody.isEmpty else {
            throw NotificationError.emptyBody
        }
        guard trimmedBody.count <= maxBodyLength else {
            throw NotificationError.bodyTooLong(maxBodyLength)
        }
        return (trimmedTitle, trimmedBody)
    }
}

public enum NotificationError: LocalizedError, Equatable, Sendable {
    case emptyTitle
    case titleTooLong(Int)
    case emptyBody
    case bodyTooLong(Int)

    public var errorDescription: String? {
        switch self {
        case .emptyTitle:
            return "Enter a notification title."
        case .titleTooLong(let limit):
            return "Notification titles can be at most \(limit) characters."
        case .emptyBody:
            return "Enter a notification message."
        case .bodyTooLong(let limit):
            return "Notification messages can be at most \(limit) characters."
        }
    }
}

/// Delivers local notifications after the user grants permission.
@MainActor
public protocol NotificationServicing: Sendable {
    func authorization() async -> NotificationAuthorization
    func requestAuthorization() async throws -> NotificationAuthorization
    func history() -> [AppNotification]
    @discardableResult
    func send(
        title: String,
        body: String,
        at date: Date
    ) async throws -> AppNotification
    func clearHistory()
}

@MainActor
public final class UnavailableNotificationService: NotificationServicing {
    public init() {}

    public func authorization() async -> NotificationAuthorization {
        .notDetermined
    }

    public func requestAuthorization() async throws -> NotificationAuthorization {
        throw AnixServiceError("The notification service is not linked in this build.")
    }

    public func history() -> [AppNotification] {
        []
    }

    public func send(
        title: String,
        body: String,
        at date: Date
    ) async throws -> AppNotification {
        throw AnixServiceError("The notification service is not linked in this build.")
    }

    public func clearHistory() {}
}

@MainActor
@Observable
public final class NotificationModel {
    public var title = "anix"
    public var body = "Bootstrap finished."
    public private(set) var authorization: NotificationAuthorization = .notDetermined
    public private(set) var entries: [AppNotification] = []
    public private(set) var errorMessage: String?

    private let service: any NotificationServicing

    public init(service: any NotificationServicing = UnavailableNotificationService()) {
        self.service = service
        self.entries = service.history()
    }

    public func refresh() async {
        authorization = await service.authorization()
        entries = service.history()
    }

    public func requestAuthorization() async {
        do {
            authorization = try await service.requestAuthorization()
            errorMessage = nil
        } catch {
            errorMessage = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
        }
    }

    @discardableResult
    public func send(at date: Date = Date()) async -> Bool {
        do {
            _ = try await service.send(title: title, body: body, at: date)
            entries = service.history()
            errorMessage = nil
            return true
        } catch {
            errorMessage = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    public func clearHistory() {
        service.clearHistory()
        entries = service.history()
    }

    public func dismissError() {
        errorMessage = nil
    }
}
