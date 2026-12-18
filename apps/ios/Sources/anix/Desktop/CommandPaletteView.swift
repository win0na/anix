import AnixShell
import SwiftUI

/// Searchable desktop command palette. It lists navigation surfaces, apps,
/// and workspaces, and dispatches the same model actions as the shell chrome.
struct CommandPaletteView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openWindow) private var openWindow
    @Environment(\.dismissWindow) private var dismissWindow

    @Binding var isLauncherVisible: Bool
    @Binding var isQuickSettingsPresented: Bool
    @Binding var isHostManagerPresented: Bool
    @Binding var isFilesBrowserPresented: Bool
    @Binding var isTerminalPresented: Bool
    @Binding var isSecretsPresented: Bool

    @State private var query = ""

    private var sceneActions: SceneActions {
        SceneActions(openWindow: openWindow, dismissWindow: dismissWindow)
    }

    private var results: [CommandPaletteEntry] {
        CommandPalette.filter(query, entries: entries)
    }

    private var entries: [CommandPaletteEntry] {
        CommandPalette.entries(
            apps: model.apps,
            workspaces: model.workspaces,
            activeWorkspaceID: model.activeWorkspaceID
        )
    }

    var body: some View {
        NavigationStack {
            List(results) { entry in
                Button {
                    perform(entry)
                } label: {
                    HStack(spacing: 12) {
                        Image(systemName: entry.systemImage)
                            .font(.body)
                            .foregroundStyle(.tint)
                            .frame(width: 24)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(entry.title)
                                .font(.body.weight(.medium))
                                .foregroundStyle(.primary)
                            if let subtitle = entry.subtitle {
                                Text(subtitle)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Spacer(minLength: 0)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("command.\(entry.id)")
            }
            .listStyle(.plain)
            .overlay {
                if results.isEmpty {
                    ContentUnavailableView {
                        Label("No Commands", systemImage: "magnifyingglass")
                    } description: {
                        Text("Try another name or keyword.")
                    }
                }
            }
            .searchable(
                text: $query,
                placement: .navigationBarDrawer(displayMode: .always),
                prompt: "Commands, apps, workspaces"
            )
            .navigationTitle("Command Palette")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func perform(_ entry: CommandPaletteEntry) {
        dismiss()
        switch entry.action {
        case .showLauncher:
            isLauncherVisible = true
        case .openFiles:
            isFilesBrowserPresented = true
        case .openTerminal:
            isTerminalPresented = true
        case .openHostHub:
            isHostManagerPresented = true
        case .openQuickSettings:
            isQuickSettingsPresented = true
        case .openSecrets:
            isSecretsPresented = true
        case .newWorkspace:
            _ = model.createWorkspace(named: "Workspace \(model.workspaces.count + 1)")
        case .switchWorkspace(let id):
            sceneActions.apply(model.switchWorkspace(to: id))
        case .launchApp(let appID):
            let app = model.apps.first { $0.id == appID }
            if let window = model.launchWindow(appID: appID, title: app?.name ?? appID) {
                sceneActions.open(window)
            }
        case .togglePin(let appID):
            model.togglePin(appID)
        }
    }
}
