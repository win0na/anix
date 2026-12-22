import AnixShell
import SwiftUI

/// Permission and test controls for local bootstrap and build notifications.
struct NotificationsView: View {
    @State private var model: NotificationModel
    @Environment(\.dismiss) private var dismiss

    init(service: any NotificationServicing) {
        _model = State(initialValue: NotificationModel(service: service))
    }

    var body: some View {
        Form {
            permissionSection
            sendSection
            deliveredSection
        }
        .navigationTitle("Notifications")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") { dismiss() }
            }
        }
        .task {
            await model.refresh()
        }
    }

    private var titleBinding: Binding<String> {
        Binding(
            get: { model.title },
            set: { model.title = $0 }
        )
    }

    private var bodyBinding: Binding<String> {
        Binding(
            get: { model.body },
            set: { model.body = $0 }
        )
    }

    private var permissionSection: some View {
        Section("Permission") {
            Text("Authorization: \(model.authorization.displayName)")
                .accessibilityIdentifier("notification-authorization")

            Button("Request Permission", systemImage: "bell.badge") {
                Task { await model.requestAuthorization() }
            }
            .accessibilityIdentifier("request-notifications")
        }
    }

    private var sendSection: some View {
        Section("Send Notification") {
            TextField("Title", text: titleBinding)
                .accessibilityIdentifier("notification-title")
            TextField("Message", text: bodyBinding)
                .accessibilityIdentifier("notification-body")
            Button("Send Test Notification", systemImage: "paperplane") {
                Task { await model.send() }
            }
            .accessibilityIdentifier("send-notification")

            if let error = model.errorMessage {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .lineLimit(4)
                    .accessibilityIdentifier("notification-error")
            }
        }
    }

    private var deliveredSection: some View {
        Section("Delivered") {
            if model.entries.isEmpty {
                Text("No notifications sent yet.")
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("notifications-empty")
            } else {
                ForEach(Array(model.entries.enumerated()), id: \.element.id) { index, notification in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(notification.title)
                            .font(.headline)
                            .lineLimit(2)
                            .accessibilityIdentifier("notification-entry-\(index)")
                        Text(notification.body)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(4)
                            .accessibilityIdentifier("notification-entry-body-\(index)")
                    }
                }
                Button("Clear Delivered", systemImage: "trash", role: .destructive) {
                    model.clearHistory()
                }
                .accessibilityIdentifier("clear-notifications")
            }
        }
    }
}
