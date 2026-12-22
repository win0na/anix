import AnixShell
import SwiftUI

/// The iPad desktop scene: top panel, launcher surface, and dock.
struct DesktopScene: View {
    @Environment(\.openWindow) private var openWindow
    @Environment(\.dismissWindow) private var dismissWindow
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @Binding var isLauncherVisible: Bool
    @Binding var isQuickSettingsPresented: Bool
    @Binding var isHostManagerPresented: Bool
    @Binding var isFilesBrowserPresented: Bool
    @Binding var isTerminalPresented: Bool
    @Binding var isCommandPalettePresented: Bool
    @Binding var isManagementSidebarPresented: Bool

    private var sceneActions: SceneActions {
        SceneActions(openWindow: openWindow, dismissWindow: dismissWindow)
    }

    var body: some View {
        ZStack {
            DesktopBackground()

            VStack(spacing: 0) {
                TopPanel(
                    isQuickSettingsPresented: $isQuickSettingsPresented,
                    isCommandPalettePresented: $isCommandPalettePresented,
                    isManagementSidebarPresented: $isManagementSidebarPresented
                )
                .padding(.horizontal, 12)
                .padding(.top, 8)

                Spacer(minLength: 12)

                ZStack(alignment: .trailing) {
                    Group {
                        if isLauncherVisible {
                            LauncherOverview(
                                sceneActions: sceneActions,
                                isTerminalPresented: $isTerminalPresented
                            )
                            .transition(.opacity)
                        } else {
                            DesktopCanvas()
                        }
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)

                    if isManagementSidebarPresented {
                        ManagementSidebarOverlay(
                            isPresented: $isManagementSidebarPresented,
                            isHostManagerPresented: $isHostManagerPresented,
                            isQuickSettingsPresented: $isQuickSettingsPresented
                        )
                        .transition(.move(edge: .trailing).combined(with: .opacity))
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .clipped()

                Dock(
                    isLauncherVisible: $isLauncherVisible,
                    isHostManagerPresented: $isHostManagerPresented,
                    isFilesBrowserPresented: $isFilesBrowserPresented,
                    isTerminalPresented: $isTerminalPresented,
                    sceneActions: sceneActions
                )
                .padding(.horizontal, 12)
                .padding(.bottom, 8)
            }
        }
        .animation(
            reduceMotion ? nil : .snappy(duration: 0.28, extraBounce: 0),
            value: isManagementSidebarPresented
        )
        .animation(
            reduceMotion ? nil : .easeOut(duration: 0.2),
            value: isLauncherVisible
        )
    }
}

private struct DesktopBackground: View {
    var body: some View {
        Rectangle()
            .fill(.background)
            .overlay {
                LinearGradient(
                    colors: [Color.accentColor.opacity(0.10), .clear],
                    startPoint: .topLeading,
                    endPoint: .bottomTrailing
                )
            }
            .ignoresSafeArea()
    }
}

private struct DesktopCanvas: View {
    var body: some View {
        VStack(spacing: 8) {
            Image(systemName: "rectangle.on.rectangle")
                .font(.largeTitle)
                .foregroundStyle(.tertiary)
            Text("Desktop")
                .font(.headline)
                .foregroundStyle(.secondary)
            Text("Open the launcher from the dock to start an app.")
                .font(.subheadline)
                .foregroundStyle(.tertiary)
                .multilineTextAlignment(.center)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityElement(children: .combine)
    }
}
