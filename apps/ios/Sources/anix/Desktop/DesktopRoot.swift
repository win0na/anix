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

    @State private var isLauncherVisible = true
    @State private var isQuickSettingsPresented = false
    @State private var isHostManagerPresented = false
    @State private var isFilesBrowserPresented = false
    @State private var isTerminalPresented = false
    @State private var isCommandPalettePresented = false

    var body: some View {
        Group {
            if usesCompactHub {
                HubLauncher(
                    isQuickSettingsPresented: $isQuickSettingsPresented,
                    isHostManagerPresented: $isHostManagerPresented,
                    isFilesBrowserPresented: $isFilesBrowserPresented,
                    isTerminalPresented: $isTerminalPresented
                )
            } else {
                DesktopScene(
                    isLauncherVisible: $isLauncherVisible,
                    isQuickSettingsPresented: $isQuickSettingsPresented,
                    isHostManagerPresented: $isHostManagerPresented,
                    isFilesBrowserPresented: $isFilesBrowserPresented,
                    isTerminalPresented: $isTerminalPresented,
                    isCommandPalettePresented: $isCommandPalettePresented
                )
            }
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
        .sheet(isPresented: $isQuickSettingsPresented) {
            QuickSettingsView()
                .environment(model)
        }
        .sheet(isPresented: $isHostManagerPresented) {
            HostManagerView(service: model.hostHub)
                .environment(model)
        }
        .sheet(isPresented: $isFilesBrowserPresented) {
            FilesBrowserView(service: model.fileBrowser)
        }
        .sheet(isPresented: $isTerminalPresented) {
            TerminalTabsView(service: model.terminal)
        }
        .sheet(isPresented: $isCommandPalettePresented) {
            CommandPaletteView(
                isLauncherVisible: $isLauncherVisible,
                isQuickSettingsPresented: $isQuickSettingsPresented,
                isHostManagerPresented: $isHostManagerPresented,
                isFilesBrowserPresented: $isFilesBrowserPresented,
                isTerminalPresented: $isTerminalPresented
            )
            .environment(model)
        }
    }

    private var usesCompactHub: Bool {
        UIDevice.current.userInterfaceIdiom == .phone || horizontalSizeClass == .compact
    }
}
