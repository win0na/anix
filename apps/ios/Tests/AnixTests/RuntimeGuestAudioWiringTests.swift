#if DEBUG
import AnixCore
import Foundation
import Testing
@testable import AnixShell

@MainActor
private final class ReportingRuntimeController: RuntimeControlling, RuntimeStateReporting {
    var state: RuntimeState
    var onStateChange: (@MainActor @Sendable (RuntimeState) async -> Void)?

    init(state: RuntimeState = .stopped) {
        self.state = state
    }

    func start() async throws {
        state = .running
    }

    func stop() async throws {
        state = .stopped
    }

    func reset() async throws {
        state = .stopped
    }

    func status() async -> RuntimeState {
        state
    }

    func prepareForBackground() async {}

    func resumeAfterBackground() async {}

    func simulateExit() async {
        state = .stopped
        await onStateChange?(.stopped)
    }
}

private actor DelayedRuntimeSettingsService: RuntimeSettingsServicing {
    private let settings: RuntimeSettings
    private let delay: Duration

    init(settings: RuntimeSettings, delay: Duration) {
        self.settings = settings
        self.delay = delay
    }

    func loadSettings() async throws -> RuntimeSettings {
        try? await Task.sleep(for: delay)
        return settings
    }

    func saveSettings(_ settings: RuntimeSettings) async throws {}

    func resetSettings() async throws -> RuntimeSettings {
        settings
    }
}

@MainActor
private func makeGuestAudioWiringModel(
    runtime: any RuntimeControlling,
    guestAudio: FixtureGuestAudioService,
    transport: (any AnixSessionAudioTransporting)? = FixtureGuestAudioSessionTransport(),
    runtimeSettings: any RuntimeSettingsServicing = FixtureRuntimeSettingsService()
) -> AppModel {
    AppModel(
        runtime: runtime,
        bootstrap: FixtureBootstrapService(),
        secrets: FixtureSecretsBroker(),
        configRepository: FixtureConfigRepositoryStore(),
        inventory: FixtureHostInventory(),
        clock: FixtureClock(),
        biometrics: FixtureBiometricAuthorizer(),
        launchAtDesktop: true,
        runtimeSettings: runtimeSettings,
        guestAudio: guestAudio,
        guestAudioTransport: transport
    )
}

@MainActor
@Suite("Runtime guest audio wiring")
struct RuntimeGuestAudioWiringTests {
    @Test func stoppedRuntimeRefreshDoesNotEnableGuestAudio() async {
        let runtime = FixtureRuntimeController(state: .stopped)
        let guestAudio = FixtureGuestAudioService(state: .idle)
        let transport = FixtureGuestAudioSessionTransport()
        let model = makeGuestAudioWiringModel(
            runtime: runtime,
            guestAudio: guestAudio,
            transport: transport
        )

        await model.refreshRuntimeStatus()

        #expect(model.runtimeState == .stopped)
        #expect(guestAudio.playbackEnabledCalls.isEmpty)
        #expect(guestAudio.captureEnabledCalls.isEmpty)
        #expect(!model.isGuestAudioPumpRunning)
        #expect(model.guestAudioState == guestAudio.state)
    }

    @Test func startingRuntimeAppliesPlaybackAndStoppingDisablesIt() async {
        let runtime = FixtureRuntimeController(state: .stopped)
        let guestAudio = FixtureGuestAudioService(state: .idle)
        let transport = FixtureGuestAudioSessionTransport()
        let settings = FixtureRuntimeSettingsService(
            settings: RuntimeSettings(
                audioPlaybackEnabled: true,
                audioCaptureEnabled: false
            )
        )
        let model = makeGuestAudioWiringModel(
            runtime: runtime,
            guestAudio: guestAudio,
            transport: transport,
            runtimeSettings: settings
        )

        await model.refreshRuntimeStatus()
        #expect(guestAudio.playbackEnabledCalls.isEmpty)

        await model.startRuntime()
        #expect(model.runtimeState == .running)
        #expect(guestAudio.playbackEnabledCalls == [true])
        #expect(guestAudio.captureEnabledCalls.isEmpty)
        #expect(model.guestAudioState.isPlaybackRunning)
        #expect(model.isGuestAudioPumpRunning)

        await model.stopRuntime()
        #expect(model.runtimeState == .stopped)
        #expect(guestAudio.playbackEnabledCalls == [true, false])
        #expect(guestAudio.captureEnabledCalls.isEmpty)
        #expect(!model.guestAudioState.isPlaybackRunning)
        #expect(!model.isGuestAudioPumpRunning)

        await model.refreshRuntimeStatus()
        #expect(guestAudio.playbackEnabledCalls == [true, false])
        #expect(guestAudio.captureEnabledCalls.isEmpty)
    }

