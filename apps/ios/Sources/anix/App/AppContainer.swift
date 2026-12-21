import AnixShell
import Foundation
import UIKit

/// Builds the app model for the running process.
///
/// Debug builds honor the `-anix*` launch arguments and wire deterministic
/// fixtures through `FixtureContainer`. Everything else uses the unlinked
/// placeholders until the `anix-ios` framework supplies real services.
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

        return AppModel(
            runtime: UnlinkedRuntimeController(),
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
            runtimeSettings: UnavailableRuntimeSettingsService(),
            capabilities: UnavailableCapabilityProbe(),
            clipboard: SystemClipboardService(),
            notifications: SystemNotificationService(),
            widgetSnapshots: WidgetSnapshotStore(),
            widgetTimelineReloader: SystemWidgetTimelineReloader(),
            liveActivities: SystemLiveActivityService(),
            mediaSession: SystemMediaSessionService(),
            backgroundKeepAlive: SystemBackgroundKeepAliveService.shared,
            guestAudio: SystemGuestAudioService()
        )
    }
}
