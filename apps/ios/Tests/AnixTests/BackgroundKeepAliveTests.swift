#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
private final class BackgroundKeepAliveEventRecorder {
    var events: [BackgroundKeepAliveEvent] = []
}

private struct BackgroundKeepAliveUnavailableProbe: CapabilityProbing {
    func probe() async -> [CapabilityKind: CapabilityStatus] {
        [.backgroundKeepAlive: .unavailable(reason: "Requires developer signing.")]
    }
}

@MainActor
@Suite("Background keep alive")
struct BackgroundKeepAliveTests {
    private static let fixedDate = Date(timeIntervalSince1970: 1_800_000_000)

    private func makeModel(
        settings: RuntimeSettings = RuntimeSettings(keepAliveMode: .allowedBackground),
        capabilities: any CapabilityProbing = FixtureCapabilityProbe(profile: .developerSigned),
        keepAlive: FixtureBackgroundKeepAliveService = FixtureBackgroundKeepAliveService()
    ) async -> (
        model: AppModel,
        runtime: FixtureRuntimeController,
        keepAlive: FixtureBackgroundKeepAliveService
    ) {
        let runtime = FixtureRuntimeController()
        let model = AppModel(
            runtime: runtime,
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(now: Self.fixedDate),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true,
            runtimeSettings: FixtureRuntimeSettingsService(settings: settings),
            capabilities: capabilities,
            backgroundKeepAlive: keepAlive
        )
        await model.refreshRuntimeStatus()
        return (model, runtime, keepAlive)
    }

