import AnixShell
import SwiftUI

/// One guest app window scene with a minimal title bar.
///
/// The scene value is a `GuestWindowID`; `WindowGroup(for:)` restores it after
/// relaunch and `AppModel.adoptRestoredWindow` reconciles it with the workspace
/// model. Closing the scene from the title bar also removes the window from its
/// workspace. A system-initiated dismissal (or a workspace switch) leaves the
/// window in the workspace so it can be reopened.
struct GuestWindowScene: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismissWindow) private var dismissWindow
    @Environment(\.scenePhase) private var scenePhase

    @Binding var windowID: GuestWindowID?

    var body: some View {
        VStack(spacing: 0) {
            titleBar
            Divider()
            surface
        }
        .background(.background)
        .task {
            if let windowID {
                model.adoptRestoredWindow(windowID)
            }
        }
        .onChange(of: scenePhase) { _, phase in
            Task {
                await model.updateScenePhase(
                    AppLifecyclePhase(phase),
                    for: sceneIdentifier
                )
            }
        }
        .onDisappear {
            Task {
                await model.sceneDidDisconnect(sceneIdentifier)
            }
        }
    }

    private var window: GuestWindow? {
        if let windowID {
            return model.window(windowID)
        }
        return nil
    }

    private var sceneIdentifier: String {
        if let windowID {
            return "guest-window-\(windowID.rawValue.uuidString)"
        }
        return "guest-window-unbound"
    }

    private var titleBar: some View {
        HStack(spacing: 8) {
            Image(systemName: "macwindow")
                .foregroundStyle(.secondary)
            Text(window?.title ?? "Guest Window")
                .font(.headline)
                .lineLimit(1)
            Spacer(minLength: 8)
            Button {
                if let windowID {
                    model.closeWindow(windowID)
                }
                dismissWindow()
            } label: {
                Image(systemName: "xmark")
                    .font(.subheadline.weight(.semibold))
                    .frame(width: 28, height: 28)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Close window")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.bar)
    }

    private var surface: some View {
        Group {
            if let window {
                VStack(spacing: 12) {
                    Image(systemName: window.isRunning ? "display" : "pause.circle")
                        .font(.system(size: 44))
                        .foregroundStyle(.tertiary)
                    Text(window.isRunning ? "Guest Surface" : "Guest Stopped")
                        .font(.headline)
                    Text("The \(window.appID) surface attaches here when the anix runtime is linked.")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                }
            } else {
                ContentUnavailableView(
                    "Window Closed",
                    systemImage: "macwindow",
                    description: Text("This guest window is no longer in a workspace.")
                )
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding()
    }
}
