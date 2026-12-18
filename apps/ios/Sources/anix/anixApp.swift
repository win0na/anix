import AnixShell
import SwiftUI

@main
struct AnixApp: App {
    @State private var model = AppContainer.makeModel()

    var body: some Scene {
        WindowGroup(id: SceneID.desktop) {
            ContentView()
                .environment(model)
        }
        .commands {
            ShellCommands()
        }

        WindowGroup(id: SceneID.guestWindow, for: GuestWindowID.self) { windowID in
            GuestWindowScene(windowID: windowID)
                .environment(model)
        }
    }
}
