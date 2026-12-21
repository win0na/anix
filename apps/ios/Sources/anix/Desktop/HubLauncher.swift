import AnixShell
import SwiftUI

/// The compact fallback for iPhone and low-memory devices.
///
/// It replaces the top panel and dock with a single-window list of hosts,
/// apps, and workspaces. Launching a guest app opens its scene full screen
/// with no dock or top panel.
struct HubLauncher: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    @Environment(\.dismissWindow) private var dismissWindow
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @Binding var isQuickSettingsPresented: Bool
    @Binding var isHostManagerPresented: Bool
    @Binding var isFilesBrowserPresented: Bool
    @Binding var isTerminalPresented: Bool
    @Binding var isCommandPalettePresented: Bool
    @Binding var isManagementSidebarPresented: Bool

    var body: some View {
        ZStack(alignment: .trailing) {
            NavigationStack {
                List {
                    workspaceSection
                    windowsSection
                    hostsSection
                    runtimeSection
                }
                .navigationTitle("anix")
                .toolbar {
                    ToolbarItemGroup(placement: .topBarLeading) {
                        Button("Terminal", systemImage: "terminal") {
                            isTerminalPresented = true
                        }
                        Button("Files", systemImage: "folder") {
                            isFilesBrowserPresented = true
                        }
                    }
                    ToolbarItemGroup(placement: .topBarTrailing) {
                        Button {
                            isCommandPalettePresented = true
                        } label: {
                            Image(systemName: "magnifyingglass")
                        }
                        .accessibilityLabel("Command palette")
                        .accessibilityIdentifier("commandPaletteButton")

                        Menu {
                            Button("Management", systemImage: "sidebar.right") {
                                isManagementSidebarPresented = true
                            }
                            Button("Quick Settings", systemImage: "gearshape") {
                                isQuickSettingsPresented = true
                            }
                            .accessibilityIdentifier("compactMenuQuickSettings")
                            Button("Host Manager", systemImage: "server.rack") {
                                isHostManagerPresented = true
                            }
                        } label: {
                            Image(systemName: "ellipsis.circle")
                        }
                        .accessibilityLabel("More")
                    }
                }
            }

            if isManagementSidebarPresented {
                ManagementSidebarOverlay(
                    isPresented: $isManagementSidebarPresented,
                    isHostManagerPresented: $isHostManagerPresented,
                    isQuickSettingsPresented: $isQuickSettingsPresented
                )
                .ignoresSafeArea()
                .transition(.move(edge: .trailing).combined(with: .opacity))
            }
        }
        .animation(
            reduceMotion ? nil : .snappy(duration: 0.28, extraBounce: 0),
            value: isManagementSidebarPresented
        )
    }

    private var workspaceSection: some View {
        Section("Workspaces") {
            ForEach(model.workspaces) { workspace in
                Button {
                    apply(model.switchWorkspace(to: workspace.id))
                } label: {
                    HStack(spacing: 10) {
                        Image(systemName: "square.grid.2x2")
                            .foregroundStyle(.secondary)
                        Text(workspace.name)
                            .foregroundStyle(.primary)
                            .lineLimit(2)
                            .truncationMode(.middle)
                        Spacer()
                        Text("\(workspace.windows.count.formatted())")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                        if workspace.id == model.activeWorkspaceID {
                            Image(systemName: "checkmark.circle.fill")
                                .foregroundStyle(.tint)
                        }
                    }
                }
            }

            Button("New Workspace", systemImage: "plus") {
                _ = model.createWorkspace(named: "Workspace \(model.workspaces.count + 1)")
            }
        }
    }

    private var windowsSection: some View {
        Section("Windows") {
            let windows = model.activeWorkspace?.windows ?? []
            if windows.isEmpty {
                Text("No windows in this workspace.")
                    .foregroundStyle(.secondary)
            } else {
                ForEach(windows) { window in
                    Button {
                        openWindow(id: SceneID.guestWindow, value: window.id)
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: "macwindow")
                                .foregroundStyle(.secondary)
                            Text(window.title)
                                .foregroundStyle(.primary)
                                .lineLimit(2)
                                .truncationMode(.middle)
                            Spacer()
                            if !window.isRunning {
                                Text("Stopped")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }
                        }
                    }
                    .swipeActions {
                        Button("Close", systemImage: "xmark", role: .destructive) {
                            dismissWindow(id: SceneID.guestWindow, value: window.id)
                            model.closeWindow(window.id)
                        }
                    }
                }
            }
        }
    }

    private var hostsSection: some View {
        Section("Hosts") {
            if model.hosts.isEmpty {
                Text("No hosts in the inventory yet.")
                    .foregroundStyle(.secondary)
            } else {
                ForEach(model.hosts) { host in
                    HStack(spacing: 10) {
                        Circle()
                            .fill(host.status.indicatorColor)
                            .frame(width: 8, height: 8)
                        Text(host.name)
                            .lineLimit(2)
                            .truncationMode(.middle)
                        Spacer()
                        Text(host.status.displayName)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
            }
            Button("Refresh", systemImage: "arrow.clockwise") {
                Task { await model.refreshHosts() }
            }
        }
    }

    private var runtimeSection: some View {
        Section("Runtime") {
            LabeledContent("State", value: model.runtimeState.displayName)

            switch model.bootstrapState {
            case .running(let progress):
                ProgressView(value: progress.fraction) {
                    Text(progress.message)
                        .lineLimit(2)
                }
            case .failed(let message):
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(4)
                Button("Retry Bootstrap") {
                    Task { await model.retryBootstrap() }
                }
            case .idle, .complete:
                EmptyView()
            }

            Button("Quick Settings", systemImage: "gearshape") {
                isQuickSettingsPresented = true
            }
            Button("Host Manager", systemImage: "server.rack") {
                isHostManagerPresented = true
            }
        }
    }

    private func apply(_ activation: SceneActivation) {
        for window in activation.open {
            openWindow(id: SceneID.guestWindow, value: window)
        }
        for window in activation.dismiss {
            dismissWindow(id: SceneID.guestWindow, value: window)
        }
    }
}
