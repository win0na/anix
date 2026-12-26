import AnixShell
import SwiftUI

/// Redacted local audit trail for provisioning, enrollment, secrets, and
/// repository actions.
struct AuditLogView: View {
    @Environment(AppModel.self) private var model

    private var events: [AuditEvent] {
        Array(model.auditTrail.events.reversed())
    }

    var body: some View {
        Group {
            if events.isEmpty {
                ContentUnavailableView(
                    "No Audit Events",
                    systemImage: "list.bullet.rectangle",
                    description: Text(
                        "Provisioning, enrollment, and secret actions appear here after they run."
                    )
                )
            } else {
                List(events) { event in
                    row(event)
                }
            }
        }
        .navigationTitle("Audit Log")
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("audit-log-view")
    }

    private func row(_ event: AuditEvent) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Label(event.action.label, systemImage: icon(for: event.action))
                    .font(.subheadline.weight(.medium))
                Spacer(minLength: 8)
                Text(event.timestamp, style: .time)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            if !event.hostName.isEmpty {
                Text(event.hostName)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if !event.details.isEmpty {
                Text(detailsText(event.details))
                    .font(.caption2.monospaced())
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
        }
        .padding(.vertical, 2)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("audit-event-\(event.id.uuidString)")
    }

    private func detailsText(_ details: [String: String]) -> String {
        details.keys.sorted().map { key in
            "\(key)=\(details[key] ?? "")"
        }
        .joined(separator: " · ")
    }

    private func icon(for action: AuditAction) -> String {
        switch action {
        case .bundleIssued: "key.horizontal"
        case .hostEnrolled: "person.badge.key"
        case .provisioningStarted: "play.circle"
        case .provisioningSucceeded: "checkmark.circle"
        case .provisioningFailed: "exclamationmark.triangle"
        case .sopsRecipientChanged: "person.2.badge.gearshape"
        case .secretRevealed: "eye"
        case .deviceKeyCreated: "key"
        case .repositorySwitched: "folder.badge.gearshape"
        case .secretsMigrated: "arrow.triangle.branch"
        case .secretsMigrationFailed: "exclamationmark.triangle"
        case .secretLifecycleApplied: "arrow.triangle.2.circlepath"
        case .secretLifecycleFailed: "exclamationmark.triangle"
        }
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(
        arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
    )
    AuditLogView()
        .environment(fixtures.makeModel())
}
#endif
