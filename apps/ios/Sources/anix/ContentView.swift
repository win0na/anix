import AnixShell
import SwiftUI

/// Routes between the launch placeholder, the required wizard, and the shell.
struct ContentView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        Group {
            switch model.launchPhase {
            case .launching:
                LaunchPlaceholder()
            case .wizard:
                FirstRunWizard()
            case .desktop:
                DesktopRoot()
            }
        }
        .task {
            await model.handleAppear()
        }
    }
}

private struct LaunchPlaceholder: View {
    var body: some View {
        VStack(spacing: 14) {
            Image(systemName: "terminal")
                .font(.system(size: 46, weight: .semibold))
                .foregroundStyle(.tint)
            ProgressView()
            Text("Starting anix")
                .font(.headline)
            Text("Preparing this device.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(.background)
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(
        arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
    )
    ContentView()
        .environment(fixtures.makeModel())
}
#endif