    @Test func startingRuntimeEnablesCaptureFromSettings() async {
        let runtime = FixtureRuntimeController(state: .stopped)
        let guestAudio = FixtureGuestAudioService(
            state: GuestAudioState(route: .headphones, isInputAvailable: true)
        )
        let transport = FixtureGuestAudioSessionTransport()
        let settings = FixtureRuntimeSettingsService(
            settings: RuntimeSettings(
                audioPlaybackEnabled: true,
                audioCaptureEnabled: true
            )
        )
        let model = makeGuestAudioWiringModel(
            runtime: runtime,
            guestAudio: guestAudio,
            transport: transport,
            runtimeSettings: settings
        )

        await model.refreshRuntimeStatus()
        await model.startRuntime()

        #expect(guestAudio.captureEnabledCalls == [true])
        #expect(model.guestAudioState.isCaptureRunning)
        #expect(model.guestAudioState.capturePermission == .granted)
        #expect(model.guestAudioState.isPlaybackRunning)
        #expect(model.isGuestAudioPumpRunning)

        await model.stopRuntime()
        #expect(guestAudio.captureEnabledCalls == [true, false])
        #expect(!model.guestAudioState.isCaptureRunning)
    }

    @Test func runtimeSettingsDidChangeReappliesAudioSettings() async throws {
        let runtime = FixtureRuntimeController(state: .stopped)
        let guestAudio = FixtureGuestAudioService(
            state: GuestAudioState(route: .headphones, isInputAvailable: true)
        )
        let transport = FixtureGuestAudioSessionTransport()
        let settings = FixtureRuntimeSettingsService(
            settings: RuntimeSettings(
                audioPlaybackEnabled: true,
                audioCaptureEnabled: false
            )
        )
        let model = makeGuestAudioWiringModel(
            runtime: runtime,
            guestAudio: guestAudio,
            transport: transport,
            runtimeSettings: settings
        )
        await model.refreshRuntimeStatus()
        await model.startRuntime()
        #expect(guestAudio.playbackEnabledCalls == [true])
        #expect(guestAudio.captureEnabledCalls.isEmpty)

        try await settings.saveSettings(
            RuntimeSettings(
                audioPlaybackEnabled: false,
                audioCaptureEnabled: true
            )
        )
        await model.runtimeSettingsDidChange()

        #expect(guestAudio.playbackEnabledCalls.last == false)
        #expect(guestAudio.captureEnabledCalls.contains(true))
        #expect(!model.guestAudioState.isPlaybackRunning)
        #expect(model.guestAudioState.isCaptureRunning)
    }

    @Test func failedCaptureEnableIsNotRetriedUntilSettingsForceIt() async {
        let runtime = FixtureRuntimeController(state: .stopped)
        let guestAudio = FixtureGuestAudioService(
            state: GuestAudioState(
                capturePermission: .denied,
                isInputAvailable: true
            )
        )
        let transport = FixtureGuestAudioSessionTransport()
        let settings = FixtureRuntimeSettingsService(
            settings: RuntimeSettings(
                audioPlaybackEnabled: true,
                audioCaptureEnabled: true
            )
        )
        let model = makeGuestAudioWiringModel(
            runtime: runtime,
            guestAudio: guestAudio,
            transport: transport,
            runtimeSettings: settings
        )

        await model.refreshRuntimeStatus()
        await model.startRuntime()
        #expect(guestAudio.captureEnabledCalls == [true])
        #expect(!model.guestAudioState.isCaptureRunning)
        #expect(
            model.guestAudioState.errorMessage
                == GuestAudioPlaybackPolicy.microphoneDeniedMessage
        )

        await model.refreshRuntimeStatus()
        #expect(guestAudio.captureEnabledCalls == [true])

