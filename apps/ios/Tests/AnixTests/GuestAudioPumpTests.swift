#if DEBUG
import AnixCore
import Foundation
import Testing
@testable import AnixShell

private func encodeFloat32LE(_ samples: [Float]) -> Data {
    var data = Data(capacity: samples.count * 4)
    for sample in samples {
        let bits = sample.bitPattern.littleEndian
        data.append(UInt8(truncatingIfNeeded: bits))
        data.append(UInt8(truncatingIfNeeded: bits >> 8))
        data.append(UInt8(truncatingIfNeeded: bits >> 16))
        data.append(UInt8(truncatingIfNeeded: bits >> 24))
    }
    return data
}

private func decodeFloat32LE(_ data: Data) -> [Float] {
    let bytes = [UInt8](data)
    precondition(bytes.count % 4 == 0)
    return stride(from: 0, to: bytes.count, by: 4).map { offset in
        let bits = UInt32(bytes[offset])
            | (UInt32(bytes[offset + 1]) << 8)
            | (UInt32(bytes[offset + 2]) << 16)
            | (UInt32(bytes[offset + 3]) << 24)
        return Float(bitPattern: bits)
    }
}

private actor FailingRuntimeController: RuntimeControlling {
    private var state: RuntimeState
    private let failStop: Bool
    private let failReset: Bool

    init(
        state: RuntimeState = .running,
        failStop: Bool = false,
        failReset: Bool = false
    ) {
        self.state = state
        self.failStop = failStop
        self.failReset = failReset
    }

    func start() async throws {
        state = .running
    }

    func stop() async throws {
        if failStop {
            throw AnixServiceError("Fixture stop failed.")
        }
        state = .stopped
    }

    func reset() async throws {
        if failReset {
            throw AnixServiceError("Fixture reset failed.")
        }
        state = .stopped
    }

    func status() async -> RuntimeState {
        state
    }

    func prepareForBackground() async {}

    func resumeAfterBackground() async {}
}

@MainActor
private final class GatedScheduleGuestAudioService: GuestAudioServicing {
    var state: GuestAudioState
    private(set) var captureHandler: (
        @MainActor @Sendable (_ samples: [Float], _ sampleRate: Double, _ channels: Int) -> Void
    )?
    private(set) var scheduledBuffers: [FixtureGuestAudioBuffer] = []
    private(set) var scheduleStarted = false
    private var scheduleContinuation: CheckedContinuation<Void, Never>?

    init(state: GuestAudioState) {
        self.state = state
    }

    func setPlaybackEnabled(_ enabled: Bool) async {}

    func setCaptureEnabled(_ enabled: Bool) async throws {}

    func schedulePlayback(samples: [Float], sampleRate: Double, channels: Int) async throws {
        scheduleStarted = true
        await withCheckedContinuation { continuation in
            self.scheduleContinuation = continuation
        }
        scheduledBuffers.append(
            FixtureGuestAudioBuffer(
                samples: samples,
                sampleRate: sampleRate,
                channels: channels
            )
        )
    }

    func setCaptureHandler(
        _ handler: (
            @MainActor @Sendable (_ samples: [Float], _ sampleRate: Double, _ channels: Int) -> Void
        )?
    ) {
        captureHandler = handler
    }

    func handleInterruption(_ interruption: GuestAudioInterruption) {}

    func handleRouteChange() {}

    func shutdown() {}

    func resumeSchedule() {
        scheduleContinuation?.resume()
        scheduleContinuation = nil
    }
}

@MainActor
private final class StopCompletionFlag {
    var completed = false
}

@MainActor
@Suite("Guest audio pump")
struct GuestAudioPumpTests {
    private func activeService(
        route: GuestAudioOutputRoute = .speaker,
        permission: GuestAudioCapturePermission = .granted,
        inputAvailable: Bool = true
    ) -> FixtureGuestAudioService {
        FixtureGuestAudioService(
            state: GuestAudioState(
                isPlaybackRunning: true,
                route: route,
                sessionPhase: .active,
                capturePermission: permission,
                isInputAvailable: inputAvailable
            )
        )
    }

