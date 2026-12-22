import AnixShell
import SwiftUI
import UIKit

/// Chooses the desktop shell or the compact hub launcher.
///
/// The compact hub is the plan's fallback for iPhone and low-memory devices.
/// The horizontal size class covers iPad Split View and iPhone portrait; the
/// idiom covers iPhone landscape, where the width class can be regular. A
/// runtime memory-pressure signal joins this decision once `anix-ios`
/// exposes one.
struct DesktopRoot: View {
    @Environment(AppModel.self) private var model
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.openWindow) private var openWindow
    @Environment(\.dismissWindow) private var dismissWindow

    @State private var isLauncherVisible = true
    @State private var isQuickSettingsPresented = false
    @State private var isHostManagerPresented = false
    @State private var isFilesBrowserPresented = false
    @State private var isTerminalPresented = false
    @State private var isCommandPalettePresented = false
    @State private var isSecretsPresented = false
    @State private var isManagementSidebarPresented = false
    @State private var intentRouter = AppIntentRouter.shared

    var body: some View {
        Group {
            if usesCompactHub {
                HubLauncher(
                    isQuickSettingsPresented: $isQuickSettingsPresented,
                    isHostManagerPresented: $isHostManagerPresented,
                    isFilesBrowserPresented: $isFilesBrowserPresented,
                    isTerminalPresented: $isTerminalPresented,
                    isCommandPalettePresented: $isCommandPalettePresented,
                    isManagementSidebarPresented: $isManagementSidebarPresented
                )
            } else {
                DesktopScene(
                    isLauncherVisible: $isLauncherVisible,
                    isQuickSettingsPresented: $isQuickSettingsPresented,
                    isHostManagerPresented: $isHostManagerPresented,
                    isFilesBrowserPresented: $isFilesBrowserPresented,
                    isTerminalPresented: $isTerminalPresented,
                    isCommandPalettePresented: $isCommandPalettePresented,
                    isManagementSidebarPresented: $isManagementSidebarPresented
                )
            }
        }
        .task {
            applyPendingIntentIfNeeded()
        }
        .onChange(of: intentRouter.pendingRequest) { _, _ in
            applyPendingIntentIfNeeded()
        }
        .alert(
            "Link Not Supported",
            isPresented: Binding(
                get: { intentRouter.urlError != nil },
                set: { isPresented in
                    if !isPresented {
                        intentRouter.dismissURLError()
                    }
                }
            )
        ) {
            Button("OK", role: .cancel) {
                intentRouter.dismissURLError()
            }
        } message: {
            Text(intentRouter.urlError ?? "")
        }
        .onChange(of: scenePhase) { _, phase in
            Task {
                await model.updateScenePhase(AppLifecyclePhase(phase), for: SceneID.desktop)
            }
        }
        .onDisappear {
            Task {
                await model.sceneDidDisconnect(SceneID.desktop)
            }
        }
        .focusedSceneValue(\.shellCommandActions, shellCommandActions)
        .sheet(isPresented: $isQuickSettingsPresented) {
            QuickSettingsView()
                .environment(model)
        }
        .sheet(
            isPresented: $isHostManagerPresented,
            onDismiss: {
                model.pendingHostManagerHostID = nil
                model.pendingHostManagerHostName = nil
            }
        ) {
            HostManagerView(service: model.hostHub)
                .environment(model)
        }
        .sheet(isPresented: $isFilesBrowserPresented) {
            FilesBrowserView(service: model.fileBrowser)
        }
        .sheet(isPresented: $isTerminalPresented) {
            TerminalTabsView(service: model.terminal)
        }
        .sheet(isPresented: $isSecretsPresented) {
            NavigationStack {
                SecretsView()
                    .environment(model)
            }
        }
        .sheet(isPresented: $isCommandPalettePresented) {
            CommandPaletteView(
                isLauncherVisible: $isLauncherVisible,
                isQuickSettingsPresented: $isQuickSettingsPresented,
                isHostManagerPresented: $isHostManagerPresented,
                isFilesBrowserPresented: $isFilesBrowserPresented,
                isTerminalPresented: $isTerminalPresented,
                isSecretsPresented: $isSecretsPresented
            )
            .environment(model)
        }
    }

    private func applyPendingIntentIfNeeded() {
        guard let request = intentRouter.consume() else { return }
        switch request {
        case .openHost(let name):
            model.pendingHostManagerHostID = nil
            model.pendingHostManagerHostName = name
            isHostManagerPresented = true
        case .openHosts:
            model.pendingHostManagerHostID = nil
            model.pendingHostManagerHostName = nil
            isHostManagerPresented = true
        case .openFiles:
            isFilesBrowserPresented = true
        case .openTerminal:
            isTerminalPresented = true
        case .openSecrets:
            isSecretsPresented = true
        case .openQuickSettings:
            isQuickSettingsPresented = true
        case .openCommandPalette:
            isCommandPalettePresented = true
        }
    }

    private var usesCompactHub: Bool {
        UIDevice.current.userInterfaceIdiom == .phone || horizontalSizeClass == .compact
    }

    private var sceneActions: SceneActions {
        SceneActions(openWindow: openWindow, dismissWindow: dismissWindow)
    }

    private var shellCommandActions: ShellCommandActions {
        ShellCommandActions(
            showLauncher: { isLauncherVisible = true },
            openFiles: { isFilesBrowserPresented = true },
            openTerminal: { isTerminalPresented = true },
            openHostHub: { isHostManagerPresented = true },
            openQuickSettings: { isQuickSettingsPresented = true },
            openSecrets: { isSecretsPresented = true },
            openCommandPalette: { isCommandPalettePresented = true },
            newWorkspace: {
                let id = model.createWorkspace(named: "Workspace \(model.workspaces.count + 1)")
                sceneActions.apply(model.switchWorkspace(to: id))
            },
            nextWorkspace: { switchAdjacentWorkspace(offset: 1) },
            previousWorkspace: { switchAdjacentWorkspace(offset: -1) }
        )
    }

    private func switchAdjacentWorkspace(offset: Int) {
        guard let id = WorkspaceNavigation.adjacentID(
            in: model.workspaces,
            activeID: model.activeWorkspaceID,
            offset: offset
        ) else {
            return
        }
        sceneActions.apply(model.switchWorkspace(to: id))
    }
}
