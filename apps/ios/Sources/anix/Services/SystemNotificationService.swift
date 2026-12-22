import AnixShell
import UserNotifications

/// Delivers local notifications through UNUserNotificationCenter after the
/// user grants permission.
@MainActor
final class SystemNotificationService: NotificationServicing {
    private var items: [AppNotification] = []

    func authorization() async -> NotificationAuthorization {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        switch settings.authorizationStatus {
        case .authorized, .provisional, .ephemeral:
            return .authorized
        case .denied:
            return .denied
        case .notDetermined:
            return .notDetermined
        @unknown default:
            return .denied
        }
    }

    func requestAuthorization() async throws -> NotificationAuthorization {
        let granted = try await UNUserNotificationCenter.current()
            .requestAuthorization(options: [.alert, .sound, .badge])
        if granted {
            return .authorized
        }
        return await authorization()
    }

    func history() -> [AppNotification] {
        items
    }

    @discardableResult
    func send(
        title: String,
        body: String,
        at date: Date
    ) async throws -> AppNotification {
        let validated = try NotificationPolicy.validate(title: title, body: body)
        let notification = AppNotification(
            title: validated.title,
            body: validated.body,
            createdAt: date
        )
        let content = UNMutableNotificationContent()
        content.title = validated.title
        content.body = validated.body
        content.sound = .default
        let request = UNNotificationRequest(
            identifier: notification.id.uuidString,
            content: content,
            trigger: nil
        )
        try await UNUserNotificationCenter.current().add(request)

        items.insert(notification, at: 0)
        if items.count > NotificationPolicy.maxHistoryEntries {
            items.removeLast(items.count - NotificationPolicy.maxHistoryEntries)
        }
        return notification
    }

    func clearHistory() {
        UNUserNotificationCenter.current().removeAllDeliveredNotifications()
        items.removeAll()
    }
}