    private func captureService() -> FixtureGuestAudioService {
        FixtureGuestAudioService(
            state: GuestAudioState(
                isCaptureRunning: true,
                route: .headphones,
                sessionPhase: .active,
                capturePermission: .granted,
                isInputAvailable: true
            )
        )
    }

    private func makeModel(
        runtime: any RuntimeControlling = FixtureRuntimeController(state: .running),
        service: FixtureGuestAudioService = FixtureGuestAudioService(state: .idle),
        transport: FixtureGuestAudioSessionTransport? = nil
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
            guestAudio: service,
            guestAudioTransport: transport
        )
    }

    // MARK: - Playback

    @Test func pumpOnceSyncsStateAndSchedulesHostPlayback() async {
        let samples: [Float] = [0.25, -0.25, 0.5, -0.5]
        let service = FixtureGuestAudioService(
            state: GuestAudioState(
                isPlaybackRunning: true,
                route: .bluetooth,
                sessionPhase: .active,
                capturePermission: .granted,
                isInputAvailable: true
            )
        )
        let transport = FixtureGuestAudioSessionTransport(
            playbackChunks: [encodeFloat32LE(samples)]
        )
        let pump = GuestAudioPump(service: service, transport: transport)

        #expect(!pump.isRunning)
        await pump.pumpOnce()

        #expect(transport.appliedRoutes == [.bluetooth])
        #expect(transport.inputAvailableValues == [true])
        #expect(transport.appliedPermissions == [.granted])
        #expect(transport.appliedStates == [.active])
        #expect(transport.readCount == 1)
        #expect(transport.readMaxBytes == [7680])
        #expect(service.scheduledBuffers == [
            FixtureGuestAudioBuffer(samples: samples, sampleRate: 48_000, channels: 2)
        ])
        #expect(pump.playbackReads == 1)
        #expect(pump.playbackFramesScheduled == 2)
        #expect(pump.captureSubmissions == 0)
        #expect(pump.captureFramesSubmitted == 0)
        #expect(pump.lastError == nil)
        #expect(transport.clearCount == 0)
    }

    @Test func pumpAppliesTransportStateOnlyWhenChanged() async {
        let service = activeService()
        let transport = FixtureGuestAudioSessionTransport()
        let pump = GuestAudioPump(service: service, transport: transport)

        await pump.pumpOnce()
        #expect(transport.appliedRoutes == [.speaker])
        #expect(transport.inputAvailableValues == [true])
        #expect(transport.appliedPermissions == [.granted])
        #expect(transport.appliedStates == [.active])
        #expect(transport.readCount == 1)

        await pump.pumpOnce()
        #expect(transport.appliedRoutes == [.speaker])
        #expect(transport.inputAvailableValues == [true])
        #expect(transport.appliedPermissions == [.granted])
        #expect(transport.appliedStates == [.active])
        #expect(transport.readCount == 2)

        service.route = .airPlay
        service.isInputAvailable = false
        service.capturePermission = .denied
        service.handleInterruption(.began)
        await pump.pumpOnce()

        #expect(transport.appliedRoutes == [.speaker, .airPlay])
        #expect(transport.inputAvailableValues == [true, false])
        #expect(transport.appliedPermissions == [.granted, .denied])
        #expect(transport.appliedStates == [.active, .interrupted])
        #expect(transport.readCount == 2)
    }

    @Test func pumpMapsGuestAudioEnumsToBridgeEnums() async {
        let routes: [(GuestAudioOutputRoute, AnixAudioBridgeRoute)] = [
            (.speaker, .speaker),
            (.headphones, .headphones),
            (.bluetooth, .bluetooth),
            (.airPlay, .airPlay),
            (.unknown, .unknown),
        ]
        for (route, expected) in routes {
            let service = FixtureGuestAudioService(state: GuestAudioState(route: route))
            let transport = FixtureGuestAudioSessionTransport()
            let pump = GuestAudioPump(service: service, transport: transport)
            await pump.pumpOnce()
            #expect(transport.appliedRoutes == [expected])
            #expect(transport.readCount == 0)
        }

        let permissions: [(GuestAudioCapturePermission, AnixAudioBridgeMicPermission)] = [
            (.unknown, .unknown),
            (.granted, .granted),
            (.denied, .denied),
        ]
        for (permission, expected) in permissions {
            let service = FixtureGuestAudioService(
                state: GuestAudioState(capturePermission: permission)
            )
            let transport = FixtureGuestAudioSessionTransport()
            let pump = GuestAudioPump(service: service, transport: transport)
            await pump.pumpOnce()
            #expect(transport.appliedPermissions == [expected])
        }

        let phases: [(GuestAudioSessionPhase, AnixAudioBridgeSessionState)] = [
            (.active, .active),
            (.interrupted, .interrupted),
            (.suspended, .suspended),
            (.stopped, .stopped),
        ]
        for (phase, expected) in phases {
            let service = FixtureGuestAudioService(
                state: GuestAudioState(sessionPhase: phase)
            )
            let transport = FixtureGuestAudioSessionTransport()
            let pump = GuestAudioPump(service: service, transport: transport)
            await pump.pumpOnce()
            #expect(transport.appliedStates == [expected])
        }
    }

    @Test func pumpClampsAndAlignsMaxPlaybackBytes() async {
        let cases: [(Int, Int)] = [
            (-100, 8),
            (0, 8),
            (7, 8),
            (8, 8),
            (9, 8),
            (15, 8),
            (16, 16),
            (7680, 7680),
            (1_048_573, 1_048_568),
            (1_048_577, 1_048_576),
            (5_000_000, 1_048_576),
        ]
        for (requested, expected) in cases {
            let service = FixtureGuestAudioService(
                state: GuestAudioState(
                    isPlaybackRunning: true,
                    sessionPhase: .active
                )
            )
            let transport = FixtureGuestAudioSessionTransport()
            let pump = GuestAudioPump(
                service: service,
                transport: transport,
                maxPlaybackBytes: requested
            )
            await pump.pumpOnce()
            #expect(transport.readMaxBytes == [expected])
        }
    }

    @Test func pumpRecordsPlaybackDecodeAndTransportErrors() async {
        let service = FixtureGuestAudioService(
            state: GuestAudioState(
                isPlaybackRunning: true,
                sessionPhase: .active
            )
        )
        let transport = FixtureGuestAudioSessionTransport(
            playbackChunks: [Data([0, 1, 2])]
        )
        let pump = GuestAudioPump(service: service, transport: transport)

        await pump.pumpOnce()
        #expect(pump.lastError == GuestAudioPlaybackPolicy.invalidBufferMessage)
        #expect(service.scheduledCount == 0)
        #expect(pump.playbackReads == 0)
        #expect(pump.playbackFramesScheduled == 0)

        transport.playbackChunks = [encodeFloat32LE([0.5])]
        await pump.pumpOnce()
        #expect(pump.lastError == GuestAudioPlaybackPolicy.invalidBufferMessage)
        #expect(service.scheduledCount == 0)

        let oversized = [Float](
            repeating: 0,
            count: (GuestAudioPlaybackPolicy.maxFramesPerBuffer + 1) * 2
        )
        transport.playbackChunks = [encodeFloat32LE(oversized)]
        await pump.pumpOnce()
        #expect(pump.lastError == GuestAudioPlaybackPolicy.oversizedBufferMessage)
        #expect(service.scheduledCount == 0)
        #expect(pump.playbackReads == 0)

        transport.playbackChunks = [encodeFloat32LE([0.25, 0.5])]
        await pump.pumpOnce()
        #expect(pump.lastError == nil)
        #expect(service.scheduledCount == 1)
        #expect(pump.playbackReads == 1)
        #expect(pump.playbackFramesScheduled == 1)
        #expect(transport.readCount == 4)

        transport.failRead = true
        transport.errorMessage = "Fixture read failed."
        await pump.pumpOnce()
        #expect(pump.lastError == "Fixture read failed.")
        #expect(pump.playbackReads == 1)
        #expect(service.scheduledCount == 1)

        transport.failRead = false
        transport.playbackChunks = [encodeFloat32LE([0.25, 0.5])]
        service.playbackError = AnixServiceError("Output is busy.")
        await pump.pumpOnce()
        #expect(pump.lastError == "Output is busy.")
        #expect(pump.playbackReads == 1)
        #expect(pump.playbackFramesScheduled == 1)
        #expect(service.scheduledCount == 1)
        #expect(transport.readCount == 6)

        service.playbackError = nil
        transport.playbackChunks = []
        await pump.pumpOnce()
        #expect(pump.lastError == nil)
        #expect(pump.playbackReads == 2)
        #expect(pump.playbackFramesScheduled == 2)
        #expect(service.scheduledCount == 2)
        #expect(transport.readCount == 6)
    }

    @Test func pumpRetriesPendingPlaybackWithoutReadingAgain() async {
        let service = FixtureGuestAudioService(
            state: GuestAudioState(
                isPlaybackRunning: true,
                sessionPhase: .active
            )
        )
        let firstSamples: [Float] = [0.25, -0.25]
        let secondSamples: [Float] = [0.5, -0.5]
        let transport = FixtureGuestAudioSessionTransport(
            playbackChunks: [
                encodeFloat32LE(firstSamples),
                encodeFloat32LE(secondSamples),
            ]
        )
        service.playbackError = AnixServiceError("Output is busy.")
        let pump = GuestAudioPump(service: service, transport: transport)

        await pump.pumpOnce()
        #expect(pump.lastError == "Output is busy.")
        #expect(transport.readCount == 1)
        #expect(service.scheduledCount == 0)
        #expect(pump.playbackReads == 0)
        #expect(pump.playbackFramesScheduled == 0)

        service.playbackError = nil
        await pump.pumpOnce()
        #expect(pump.lastError == nil)
        #expect(transport.readCount == 1)
        #expect(service.scheduledBuffers == [
            FixtureGuestAudioBuffer(samples: firstSamples, sampleRate: 48_000, channels: 2)
        ])
        #expect(pump.playbackReads == 1)
        #expect(pump.playbackFramesScheduled == 1)

        await pump.pumpOnce()
        #expect(pump.lastError == nil)
        #expect(transport.readCount == 2)
        #expect(service.scheduledBuffers == [
            FixtureGuestAudioBuffer(samples: firstSamples, sampleRate: 48_000, channels: 2),
            FixtureGuestAudioBuffer(samples: secondSamples, sampleRate: 48_000, channels: 2),
        ])
        #expect(pump.playbackReads == 2)
        #expect(pump.playbackFramesScheduled == 2)
    }

    @Test func stopWithoutStartLeavesExternalCaptureHandlerAlone() async {
        let service = captureService()
        let transport = FixtureGuestAudioSessionTransport()
        service.setCaptureHandler { _, _, _ in }
        let pump = GuestAudioPump(service: service, transport: transport)

        await pump.stop()

        #expect(service.captureHandler != nil)
        #expect(!pump.isRunning)
        #expect(transport.clearCount == 0)
    }

    @Test func stopWaitsForInFlightScheduleAndIgnoresStaleCompletion() async {
        let service = GatedScheduleGuestAudioService(
            state: GuestAudioState(
                isPlaybackRunning: true,
                sessionPhase: .active
            )
        )
        let transport = FixtureGuestAudioSessionTransport(
            playbackChunks: [encodeFloat32LE([0.25, -0.25])]
        )
        let pump = GuestAudioPump(service: service, transport: transport)
        let stopFlag = StopCompletionFlag()

        pump.start()
        for _ in 0..<100 where !service.scheduleStarted {
            await Task.yield()
        }
        #expect(service.scheduleStarted)
        #expect(pump.isRunning)
        #expect(transport.readCount == 1)

        let stopTask = Task { @MainActor in
            await pump.stop()
            stopFlag.completed = true
        }
        for _ in 0..<100 where pump.isRunning {
            await Task.yield()
        }
        #expect(!pump.isRunning)
        #expect(!stopFlag.completed)
        #expect(service.captureHandler == nil)

        service.resumeSchedule()
        await stopTask.value
        #expect(stopFlag.completed)
        #expect(service.captureHandler == nil)
        #expect(service.scheduledBuffers.count == 1)
        #expect(pump.playbackReads == 0)
        #expect(pump.playbackFramesScheduled == 0)
        #expect(pump.lastError == nil)
    }

    @Test func pumpRecordsBridgeApplyFailureAndRetries() async {
        let service = FixtureGuestAudioService(
            state: GuestAudioState(
                isPlaybackRunning: true,
                route: .headphones,
                sessionPhase: .active,
                capturePermission: .granted,
                isInputAvailable: true
            )
        )
        let transport = FixtureGuestAudioSessionTransport(
            playbackChunks: [encodeFloat32LE([0.25, -0.25])]
        )
        transport.failApply = true
        transport.errorMessage = "Bridge apply failed."
        let pump = GuestAudioPump(service: service, transport: transport)

        await pump.pumpOnce()
        #expect(pump.lastError == "Bridge apply failed.")
        #expect(transport.appliedRoutes.isEmpty)
        #expect(transport.appliedPermissions.isEmpty)
        #expect(transport.appliedStates.isEmpty)
        #expect(transport.readCount == 0)
        #expect(service.scheduledCount == 0)

        transport.failApply = false
        await pump.pumpOnce()
        #expect(pump.lastError == nil)
        #expect(transport.appliedRoutes == [.headphones])
        #expect(transport.inputAvailableValues == [true])
        #expect(transport.appliedPermissions == [.granted])
        #expect(transport.appliedStates == [.active])
        #expect(transport.readCount == 1)
        #expect(service.scheduledCount == 1)
        #expect(pump.playbackReads == 1)
    }

    // MARK: - Capture

    @Test func captureForwardingRequiresRunningPumpAndEncodesStereo() async {
        let service = captureService()
        let transport = FixtureGuestAudioSessionTransport()
        let pump = GuestAudioPump(service: service, transport: transport)

        service.simulateCapture(samples: [0.5, -0.5], sampleRate: 48_000, channels: 2)
        #expect(transport.capturePushes.isEmpty)

        pump.start()
        #expect(pump.isRunning)
        #expect(service.captureHandler != nil)
        pump.start()
        #expect(pump.isRunning)

        service.simulateCapture(
            samples: [0.25, -0.25, 0.5, -0.5],
            sampleRate: 48_000,
            channels: 2
        )
        #expect(transport.capturePushes.count == 1)
        let push = transport.capturePushes[0]
        #expect(push.guestSampleRate == 48_000)
        #expect(push.guestChannels == 2)
        #expect(push.guestFormat == .s16Le)
        #expect(decodeFloat32LE(push.hostPCM) == [0.25, -0.25, 0.5, -0.5])
        #expect(pump.captureSubmissions == 1)
        #expect(pump.captureFramesSubmitted == 2)
        #expect(pump.lastError == nil)

        await pump.stop()
        #expect(!pump.isRunning)
        #expect(service.captureHandler == nil)
        service.simulateCapture(samples: [0.75, 0.75], sampleRate: 48_000, channels: 2)
        #expect(transport.capturePushes.count == 1)
        #expect(pump.captureSubmissions == 1)
        await pump.stop()
        #expect(!pump.isRunning)
        #expect(transport.clearCount == 0)
    }

    @Test func captureDuplicatesMonoAndResamplesToHostRate() async {
        let service = captureService()
        let transport = FixtureGuestAudioSessionTransport()
        let pump = GuestAudioPump(service: service, transport: transport)
        pump.start()

        service.simulateCapture(samples: [0.25, 0.5], sampleRate: 48_000, channels: 1)
        #expect(transport.capturePushes.count == 1)
        #expect(
            decodeFloat32LE(transport.capturePushes[0].hostPCM)
                == [0.25, 0.25, 0.5, 0.5]
        )
        #expect(pump.captureFramesSubmitted == 2)

        service.simulateCapture(samples: [0, 1, 0], sampleRate: 24_000, channels: 1)
        #expect(transport.capturePushes.count == 2)
        #expect(decodeFloat32LE(transport.capturePushes[1].hostPCM) == [
            0, 0,
            0.5, 0.5,
            1, 1,
            0.5, 0.5,
            0, 0,
            0, 0,
        ])
        #expect(pump.captureFramesSubmitted == 8)
        #expect(pump.captureSubmissions == 2)
        #expect(pump.lastError == nil)

        await pump.stop()
        #expect(!pump.isRunning)
    }

    @Test func captureRejectsInvalidSamplesAndTransportFailures() async {
        let service = captureService()
        let transport = FixtureGuestAudioSessionTransport()
        let pump = GuestAudioPump(service: service, transport: transport)
        pump.start()

        service.simulateCapture(samples: [], sampleRate: 48_000, channels: 2)
        #expect(pump.lastError == GuestAudioPlaybackPolicy.invalidBufferMessage)
        #expect(transport.capturePushes.isEmpty)

        service.simulateCapture(samples: [1, 2, 3], sampleRate: 48_000, channels: 2)
        #expect(pump.lastError == GuestAudioPlaybackPolicy.invalidBufferMessage)
        #expect(transport.capturePushes.isEmpty)

        service.simulateCapture(samples: [1, 2], sampleRate: 48_000, channels: 3)
        #expect(pump.lastError == GuestAudioPlaybackPolicy.invalidBufferMessage)
        #expect(transport.capturePushes.isEmpty)

        service.simulateCapture(samples: [1, 2], sampleRate: 0, channels: 2)
        #expect(pump.lastError == GuestAudioPlaybackPolicy.formatMessage)
        #expect(transport.capturePushes.isEmpty)

        service.simulateCapture(samples: [1, 2], sampleRate: .nan, channels: 2)
        #expect(pump.lastError == GuestAudioPlaybackPolicy.formatMessage)
        #expect(transport.capturePushes.isEmpty)

        service.simulateCapture(samples: [1, 2], sampleRate: .infinity, channels: 2)
        #expect(pump.lastError == GuestAudioPlaybackPolicy.formatMessage)
        #expect(transport.capturePushes.isEmpty)
        #expect(pump.captureSubmissions == 0)
        #expect(pump.captureFramesSubmitted == 0)

        transport.failCapture = true
        transport.errorMessage = "Capture push failed."
        service.simulateCapture(samples: [0.25, -0.25], sampleRate: 48_000, channels: 2)
        #expect(pump.lastError == "Capture push failed.")
        #expect(transport.capturePushes.isEmpty)
        #expect(pump.captureSubmissions == 0)
        #expect(pump.captureFramesSubmitted == 0)

        transport.failCapture = false
        service.simulateCapture(samples: [0.25, -0.25], sampleRate: 48_000, channels: 2)
        #expect(transport.capturePushes.count == 1)
        #expect(pump.captureSubmissions == 1)
        #expect(pump.captureFramesSubmitted == 1)

        await pump.stop()
        #expect(!pump.isRunning)
    }

    @Test func captureSkipsEmptyResampledOutputAndClampsOversizedBuffers() async {
        let service = captureService()
        let transport = FixtureGuestAudioSessionTransport()
        let pump = GuestAudioPump(service: service, transport: transport)
        pump.start()

        service.simulateCapture(samples: [1, 2], sampleRate: 192_000, channels: 2)
        #expect(transport.capturePushes.isEmpty)
        #expect(pump.captureSubmissions == 0)
        #expect(pump.captureFramesSubmitted == 0)
        #expect(pump.lastError == nil)

        let oversized = Array(repeating: Float(0.25), count: 131_074 * 2)
        service.simulateCapture(samples: oversized, sampleRate: 48_000, channels: 2)
        #expect(transport.capturePushes.count == 1)
        #expect(transport.capturePushes[0].hostPCM.count == 131_072 * 2 * 4)
        #expect(pump.captureSubmissions == 1)
        #expect(pump.captureFramesSubmitted == 131_072)

        await pump.stop()
        #expect(!pump.isRunning)
    }

    // MARK: - AppModel lifecycle

    @Test func appModelRunsGuestAudioPumpOnlyWhileRuntimeRuns() async {
        let service = FixtureGuestAudioService(state: .idle)
        let transport = FixtureGuestAudioSessionTransport()
        let fixtures = FixtureContainer(
            arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"],
            guestAudio: service,
            runtime: FixtureRuntimeController(state: .running),
            guestAudioTransport: transport
        )
        let model = fixtures.makeModel()

        #expect(!model.isGuestAudioPumpRunning)
        #expect(model.lastGuestAudioPumpError == nil)

        await model.refreshRuntimeStatus()
        #expect(model.runtimeState == .running)
        #expect(model.isGuestAudioPumpRunning)

        await model.stopRuntime()
        #expect(model.runtimeState == .stopped)
        #expect(!model.isGuestAudioPumpRunning)

        await model.startRuntime()
        #expect(model.runtimeState == .running)
        #expect(model.isGuestAudioPumpRunning)

        _ = await model.resetRuntime()
        #expect(model.runtimeState == .stopped)
        #expect(!model.isGuestAudioPumpRunning)
    }

    @Test func appModelStopsGuestAudioPumpWhenRuntimeStopFails() async {
        let service = FixtureGuestAudioService(state: .idle)
        let transport = FixtureGuestAudioSessionTransport()
        let model = makeModel(
            runtime: FailingRuntimeController(failStop: true),
            service: service,
            transport: transport
        )

        await model.refreshRuntimeStatus()
        #expect(model.isGuestAudioPumpRunning)

        await model.stopRuntime()
        #expect(model.runtimeState == .failed("Fixture stop failed."))
        #expect(!model.isGuestAudioPumpRunning)
        #expect(model.guestAudioState == service.state)
    }

    @Test func appModelStopsGuestAudioPumpWhenRuntimeResetFails() async {
        let service = FixtureGuestAudioService(state: .idle)
        let transport = FixtureGuestAudioSessionTransport()
        let model = makeModel(
            runtime: FailingRuntimeController(failReset: true),
            service: service,
            transport: transport
        )

        await model.refreshRuntimeStatus()
        #expect(model.isGuestAudioPumpRunning)

        _ = await model.resetRuntime()
        #expect(model.runtimeState == .failed("Fixture reset failed."))
        #expect(!model.isGuestAudioPumpRunning)
        #expect(model.guestAudioState == service.state)
    }

    @Test func appModelWithoutTransportLeavesPumpStoppedAndHandlerAlone() async {
        let service = FixtureGuestAudioService(state: .idle)
        let model = makeModel(
            runtime: FixtureRuntimeController(state: .running),
            service: service,
            transport: nil
        )
        model.setGuestAudioCaptureHandler { _, _, _ in }

        await model.refreshRuntimeStatus()
        #expect(model.runtimeState == .running)
        #expect(!model.isGuestAudioPumpRunning)
        #expect(service.captureHandler != nil)

        await model.stopRuntime()
        #expect(service.captureHandler != nil)
    }
}
#endif