    @Test func policyAllowsOnlyAvailableRunningAllowedBackground() {
        let allowed = RuntimeSettings(keepAliveMode: .allowedBackground)
        let running = RuntimeState.running
        let available = CapabilityStatus.available

        #expect(BackgroundKeepAlivePolicy.shouldStartContinuedProcessing(
            settings: allowed,
            capability: available,
            runtimeState: running
        ))
        #expect(!BackgroundKeepAlivePolicy.shouldStartContinuedProcessing(
            settings: RuntimeSettings(keepAliveMode: .pausedOnSuspend),
            capability: available,
            runtimeState: running
        ))
        #expect(!BackgroundKeepAlivePolicy.shouldStartContinuedProcessing(
            settings: RuntimeSettings(keepAliveMode: .optInAudio),
            capability: available,
            runtimeState: running
        ))
        #expect(!BackgroundKeepAlivePolicy.shouldStartContinuedProcessing(
            settings: allowed,
            capability: .degraded(fallback: "Paused on Suspend"),
            runtimeState: running
        ))
        #expect(!BackgroundKeepAlivePolicy.shouldStartContinuedProcessing(
            settings: allowed,
            capability: .unavailable(reason: "Not signed"),
            runtimeState: running
        ))
        #expect(!BackgroundKeepAlivePolicy.shouldStartContinuedProcessing(
            settings: allowed,
            capability: available,
            runtimeState: .stopped
        ))
        #expect(!BackgroundKeepAlivePolicy.shouldStartContinuedProcessing(
            settings: allowed,
            capability: available,
            runtimeState: .unavailable
        ))
        #expect(!BackgroundKeepAlivePolicy.shouldStartContinuedProcessing(
            settings: allowed,
            capability: available,
            runtimeState: .failed("boom")
        ))
    }

    @Test func phaseDisplayNamesAndErrorMessage() {
        #expect(BackgroundKeepAlivePhase.inactive.displayName == "Inactive")
        #expect(BackgroundKeepAlivePhase.active.displayName == "Active")
        #expect(BackgroundKeepAlivePhase.expired.displayName == "Expired")
        #expect(BackgroundKeepAlivePhase.failed("No budget").displayName == "Failed")
        #expect(BackgroundKeepAlivePhase.failed("No budget").errorMessage == "No budget")
        #expect(BackgroundKeepAlivePhase.inactive.errorMessage == nil)
        #expect(BackgroundKeepAlivePhase.active.errorMessage == nil)
        #expect(BackgroundKeepAlivePhase.expired.errorMessage == nil)
    }

    @Test func unavailableServiceRejectsStartAndIgnoresStop() async {
        let service = UnavailableBackgroundKeepAliveService()
        service.setEventHandler { _ in }
        await #expect(throws: AnixServiceError("Background keepalive is unavailable in this build.")) {
            try await service.start(
                title: BackgroundKeepAlivePolicy.continuedProcessingTitle,
                subtitle: BackgroundKeepAlivePolicy.continuedProcessingSubtitle
            )
        }
        await service.stop(success: true)
    }

    @Test func fixtureServiceTracksStartStopAndExpiration() async throws {
        let service = FixtureBackgroundKeepAliveService()
        let recorder = BackgroundKeepAliveEventRecorder()
        service.setEventHandler { event in
            recorder.events.append(event)
        }

        try await service.start(
            title: BackgroundKeepAlivePolicy.continuedProcessingTitle,
            subtitle: BackgroundKeepAlivePolicy.continuedProcessingSubtitle
        )
        #expect(service.startCount == 1)
        #expect(service.isActive)
        #expect(service.lastTitle == "anix runtime")
        #expect(service.lastSubtitle == "Guest runtime continues in the background")

        await service.simulateExpiration()
        #expect(!service.isActive)
        #expect(recorder.events == [.expired])

        await service.stop(success: true)
        #expect(service.stopCount == 1)
        #expect(service.stopSuccessValues == [true])
        #expect(!service.isActive)
    }

    @Test func fixtureServiceCanFailStart() async {
        let service = FixtureBackgroundKeepAliveService()
        service.startError = AnixServiceError("No background budget.")
        await #expect(throws: AnixServiceError("No background budget.")) {
            try await service.start(
                title: BackgroundKeepAlivePolicy.continuedProcessingTitle,
                subtitle: BackgroundKeepAlivePolicy.continuedProcessingSubtitle
            )
        }
        #expect(service.startCount == 1)
        #expect(!service.isActive)
    }

    @Test func appModelStartsContinuedProcessingInForeground() async {
        let (model, runtime, keepAlive) = await makeModel()

        await model.handleAppear()

        #expect(model.runtimeState == .running)
        #expect(model.backgroundKeepAlivePhase == .active)
        #expect(model.backgroundKeepAliveError == nil)
        #expect(keepAlive.startCount == 1)
        #expect(keepAlive.isActive)
        #expect(keepAlive.lastTitle == "anix runtime")
        #expect(keepAlive.lastSubtitle == "Guest runtime continues in the background")

        await model.updateScenePhase(.active, for: "desktop")
        await model.refreshBackgroundKeepAlive()
        #expect(keepAlive.startCount == 1)
        let preparations = await runtime.backgroundPreparations
        #expect(preparations == 0)
    }

    @Test func activeKeepAliveSkipsBackgroundCheckpoint() async {
        let (model, runtime, keepAlive) = await makeModel()
        await model.updateScenePhase(.active, for: "desktop")
        #expect(model.backgroundKeepAlivePhase == .active)
        #expect(keepAlive.isActive)

        await model.updateScenePhase(.background, for: "desktop")

        let preparations = await runtime.backgroundPreparations
        #expect(preparations == 0)
        #expect(model.lastCheckpointAt == nil)
        #expect(!model.fileLocksReleased)
        #expect(model.backgroundKeepAlivePhase == .active)
        #expect(keepAlive.isActive)
    }

    @Test func expiryWhileBackgroundCheckpointsAndForegroundResumes() async {
        let (model, runtime, keepAlive) = await makeModel()
        await model.updateScenePhase(.active, for: "desktop")
        await model.updateScenePhase(.background, for: "desktop")
        var preparations = await runtime.backgroundPreparations
        #expect(preparations == 0)
        #expect(!model.fileLocksReleased)

        await keepAlive.simulateExpiration()

        #expect(model.backgroundKeepAlivePhase == .expired)
        #expect(!keepAlive.isActive)
        preparations = await runtime.backgroundPreparations
        #expect(preparations == 1)
        #expect(model.lastCheckpointAt == Self.fixedDate)
        #expect(model.fileLocksReleased)

        await model.updateScenePhase(.active, for: "desktop")

        let resumptions = await runtime.backgroundResumptions
        #expect(resumptions == 1)
        #expect(!model.fileLocksReleased)
        #expect(model.backgroundKeepAlivePhase == .active)
        #expect(keepAlive.startCount == 2)
        #expect(keepAlive.isActive)
    }

    @Test func startFailureIsRecordedWithoutBlockingBackgroundCheckpoint() async {
        let keepAlive = FixtureBackgroundKeepAliveService()
        keepAlive.startError = AnixServiceError("Continued processing is not permitted.")
        let (model, runtime, _) = await makeModel(keepAlive: keepAlive)

        await model.updateScenePhase(.active, for: "desktop")

        #expect(model.backgroundKeepAlivePhase == .failed("Continued processing is not permitted."))
        #expect(model.backgroundKeepAliveError == "Continued processing is not permitted.")
        #expect(keepAlive.startCount == 1)
        #expect(!keepAlive.isActive)

        await model.updateScenePhase(.background, for: "desktop")

        let preparations = await runtime.backgroundPreparations
        #expect(preparations == 1)
        #expect(model.fileLocksReleased)
        #expect(model.lastCheckpointAt == Self.fixedDate)
        #expect(model.backgroundKeepAlivePhase == .failed("Continued processing is not permitted."))
    }

    @Test func stoppingRuntimeStopsContinuedProcessing() async {
        let (model, runtime, keepAlive) = await makeModel()
        await model.updateScenePhase(.active, for: "desktop")
        #expect(keepAlive.isActive)

        await model.stopRuntime()

        #expect(model.runtimeState == .stopped)
        #expect(model.backgroundKeepAlivePhase == .inactive)
        #expect(!keepAlive.isActive)
        #expect(keepAlive.stopCount == 1)
        #expect(keepAlive.stopSuccessValues == [true])
        let stops = await runtime.stopCount
        #expect(stops == 1)
    }

    @Test func resettingRuntimeStopsContinuedProcessing() async {
        let (model, runtime, keepAlive) = await makeModel()
        await model.updateScenePhase(.active, for: "desktop")
        #expect(keepAlive.isActive)

        _ = await model.resetRuntime()

        #expect(model.runtimeState == .stopped)
        #expect(model.backgroundKeepAlivePhase == .inactive)
        #expect(keepAlive.stopCount == 1)
        #expect(keepAlive.stopSuccessValues == [true])
        let resets = await runtime.resetCount
        #expect(resets == 1)
    }

    @Test func foregroundRefreshDoesNotStartWhenModePaused() async {
        let (model, runtime, keepAlive) = await makeModel(
            settings: RuntimeSettings(keepAliveMode: .pausedOnSuspend)
        )

        await model.updateScenePhase(.active, for: "desktop")

        #expect(model.backgroundKeepAlivePhase == .inactive)
        #expect(keepAlive.startCount == 0)
        #expect(!keepAlive.isActive)

        await model.updateScenePhase(.background, for: "desktop")

        let preparations = await runtime.backgroundPreparations
        #expect(preparations == 1)
        #expect(model.fileLocksReleased)
        #expect(model.lastCheckpointAt == Self.fixedDate)
    }

    @Test func foregroundRefreshDoesNotStartWhenCapabilityUnavailable() async {
        let (model, _, keepAlive) = await makeModel(
            capabilities: BackgroundKeepAliveUnavailableProbe()
        )

        await model.updateScenePhase(.active, for: "desktop")

        #expect(model.backgroundKeepAlivePhase == .inactive)
        #expect(keepAlive.startCount == 0)
        #expect(!keepAlive.isActive)
    }

    @Test func defaultBackgroundCheckpointBehaviorRemains() async {
        let runtime = FixtureRuntimeController()
        let model = AppModel(
            runtime: runtime,
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(now: Self.fixedDate),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true,
            runtimeSettings: FixtureRuntimeSettingsService(),
            capabilities: FixtureCapabilityProbe(profile: .developerSigned)
        )
        await model.refreshRuntimeStatus()

        await model.updateScenePhase(.active, for: "desktop")
        #expect(model.backgroundKeepAlivePhase == .inactive)

        await model.updateScenePhase(.background, for: "desktop")

        let preparations = await runtime.backgroundPreparations
        #expect(preparations == 1)
        #expect(model.fileLocksReleased)
        #expect(model.lastCheckpointAt == Self.fixedDate)
    }
}
#endif
