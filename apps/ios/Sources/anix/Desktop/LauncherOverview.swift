import AnixShell
import SwiftUI
import UIKit

/// The desktop home surface.
///
/// Two panes on regular widths: workspace cards and the app grid on the left,
/// hosts, status, and build widgets on the right. Compact widths stack the
/// same content in one scroll view.
struct LauncherOverview: View {
    @Environment(AppModel.self) private var model
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    let sceneActions: SceneActions
    @Binding var isTerminalPresented: Bool

    @State private var query = ""
    @State private var renamingWorkspaceID: WorkspaceID?
    @State private var renameText = ""

    var body: some View {
        Group {
            if horizontalSizeClass == .regular {
                HStack(alignment: .top, spacing: 20) {
                    ScrollView {
                        appContent
                    }
                    ScrollView {
                        statusContent
                    }
                    .frame(width: 300)
                }
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 16) {
                        appContent
                        statusContent
                    }
                }
            }
        }
        .padding(.horizontal, 16)
        .alert("Rename Workspace", isPresented: renameBinding) {
            TextField("Name", text: $renameText)
            Button("Save") { saveRename() }
            Button("Cancel", role: .cancel) { renamingWorkspaceID = nil }
        }
    }

    // MARK: App pane

    private var appContent: some View {
        VStack(alignment: .leading, spacing: 16) {
            workspaceSection
            appGridSection
        }
        .padding(.vertical, 4)
    }

    private var workspaceSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 12) {
                sectionHeader("Workspaces", systemImage: "square.grid.2x2")
                Spacer(minLength: 8)
                Button {
                    isTerminalPresented = true
                } label: {
                    Label("Terminal", systemImage: "terminal")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .accessibilityLabel("Open terminal")
                .accessibilityIdentifier("launcher.openTerminal")
            }

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 10) {
                    ForEach(model.workspaces) { workspace in
                        WorkspaceCard(
                            workspace: workspace,
                            isActive: workspace.id == model.activeWorkspaceID,
                            onActivate: {
                                sceneActions.apply(model.switchWorkspace(to: workspace.id))
                            },
                            onRename: {
                                renameText = workspace.name
                                renamingWorkspaceID = workspace.id
                            },
                            onDelete: {
                                if let activation = model.deleteWorkspace(workspace.id) {
                                    sceneActions.apply(activation)
                                }
                            }
                        )
                    }

                    Button {
                        _ = model.createWorkspace(named: "Workspace \(model.workspaces.count + 1)")
                    } label: {
                        Image(systemName: "plus")
                            .font(.title3)
                            .frame(width: 44, height: 44)
                            .background(.quaternary, in: RoundedRectangle(cornerRadius: 14))
                    }
                    .buttonStyle(PressableButtonStyle())
                    .accessibilityLabel("New workspace")
                }
                .padding(.vertical, 2)
            }
        }
    }

    private var appGridSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 12) {
                sectionHeader("Apps", systemImage: "square.grid.3x3")
                Spacer(minLength: 12)
                TextField("Search apps", text: $query)
                    .textFieldStyle(.roundedBorder)
                    .submitLabel(.search)
                    .frame(maxWidth: 190)
            }

            LazyVGrid(
                columns: [GridItem(.adaptive(minimum: 88), spacing: 12)],
                spacing: 12
            ) {
                ForEach(filteredApps) { app in
                    AppTile(
                        app: app,
                        isRunning: model.runningAppIDs.contains(app.id),
                        onOpen: {
                            if let window = model.launchWindow(appID: app.id, title: app.name) {
                                sceneActions.open(window)
                            }
                        },
                        onTogglePin: {
                            model.togglePin(app.id)
                        }
                    )
                }
            }

            if filteredApps.isEmpty {
                Text("No apps match “\(query)”.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var filteredApps: [AppDescriptor] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return model.apps }
        return model.apps.filter { $0.name.localizedCaseInsensitiveContains(trimmed) }
    }

    // MARK: Status pane

    private var statusContent: some View {
        VStack(alignment: .leading, spacing: 12) {
            hostsWidget
            runtimeWidget
            buildWidget
        }
        .padding(.vertical, 4)
    }

    private var hostsWidget: some View {
        WidgetCard(title: "Hosts", systemImage: "server.rack") {
            if model.hostsState.isLoading {
                ProgressView()
                    .controlSize(.small)
            } else if let error = model.hostsState.errorMessage {
                VStack(alignment: .leading, spacing: 6) {
                    Text(error)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(4)
                    Button("Retry") {
                        Task { await model.refreshHosts() }
                    }
                    .font(.caption)
                }
            } else if model.hosts.isEmpty {
                Text("No hosts in the inventory yet.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                let visibleHosts = Array(model.hosts.prefix(5))
                ForEach(visibleHosts) { host in
                    HStack(spacing: 8) {
                        Circle()
                            .fill(host.status.indicatorColor)
                            .frame(width: 8, height: 8)
                        Text(host.name)
                            .font(.subheadline)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Spacer(minLength: 6)
                        Text(host.kind.displayName)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
                if model.hosts.count > visibleHosts.count {
                    Text(
                        "and \((model.hosts.count - visibleHosts.count).formatted()) more hosts"
                    )
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                }
            }
        }
    }

    private var runtimeWidget: some View {
        WidgetCard(title: "Runtime", systemImage: "bolt.horizontal") {
            HStack(spacing: 8) {
                Circle()
                    .fill(runtimeColor)
                    .frame(width: 8, height: 8)
                Text(model.runtimeState.displayName)
                    .font(.subheadline)
                    .lineLimit(1)
            }

            switch model.bootstrapState {
            case .running(let progress):
                ProgressView(value: progress.fraction) {
                    Text(progress.message)
                        .font(.caption)
                }
            case .failed(let message):
                VStack(alignment: .leading, spacing: 6) {
                    Text(message)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(4)
                    Button("Retry Bootstrap") {
                        Task { await model.retryBootstrap() }
                    }
                    .font(.caption)
                }
            case .idle, .complete:
                EmptyView()
            }

            Text(model.activeRepository?.displayName ?? "No active config repository")
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(2)
        }
    }

    private var buildWidget: some View {
        WidgetCard(title: "Builds", systemImage: "hammer") {
            Text("No active builds.")
                .font(.caption)
                .foregroundStyle(.secondary)
            Text("Local Nix builds appear here when the runtime is linked.")
                .font(.caption2)
                .foregroundStyle(.tertiary)
        }
    }

    private var runtimeColor: Color {
        switch model.runtimeState {
        case .running: .green
        case .starting, .stopping: .orange
        case .failed: .red
        case .stopped, .unavailable: .gray
        }
    }

    // MARK: Helpers

    private func sectionHeader(_ title: String, systemImage: String) -> some View {
        Label(title, systemImage: systemImage)
            .font(.headline)
    }

    private var renameBinding: Binding<Bool> {
        Binding(
            get: { renamingWorkspaceID != nil },
            set: { isPresented in
                if !isPresented {
                    renamingWorkspaceID = nil
                }
            }
        )
    }

    private func saveRename() {
        guard let id = renamingWorkspaceID else { return }
        model.renameWorkspace(id, to: renameText)
        renamingWorkspaceID = nil
    }
}

// MARK: - Components

struct WorkspaceCard: View {
    let workspace: Workspace
    let isActive: Bool
    let onActivate: () -> Void
    let onRename: () -> Void
    let onDelete: () -> Void

    var body: some View {
        Button(action: onActivate) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 4) {
                    Text(workspace.name)
                        .font(.subheadline.weight(.semibold))
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer(minLength: 4)
                    if isActive {
                        Image(systemName: "checkmark.circle.fill")
                            .foregroundStyle(.tint)
                    }
                }

                Text(windowCountText)
                    .font(.caption)
                    .foregroundStyle(.secondary)

                HStack(spacing: 4) {
                    ForEach(workspace.windows.prefix(4)) { window in
                        Image(systemName: "macwindow")
                            .font(.caption2)
                            .foregroundStyle(window.isActive ? .primary : .tertiary)
                    }
                }
            }
            .padding(10)
            .frame(width: 160, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: 14)
                    .fill(
                        isActive
                            ? Color.accentColor.opacity(0.16)
                            : Color(uiColor: .tertiarySystemFill)
                    )
            )
        }
        .buttonStyle(PressableButtonStyle())
        .accessibilityLabel("\(workspace.name), \(windowCountText)")
        .contextMenu {
            Button("Rename", systemImage: "pencil") { onRename() }
            Button("Delete", systemImage: "trash", role: .destructive) { onDelete() }
        }
    }

    private var windowCountText: String {
        let count = workspace.windows.count
        return count == 1 ? "1 window" : "\(count.formatted()) windows"
    }
}