        await model.runtimeSettingsDidChange()
        #expect(guestAudio.captureEnabledCalls == [true, true])
    }

    @Test func guestExitNotifiesModelToDisableGuestAudio() async {
        let runtime = ReportingRuntimeController(state: .running)
        let guestAudio = FixtureGuestAudioService(
            state: GuestAudioState(route: .headphones, isInputAvailable: true)
        )
        let transport = FixtureGuestAudioSessionTransport()
        let settings = FixtureRuntimeSettingsService(
            settings: RuntimeSettings(
                audioPlaybackEnabled: true,
                audioCaptureEnabled: true
            )
        )
        let model = makeGuestAudioWiringModel(
            runtime: runtime,
            guestAudio: guestAudio,
            transport: transport,
            runtimeSettings: settings
        )

        await model.refreshRuntimeStatus()
        #expect(model.runtimeState == .running)
        #expect(model.isGuestAudioPumpRunning)
        #expect(guestAudio.playbackEnabledCalls == [true])
        #expect(guestAudio.captureEnabledCalls == [true])
        #expect(model.guestAudioState.isCaptureRunning)

        await runtime.simulateExit()

        #expect(model.runtimeState == .stopped)
        #expect(!model.isGuestAudioPumpRunning)
        #expect(!model.guestAudioState.isPlaybackRunning)
        #expect(!model.guestAudioState.isCaptureRunning)
        #expect(guestAudio.playbackEnabledCalls == [true, false])
        #expect(guestAudio.captureEnabledCalls == [true, false])
    }

    @Test func guestExitDuringSettingsLoadDoesNotEnableStaleAudio() async {
        let runtime = ReportingRuntimeController(state: .stopped)
        let guestAudio = FixtureGuestAudioService(
            state: GuestAudioState(route: .headphones, isInputAvailable: true)
        )
        let transport = FixtureGuestAudioSessionTransport()
        let settings = DelayedRuntimeSettingsService(
            settings: RuntimeSettings(
                audioPlaybackEnabled: true,
                audioCaptureEnabled: true
            ),
            delay: .milliseconds(80)
        )
        let model = makeGuestAudioWiringModel(
            runtime: runtime,
            guestAudio: guestAudio,
            transport: transport,
            runtimeSettings: settings
        )

        let startTask = Task { await model.startRuntime() }
        for _ in 0..<100 {
            if runtime.state == .running {
                break
            }
            try? await Task.sleep(for: .milliseconds(1))
        }
        try? await Task.sleep(for: .milliseconds(5))
        await runtime.simulateExit()
        await startTask.value

        #expect(model.runtimeState == .stopped)
        #expect(!model.isGuestAudioPumpRunning)
        #expect(!model.guestAudioState.isPlaybackRunning)
        #expect(!model.guestAudioState.isCaptureRunning)
        #expect(guestAudio.playbackEnabledCalls.isEmpty)
        #expect(guestAudio.captureEnabledCalls.isEmpty)
    }

#if ANIX_IOS_FFI || os(iOS)
    @Test func realRuntimeExitUpdatesModelAndStopsGuestAudio() async throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent(
                "anix-wiring-tests-\(UUID().uuidString)",
                isDirectory: true
            )
        try FileManager.default.createDirectory(
            at: root,
            withIntermediateDirectories: true
        )
        defer {
            try? FileManager.default.removeItem(at: root)
        }
        try RuntimeTestELF.install(root: root, image: RuntimeTestELF.writeExit())

        let router = SessionAudioTransportRouter()
        let runtime = SystemRuntimeController(router: router, rootURL: root)
        let guestAudio = FixtureGuestAudioService(state: .idle)
        let model = makeGuestAudioWiringModel(
            runtime: runtime,
            guestAudio: guestAudio,
            transport: router
        )

        try await runtime.start()
        await model.refreshRuntimeStatus()

        var reachedStopped = false
        for _ in 0..<200 {
            if model.runtimeState == .stopped,
               !router.isAttached,
               !model.isGuestAudioPumpRunning {
                reachedStopped = true
                break
            }
            try await Task.sleep(for: .milliseconds(5))
        }

        #expect(reachedStopped)
        #expect(model.runtimeState == .stopped)
        #expect(!router.isAttached)
        #expect(!model.isGuestAudioPumpRunning)
        #expect(!guestAudio.state.isPlaybackRunning)
        #expect(!guestAudio.state.isCaptureRunning)
        #expect(!model.guestAudioState.isPlaybackRunning)
        #expect(!model.guestAudioState.isCaptureRunning)
    }
#endif
}
#endif
