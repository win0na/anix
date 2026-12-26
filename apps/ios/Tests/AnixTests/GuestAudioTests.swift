#if DEBUG
import Foundation
import Testing
@testable import AnixShell

private struct GuestAudioCaptured: Equatable, Sendable {
    let samples: [Float]
    let sampleRate: Double
    let channels: Int
}

@MainActor
private final class GuestAudioCaptureRecorder {
    var calls: [GuestAudioCaptured] = []
}

@MainActor
@Suite("Guest audio")
struct GuestAudioTests {
    private func makeModel(
        guestAudio: any GuestAudioServicing = FixtureGuestAudioService()
    ) -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true,
            guestAudio: guestAudio
        )
    }

    // MARK: Domain

    @Test func idleStateDefaultsMatchDocumentedLayout() {
        let state = GuestAudioState.idle

        #expect(!state.isPlaybackRunning)
        #expect(!state.isCaptureRunning)
        #expect(state.route == .unknown)
        #expect(state.sessionPhase == .stopped)
        #expect(state.capturePermission == .unknown)
        #expect(!state.isInputAvailable)
        #expect(state.errorMessage == nil)
        #expect(!state.isActive)
        #expect(state.routeDisplayName == "Unknown")

        var active = state
        active.route = .speaker
        active.sessionPhase = .active
        #expect(active.isActive)
        #expect(active.routeDisplayName == "Speaker")
    }

    @Test func enumLabelsAndIdentifiersMatchPickers() {
        #expect(
            GuestAudioOutputRoute.allCases.map(\.displayName)
                == ["Speaker", "Headphones", "Bluetooth", "AirPlay", "Unknown"]
        )
        #expect(
            GuestAudioOutputRoute.allCases.map(\.id)
                == ["speaker", "headphones", "bluetooth", "airPlay", "unknown"]
        )
        #expect(
            GuestAudioSessionPhase.allCases.map(\.displayName)
                == ["Active", "Interrupted", "Suspended", "Stopped"]
        )
        #expect(
            GuestAudioSessionPhase.allCases.map(\.id)
                == ["active", "interrupted", "suspended", "stopped"]
        )
        #expect(
            GuestAudioCapturePermission.allCases.map(\.displayName)
                == ["Unknown", "Granted", "Denied"]
        )
        #expect(
            GuestAudioCapturePermission.allCases.map(\.id)
                == ["unknown", "granted", "denied"]
        )
    }

    @Test func playbackPolicyValidatesBufferShapeAndHostFormat() throws {
        try GuestAudioPlaybackPolicy.validatePlayback(
            samples: [0.1, -0.1],
            sampleRate: 48_000,
            channels: 2
        )
        try GuestAudioPlaybackPolicy.validatePlayback(
            samples: [0.5, -0.5],
            sampleRate: 48_000,
            channels: 1
        )

        #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)) {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: [],
                sampleRate: 48_000,
                channels: 2
            )
        }
        #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)) {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: [1, 2, 3],
                sampleRate: 48_000,
                channels: 2
            )
        }
        #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)) {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: [1, 2],
                sampleRate: 48_000,
                channels: 0
            )
        }
        #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)) {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: [1, 2],
                sampleRate: 0,
                channels: 2
            )
        }
        #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.formatMessage)) {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: [1, 2],
                sampleRate: 44_100,
                channels: 2
            )
        }
        #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.formatMessage)) {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: [1, 2, 3],
                sampleRate: 48_000,
                channels: 3
            )
        }

        let oversized = [Float](
            repeating: 0,
            count: (GuestAudioPlaybackPolicy.maxFramesPerBuffer + 1) * 2
        )
        #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.oversizedBufferMessage)) {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: oversized,
                sampleRate: 48_000,
                channels: 2
            )
        }

        let maxBuffer = [Float](
            repeating: 0,
            count: GuestAudioPlaybackPolicy.maxFramesPerBuffer * 2
        )
        try GuestAudioPlaybackPolicy.validatePlayback(
            samples: maxBuffer,
            sampleRate: 48_000,
            channels: 2,
            scheduledFrames: GuestAudioPlaybackPolicy.maxScheduledFrames
                - GuestAudioPlaybackPolicy.maxFramesPerBuffer
        )
        #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.scheduledLimitMessage)) {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: maxBuffer,
                sampleRate: 48_000,
                channels: 2,
                scheduledFrames: GuestAudioPlaybackPolicy.maxScheduledFrames
            )
        }
    }

    // MARK: Fixture service

    @Test func fixtureGuestAudioServiceHasDeterministicDefaultState() {
        let service = FixtureGuestAudioService()

        #expect(service.state == GuestAudioState(route: .headphones, isInputAvailable: true))
        #expect(!service.state.isPlaybackRunning)
        #expect(!service.state.isCaptureRunning)
        #expect(service.state.sessionPhase == .stopped)
        #expect(service.state.capturePermission == .unknown)
        #expect(service.state.errorMessage == nil)
    }

    @Test func fixturePlaybackTogglesStateAndRecordsCalls() async {
        let service = FixtureGuestAudioService(state: .idle)
        #expect(service.state == .idle)

        await service.setPlaybackEnabled(true)
        #expect(service.playbackEnabledCalls == [true])
        #expect(service.state.isPlaybackRunning)
        #expect(service.state.sessionPhase == .active)
        #expect(service.state.isActive)

        await service.setPlaybackEnabled(false)
        #expect(service.playbackEnabledCalls == [true, false])
        #expect(!service.state.isPlaybackRunning)
        #expect(service.state.sessionPhase == .stopped)
    }

    @Test func fixturePlaybackErrorIsRecordedWithoutThrowing() async {
        let service = FixtureGuestAudioService(playbackError: AnixServiceError("Output is busy."))

        await service.setPlaybackEnabled(true)
        #expect(service.playbackEnabledCalls == [true])
        #expect(!service.state.isPlaybackRunning)
        #expect(service.state.errorMessage == "Output is busy.")
        #expect(service.state.sessionPhase == .stopped)
    }

    @Test func fixtureCaptureRequestsPermissionAndRecordsCalls() async throws {
        let service = FixtureGuestAudioService(state: GuestAudioState(isInputAvailable: true))

        #expect(service.state.capturePermission == .unknown)
        try await service.setCaptureEnabled(true)
        #expect(service.captureEnabledCalls == [true])
        #expect(service.state.capturePermission == .granted)
        #expect(service.state.isCaptureRunning)
        #expect(service.state.sessionPhase == .active)

        try await service.setCaptureEnabled(false)
        #expect(service.captureEnabledCalls == [true, false])
        #expect(!service.state.isCaptureRunning)
        #expect(service.state.sessionPhase == .stopped)
    }

    @Test func fixtureCaptureDeniedThrowsAndKeepsDeniedPermission() async {
        let service = FixtureGuestAudioService(
            state: GuestAudioState(capturePermission: .denied, isInputAvailable: true)
        )

        await #expect(
            throws: AnixServiceError(GuestAudioPlaybackPolicy.microphoneDeniedMessage)
        ) {
            try await service.setCaptureEnabled(true)
        }
        #expect(service.captureEnabledCalls == [true])
        #expect(service.state.capturePermission == .denied)
        #expect(!service.state.isCaptureRunning)
        #expect(service.state.errorMessage == GuestAudioPlaybackPolicy.microphoneDeniedMessage)
    }

    @Test func fixtureCaptureRequiresAvailableInput() async {
        let service = FixtureGuestAudioService(
            state: GuestAudioState(capturePermission: .granted, isInputAvailable: false)
        )

        await #expect(
            throws: AnixServiceError(GuestAudioPlaybackPolicy.inputUnavailableMessage)
        ) {
            try await service.setCaptureEnabled(true)
        }
        #expect(service.state.capturePermission == .granted)
        #expect(!service.state.isCaptureRunning)
        #expect(service.state.errorMessage == GuestAudioPlaybackPolicy.inputUnavailableMessage)
    }

    @Test func fixtureCaptureThrowsConfiguredError() async {
        let service = FixtureGuestAudioService(
            captureError: AnixServiceError("Microphone is busy.")
        )

        await #expect(throws: AnixServiceError("Microphone is busy.")) {
            try await service.setCaptureEnabled(true)
        }
        #expect(service.state.capturePermission == .granted)
        #expect(!service.state.isCaptureRunning)
        #expect(service.state.errorMessage == "Microphone is busy.")
    }

    @Test func fixtureRouteAndPermissionUpdatesAreObservable() async {
        let service = FixtureGuestAudioService(state: .idle)

        service.route = .bluetooth
        service.isInputAvailable = true
        service.capturePermission = .granted
        service.handleRouteChange()
        #expect(service.state.route == .bluetooth)
        #expect(service.state.isInputAvailable)
        #expect(service.state.capturePermission == .granted)
        #expect(service.state.sessionPhase == .stopped)
        #expect(service.routeChangeCount == 1)

        await service.setPlaybackEnabled(true)
        #expect(service.state.sessionPhase == .active)

        service.route = .airPlay
        service.handleRouteChange()
        #expect(service.state.route == .airPlay)
        #expect(service.state.sessionPhase == .active)
        #expect(service.routeChangeCount == 2)
    }

    @Test func fixtureInterruptionPausesAndResumesRequests() async throws {
        let service = FixtureGuestAudioService(state: GuestAudioState(isInputAvailable: true))
        await service.setPlaybackEnabled(true)
        try await service.setCaptureEnabled(true)
        #expect(service.state.sessionPhase == .active)

        service.handleInterruption(.began)
        #expect(service.state.sessionPhase == .interrupted)
        #expect(!service.state.isPlaybackRunning)
        #expect(!service.state.isCaptureRunning)

        service.handleInterruption(.ended(shouldResume: true))
        #expect(service.state.sessionPhase == .active)
        #expect(service.state.isPlaybackRunning)
        #expect(service.state.isCaptureRunning)
        #expect(service.interruptions == [.began, .ended(shouldResume: true)])

        service.handleInterruption(.began)
        service.handleInterruption(.ended(shouldResume: false))
        #expect(service.state.sessionPhase == .stopped)
        #expect(!service.state.isPlaybackRunning)
        #expect(!service.state.isCaptureRunning)

        service.handleInterruption(.ended(shouldResume: true))
        #expect(service.state.sessionPhase == .stopped)
        #expect(service.interruptions.count == 5)
    }

    @Test func fixtureSchedulePlaybackRecordsValidBuffersAndRejectsInvalid() async throws {
        let service = FixtureGuestAudioService(state: .idle)
        let stereo: [Float] = [0.1, -0.1, 0.2, -0.2]

        try await service.schedulePlayback(samples: stereo, sampleRate: 48_000, channels: 2)
        #expect(service.scheduledCount == 1)
        #expect(service.scheduledBuffers.last == FixtureGuestAudioBuffer(
            samples: stereo,
            sampleRate: 48_000,
            channels: 2
        ))
        #expect(service.scheduledSamples == stereo)
        #expect(service.lastScheduledSamples == stereo)
        #expect(service.lastScheduledSampleRate == 48_000)
        #expect(service.lastScheduledChannels == 2)
        #expect(service.state.isPlaybackRunning)
        #expect(service.state.sessionPhase == .active)

        await #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)) {
            try await service.schedulePlayback(samples: [], sampleRate: 48_000, channels: 2)
        }
        await #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)) {
            try await service.schedulePlayback(samples: [1, 2, 3], sampleRate: 48_000, channels: 2)
        }
        await #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.formatMessage)) {
            try await service.schedulePlayback(samples: [1, 2], sampleRate: 44_100, channels: 2)
        }
        #expect(service.scheduledCount == 1)
        #expect(service.scheduledSamples == stereo)
        #expect(service.state.errorMessage == GuestAudioPlaybackPolicy.formatMessage)

        try await service.schedulePlayback(samples: [0.5, 0.5], sampleRate: 48_000, channels: 1)
        #expect(service.scheduledCount == 2)
        #expect(service.lastScheduledSamples == [0.5, 0.5])
        #expect(service.lastScheduledChannels == 1)
        #expect(service.scheduledSamples == stereo + [0.5, 0.5])
        #expect(service.state.errorMessage == nil)
    }

    @Test func fixtureSchedulePlaybackEnforcesFrameCapsAndQueueLimit() async throws {
        let service = FixtureGuestAudioService(state: .idle)
        let oversized = [Float](
            repeating: 0,
            count: (GuestAudioPlaybackPolicy.maxFramesPerBuffer + 1) * 2
        )
        await #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.oversizedBufferMessage)) {
            try await service.schedulePlayback(
                samples: oversized,
                sampleRate: 48_000,
                channels: 2
            )
        }
        #expect(service.scheduledCount == 0)
        #expect(service.pendingScheduledFrames == 0)
        #expect(service.state.errorMessage == GuestAudioPlaybackPolicy.oversizedBufferMessage)
        #expect(!service.state.isPlaybackRunning)

        let maxBuffer = [Float](
            repeating: 0.25,
            count: GuestAudioPlaybackPolicy.maxFramesPerBuffer * 2
        )
        let buffersToFill = GuestAudioPlaybackPolicy.maxScheduledFrames
            / GuestAudioPlaybackPolicy.maxFramesPerBuffer
        for _ in 0..<buffersToFill {
            try await service.schedulePlayback(samples: maxBuffer, sampleRate: 48_000, channels: 2)
        }
        #expect(service.pendingScheduledFrames == GuestAudioPlaybackPolicy.maxScheduledFrames)
        #expect(service.scheduledCount == buffersToFill)
        #expect(service.state.isPlaybackRunning)

        let extra: [Float] = [0, 0]
        await #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.scheduledLimitMessage)) {
            try await service.schedulePlayback(samples: extra, sampleRate: 48_000, channels: 2)
        }
        #expect(service.scheduledCount == buffersToFill)
        #expect(service.state.errorMessage == GuestAudioPlaybackPolicy.scheduledLimitMessage)

        service.completeScheduledPlayback()
        #expect(service.pendingScheduledFrames == 0)
        try await service.schedulePlayback(samples: extra, sampleRate: 48_000, channels: 1)
        #expect(service.scheduledCount == buffersToFill + 1)
        #expect(service.pendingScheduledFrames == 2)
        #expect(service.state.errorMessage == nil)
    }

    @Test func fixtureSchedulePlaybackThrowsConfiguredPlaybackError() async {
        let service = FixtureGuestAudioService(playbackError: AnixServiceError("Output is busy."))

        await #expect(throws: AnixServiceError("Output is busy.")) {
            try await service.schedulePlayback(samples: [0, 0], sampleRate: 48_000, channels: 2)
        }
        #expect(service.scheduledCount == 0)
        #expect(service.scheduledSamples.isEmpty)
        #expect(service.state.errorMessage == "Output is busy.")
    }

    @Test func fixtureCaptureHandlerReceivesSamplesOnlyWhileCapturing() async throws {
        let service = FixtureGuestAudioService(state: GuestAudioState(isInputAvailable: true))
        let recorder = GuestAudioCaptureRecorder()
        service.setCaptureHandler { samples, sampleRate, channels in
            recorder.calls.append(
                GuestAudioCaptured(samples: samples, sampleRate: sampleRate, channels: channels)
            )
        }

        service.simulateCapture(samples: [1, 2], sampleRate: 48_000, channels: 2)
        #expect(recorder.calls.isEmpty)

        try await service.setCaptureEnabled(true)
        service.simulateCapture(samples: [1, 2, 3, 4], sampleRate: 48_000, channels: 2)
        #expect(recorder.calls == [
            GuestAudioCaptured(samples: [1, 2, 3, 4], sampleRate: 48_000, channels: 2)
        ])

        service.setCaptureHandler(nil)
        service.simulateCapture(samples: [5, 6], sampleRate: 48_000, channels: 2)
        #expect(recorder.calls.count == 1)
    }

    @Test func shutdownResetsFixtureStateAndClearsHandler() async throws {
        let service = FixtureGuestAudioService(state: GuestAudioState(isInputAvailable: true))
        let recorder = GuestAudioCaptureRecorder()
        service.setCaptureHandler { samples, sampleRate, channels in
            recorder.calls.append(
                GuestAudioCaptured(samples: samples, sampleRate: sampleRate, channels: channels)
            )
        }
        await service.setPlaybackEnabled(true)
        try await service.setCaptureEnabled(true)
        #expect(service.state.sessionPhase == .active)

        service.shutdown()
        #expect(service.shutdownCount == 1)
        #expect(service.state == .idle)
        #expect(service.captureHandler == nil)
        service.simulateCapture(samples: [1, 2], sampleRate: 48_000, channels: 2)
        #expect(recorder.calls.isEmpty)
    }

    // MARK: AppModel wiring

    @Test func appModelSeedsGuestAudioStateFromService() {
        let initial = GuestAudioState(
            isPlaybackRunning: true,
            route: .bluetooth,
            sessionPhase: .active,
            capturePermission: .granted,
            isInputAvailable: true
        )
        let service = FixtureGuestAudioService(state: initial)

        let model = makeModel(guestAudio: service)
        #expect(model.guestAudioState == initial)
    }

    @Test func appModelTogglesGuestAudioThroughService() async {
        let service = FixtureGuestAudioService(state: GuestAudioState(isInputAvailable: true))
        let model = makeModel(guestAudio: service)

        await model.setGuestAudioPlayback(true)
        #expect(service.playbackEnabledCalls == [true])
        #expect(model.guestAudioState.isPlaybackRunning)
        #expect(model.guestAudioState.sessionPhase == .active)

        await model.setGuestAudioCapture(true)
        #expect(service.captureEnabledCalls == [true])
        #expect(model.guestAudioState.isCaptureRunning)
        #expect(model.guestAudioState.capturePermission == .granted)
        #expect(model.guestAudioState == service.state)

        await model.setGuestAudioPlayback(false)
        #expect(!model.guestAudioState.isPlaybackRunning)
        #expect(model.guestAudioState.isCaptureRunning)
        #expect(model.guestAudioState.sessionPhase == .active)
        #expect(model.guestAudioState == service.state)

        await model.setGuestAudioCapture(false)
        #expect(!model.guestAudioState.isCaptureRunning)
        #expect(model.guestAudioState.sessionPhase == .stopped)
        #expect(model.guestAudioState == service.state)
    }

    @Test func appModelPropagatesGuestAudioCaptureFailure() async {
        let service = FixtureGuestAudioService(
            state: GuestAudioState(capturePermission: .denied, isInputAvailable: true)
        )
        let model = makeModel(guestAudio: service)

        await model.setGuestAudioCapture(true)
        #expect(service.captureEnabledCalls == [true])
        #expect(model.guestAudioState.capturePermission == .denied)
        #expect(!model.guestAudioState.isCaptureRunning)
        #expect(model.guestAudioState.errorMessage == GuestAudioPlaybackPolicy.microphoneDeniedMessage)
        #expect(model.guestAudioState == service.state)
    }

    @Test func appModelPropagatesConfiguredGuestAudioError() async {
        let service = FixtureGuestAudioService(
            captureError: AnixServiceError("Microphone is busy.")
        )
        let model = makeModel(guestAudio: service)

        await model.setGuestAudioCapture(true)
        #expect(!model.guestAudioState.isCaptureRunning)
        #expect(model.guestAudioState.errorMessage == "Microphone is busy.")
    }

    @Test func appModelRefreshesGuestAudioStateAndForwardsHandler() async throws {
        let service = FixtureGuestAudioService(state: GuestAudioState(isInputAvailable: true))
        let model = makeModel(guestAudio: service)
        let recorder = GuestAudioCaptureRecorder()

        service.route = .speaker
        service.capturePermission = .granted
        model.refreshGuestAudio()
        #expect(model.guestAudioState.route == .speaker)
        #expect(model.guestAudioState.capturePermission == .granted)

        model.setGuestAudioCaptureHandler { samples, sampleRate, channels in
            recorder.calls.append(
                GuestAudioCaptured(samples: samples, sampleRate: sampleRate, channels: channels)
            )
        }
        await model.setGuestAudioCapture(true)
        service.simulateCapture(samples: [0.5, -0.5], sampleRate: 48_000, channels: 2)
        #expect(recorder.calls == [
            GuestAudioCaptured(samples: [0.5, -0.5], sampleRate: 48_000, channels: 2)
        ])
    }

    @Test func refreshRuntimeStatusRefreshesGuestAudioState() async {
        let service = FixtureGuestAudioService(state: .idle)
        let model = makeModel(guestAudio: service)

        service.route = .airPlay
        service.isInputAvailable = true
        await model.refreshRuntimeStatus()
        #expect(model.guestAudioState.route == .airPlay)
        #expect(model.guestAudioState.isInputAvailable)
    }

    @Test func appModelUnavailableGuestAudioFallbackIsGraceful() async {
        let model = makeModel(guestAudio: UnavailableGuestAudioService())

        #expect(model.guestAudioState == .idle)
        await model.setGuestAudioPlayback(true)
        #expect(!model.guestAudioState.isPlaybackRunning)
        #expect(model.guestAudioState.sessionPhase == .stopped)
        #expect(model.guestAudioState.errorMessage == GuestAudioPlaybackPolicy.unavailableMessage)

        await model.setGuestAudioCapture(true)
        #expect(!model.guestAudioState.isCaptureRunning)
        #expect(model.guestAudioState.sessionPhase == .stopped)
        #expect(model.guestAudioState.errorMessage == GuestAudioPlaybackPolicy.unavailableMessage)

        await model.setGuestAudioPlayback(false)
        #expect(model.guestAudioState.errorMessage == nil)
        #expect(model.guestAudioState.sessionPhase == .stopped)

        await model.setGuestAudioCapture(false)
        #expect(model.guestAudioState.errorMessage == nil)
        #expect(model.guestAudioState.sessionPhase == .stopped)
    }

    @Test func fixtureContainerWiresGuestAudioService() async {
        let guestAudio = FixtureGuestAudioService(state: .idle)
        let fixtures = FixtureContainer(
            arguments: ["-anixFixture", "-anixSkipBootstrap"],
            guestAudio: guestAudio
        )
        let model = fixtures.makeModel()

        #expect(model.guestAudioState == .idle)
        await model.setGuestAudioPlayback(true)
        #expect(guestAudio.state.isPlaybackRunning)
        #expect(model.guestAudioState == guestAudio.state)
    }

    // MARK: Unavailable service

    @Test func unavailableGuestAudioServiceFailsGracefully() async throws {
        let service = UnavailableGuestAudioService()
        #expect(service.state == .idle)

        await service.setPlaybackEnabled(true)
        #expect(!service.state.isPlaybackRunning)
        #expect(service.state.sessionPhase == .stopped)
        #expect(service.state.errorMessage == GuestAudioPlaybackPolicy.unavailableMessage)

        await #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.unavailableMessage)) {
            try await service.setCaptureEnabled(true)
        }
        #expect(!service.state.isCaptureRunning)
        #expect(service.state.sessionPhase == .stopped)
        #expect(service.state.errorMessage == GuestAudioPlaybackPolicy.unavailableMessage)

        await #expect(throws: AnixServiceError(GuestAudioPlaybackPolicy.unavailableMessage)) {
            try await service.schedulePlayback(samples: [1, 2], sampleRate: 48_000, channels: 2)
        }
        #expect(service.state.errorMessage == GuestAudioPlaybackPolicy.unavailableMessage)

        await service.setPlaybackEnabled(false)
        #expect(!service.state.isPlaybackRunning)
        #expect(service.state.sessionPhase == .stopped)
        #expect(service.state.errorMessage == nil)

        try await service.setCaptureEnabled(false)
        #expect(!service.state.isCaptureRunning)
        #expect(service.state.errorMessage == nil)

        service.setCaptureHandler { _, _, _ in }
        service.handleInterruption(.began)
        service.handleRouteChange()
        service.shutdown()
        #expect(service.state == .idle)
    }
}
#endif