struct AppTile: View {
    let app: AppDescriptor
    let isRunning: Bool
    let onOpen: () -> Void
    let onTogglePin: () -> Void

    var body: some View {
        Button(action: onOpen) {
            VStack(spacing: 6) {
                Image(systemName: app.systemImage)
                    .font(.title2)
                    .frame(width: 52, height: 52)
                    .background(.quaternary, in: RoundedRectangle(cornerRadius: 14))
                    .overlay(alignment: .bottomTrailing) {
                        if isRunning {
                            Circle()
                                .fill(.tint)
                                .frame(width: 8, height: 8)
                                .padding(4)
                        }
                    }
                Text(app.name)
                    .font(.caption)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
        }
        .buttonStyle(PressableButtonStyle())
        .accessibilityLabel(app.name)
        .accessibilityValue(isRunning ? "Running" : "Not running")
        .contextMenu {
            Button(
                app.isPinned ? "Unpin from Dock" : "Pin to Dock",
                systemImage: app.isPinned ? "pin.slash" : "pin"
            ) {
                onTogglePin()
            }
        }
    }
}

struct WidgetCard<Content: View>: View {
    let title: String
    let systemImage: String
    let content: Content

    init(
        title: String,
        systemImage: String,
        @ViewBuilder content: () -> Content
    ) {
        self.title = title
        self.systemImage = systemImage
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(title, systemImage: systemImage)
                .font(.subheadline.weight(.semibold))
            content
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16))
    }
}

extension HostStatus {
    /// Indicator color for host lists. Kept in the app target so the model
    /// layer stays free of SwiftUI.
    var indicatorColor: Color {
        switch self {
        case .online: .green
        case .offline: .gray
        case .unknown: .orange
        }
    }
}
