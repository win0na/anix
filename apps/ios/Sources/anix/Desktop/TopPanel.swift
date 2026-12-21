import AnixShell
import SwiftUI

/// The desktop top panel.
///
/// Left: workspace switcher, active app, clock. Center: intentionally empty.
/// Right: compact host, network, battery, and memory status plus quick
/// settings.
struct TopPanel: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    @Environment(\.dismissWindow) private var dismissWindow

    @Binding var isQuickSettingsPresented: Bool
    @Binding var isCommandPalettePresented: Bool
    @Binding var isManagementSidebarPresented: Bool

    private var sceneActions: SceneActions {
        SceneActions(openWindow: openWindow, dismissWindow: dismissWindow)
    }

    var body: some View {
        HStack(spacing: 12) {
            leftCluster
            Spacer(minLength: 24)
            rightCluster
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .glassEffect(.regular, in: Capsule())
    }

    private var leftCluster: some View {
        HStack(spacing: 10) {
            workspaceMenu

            Text(model.activeWindowTitle ?? "anix")
                .font(.subheadline.weight(.semibold))
                .lineLimit(1)
                .truncationMode(.middle)

            TimelineView(.periodic(from: .now, by: 60)) { context in
                Text(context.date, style: .time)
                    .font(.subheadline.monospacedDigit())
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: true, vertical: false)
            }
        }
    }

    private var workspaceMenu: some View {
        Menu {
            ForEach(model.workspaces) { workspace in
                Button {
                    sceneActions.apply(model.switchWorkspace(to: workspace.id))
                } label: {
                    if workspace.id == model.activeWorkspaceID {
                        Label(workspace.name, systemImage: "checkmark")
                    } else {
                        Text(workspace.name)
                    }
                }
            }
            Divider()
            Button("New Workspace", systemImage: "plus") {
                _ = model.createWorkspace(named: "Workspace \(model.workspaces.count + 1)")
            }
        } label: {
            Label(model.activeWorkspace?.name ?? "Workspace", systemImage: "square.grid.2x2")
                .font(.subheadline.weight(.medium))
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(maxWidth: 170, alignment: .leading)
        }
        .accessibilityLabel("Workspace switcher")
    }

    private var rightCluster: some View {
        HStack(spacing: 10) {
            Button {
                isManagementSidebarPresented = true
            } label: {
                Label(model.activeHost?.name ?? "Local", systemImage: "desktopcomputer")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .frame(maxWidth: 150, alignment: .leading)
                    .padding(.vertical, 6)
                    .contentShape(Rectangle())
            }
            .buttonStyle(PressableButtonStyle())
            .accessibilityLabel("Management")
            .accessibilityValue(model.activeHost?.name ?? "Local")
            .accessibilityIdentifier("managementSidebarButton")
            StatusChip(
                systemImage: model.systemStatus.networkAvailable ? "wifi" : "wifi.slash",
                text: model.systemStatus.networkAvailable ? "Online" : "Offline",
                accessibilityLabel: "Network"
            )
            StatusChip(
                systemImage: batterySymbol,
                text: batteryText,
                accessibilityLabel: "Battery"
            )
            StatusChip(
                systemImage: "memorychip",
                text: memoryText,
                accessibilityLabel: "Memory"
            )

            Button {
                isCommandPalettePresented = true
            } label: {
                Image(systemName: "magnifyingglass")
                    .font(.subheadline.weight(.semibold))
                    .frame(width: 28, height: 28)
            }
            .buttonStyle(PressableButtonStyle())
            .fixedSize(horizontal: true, vertical: false)
            .accessibilityLabel("Command palette")
            .accessibilityIdentifier("commandPaletteButton")

            Button {
                isQuickSettingsPresented = true
            } label: {
                Image(systemName: "gearshape")
                    .font(.subheadline.weight(.semibold))
                    .frame(width: 28, height: 28)
            }
            .buttonStyle(PressableButtonStyle())
            .fixedSize(horizontal: true, vertical: false)
            .accessibilityLabel("Quick settings")
        }
    }

    private var batterySymbol: String {
        guard let level = model.systemStatus.batteryLevel else { return "battery.0" }
        switch level {
        case ..<0.13: return "battery.0"
        case ..<0.38: return "battery.25"
        case ..<0.63: return "battery.50"
        case ..<0.88: return "battery.75"
        default: return "battery.100"
        }
    }

    private var batteryText: String {
        guard let level = model.systemStatus.batteryLevel else { return "--" }
        return "\(Int(level * 100))%"
    }

    private var memoryText: String {
        guard let bytes = model.systemStatus.memoryLimitBytes else { return "--" }
        return ByteCountFormatter.string(fromByteCount: Int64(bytes), countStyle: .memory)
    }
}

/// A compact, text-labeled status item. The accessibility label names the
/// category so the short visible text can stay terse.
struct StatusChip: View {
    let systemImage: String
    let text: String
    let accessibilityLabel: String

    var body: some View {
        Label(text, systemImage: systemImage)
            .font(.caption.weight(.medium))
            .foregroundStyle(.secondary)
            .lineLimit(1)
            .fixedSize(horizontal: true, vertical: false)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(accessibilityLabel)
            .accessibilityValue(text)
    }
}
