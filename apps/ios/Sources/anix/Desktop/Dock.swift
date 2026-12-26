import AnixShell
import SwiftUI

/// The desktop dock: pinned apps with running indicators plus the fixed
/// terminal, Files, launcher, and host manager entries.
struct Dock: View {
    @Environment(AppModel.self) private var model

    @Binding var isLauncherVisible: Bool
    @Binding var isHostManagerPresented: Bool
    @Binding var isFilesBrowserPresented: Bool
    @Binding var isTerminalPresented: Bool
    let sceneActions: SceneActions

    var body: some View {
        HStack(spacing: 4) {
            ForEach(model.pinnedApps) { app in
                DockButton(
                    title: app.name,
                    systemImage: app.systemImage,
                    isRunning: model.runningAppIDs.contains(app.id)
                ) {
                    launch(appID: app.id, title: app.name)
                }
            }

            if !model.pinnedApps.isEmpty {
                Divider()
                    .frame(height: 30)
                    .padding(.horizontal, 4)
            }

            DockButton(
                title: "Terminal",
                systemImage: "terminal",
                isRunning: isTerminalPresented || model.runningAppIDs.contains("terminal")
            ) {
                isTerminalPresented = true
            }

            DockButton(
                title: "Files",
                systemImage: "folder",
                isRunning: isFilesBrowserPresented
            ) {
                isFilesBrowserPresented = true
            }

            DockButton(
                title: "Launcher",
                systemImage: "square.grid.2x2",
                isRunning: isLauncherVisible
            ) {
                isLauncherVisible.toggle()
            }

            DockButton(
                title: "Hosts",
                systemImage: "server.rack",
                isRunning: false
            ) {
                isHostManagerPresented = true
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .glassEffect(.regular, in: Capsule())
    }

    private func launch(appID: String, title: String) {
        if let window = model.launchWindow(appID: appID, title: title) {
            sceneActions.open(window)
        }
    }
}

struct DockButton: View {
    let title: String
    let systemImage: String
    let isRunning: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(spacing: 3) {
                Image(systemName: systemImage)
                    .font(.title3)
                    .frame(width: 34, height: 28)
                Circle()
                    .fill(isRunning ? Color.accentColor : .clear)
                    .frame(width: 4, height: 4)
            }
            .frame(minWidth: 44, minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(PressableButtonStyle())
        .accessibilityLabel(title)
        .accessibilityValue(isRunning ? "Running" : "Not running")
    }
}
