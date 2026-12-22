import AnixShell
import SwiftUI

@main
struct AnixApp: App {
    @UIApplicationDelegateAdaptor(AnixAppDelegate.self) private var appDelegate
    @State private var model = AppContainer.makeModel()

    var body: some Scene {
        WindowGroup(id: SceneID.desktop) {
            ContentView()
                .environment(model)
                .onOpenURL { url in
                    _ = AppIntentRouter.shared.openURL(url)
                }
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
