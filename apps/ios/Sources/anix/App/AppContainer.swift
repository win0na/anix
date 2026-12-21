import AnixCore
import AnixShell
import Foundation
import UIKit

/// Builds the app model for the running process.
///
/// Debug builds honor the `-anix*` launch arguments and wire deterministic
/// fixtures through `FixtureContainer`. Other builds wire the real guest
/// runtime, audio transport, runtime settings store, and capability probe,
/// and use unlinked placeholders for services whose FFI bridges are not
/// implemented yet (bootstrap, secrets, sync, and inventory).
@MainActor
enum AppContainer {
    static func makeModel(
        arguments: [String] = ProcessInfo.processInfo.arguments
    ) -> AppModel {
        #if DEBUG
        let fixtures = FixtureContainer(arguments: arguments)
        if fixtures.options.useFixtures {
            return fixtures.makeModel()
        }
        #endif

        let router = SessionAudioTransportRouter()
        let runtime = SystemRuntimeController(router: router)
        return AppModel(
            runtime: runtime,
            bootstrap: UnlinkedBootstrapService(),
            secrets: UnlinkedSecretsBroker(),
            configRepository: UnlinkedConfigRepositoryStore(),
            inventory: UnlinkedHostInventoryLoader(),
            clock: SystemClock(),
            biometrics: UnlinkedBiometricAuthorizer(),
            deviceKind: UIDevice.current.userInterfaceIdiom == .phone ? .phone : .pad,
            fileBrowser: UnavailableFileBrowserService(),
            terminal: UnavailableTerminalService(),
            hostHub: UnavailableHostHubService(),
            runtimeSettings: SystemRuntimeSettingsService(),
            capabilities: SystemCapabilityProbe(),
            clipboard: SystemClipboardService(),
            notifications: SystemNotificationService(),
            widgetSnapshots: WidgetSnapshotStore(),
            widgetTimelineReloader: SystemWidgetTimelineReloader(),
            liveActivities: SystemLiveActivityService(),
            mediaSession: SystemMediaSessionService(),
            backgroundKeepAlive: SystemBackgroundKeepAliveService.shared,
            guestAudio: SystemGuestAudioService(),
            guestAudioTransport: router
        )
    }
}
