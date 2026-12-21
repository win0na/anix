@preconcurrency import AVFoundation
import AnixShell
import Foundation

/// AVFoundation implementation of the guest audio bridge.
///
/// Playback targets a 48 kHz stereo float32 mixer connection.
/// `schedulePlayback` accepts interleaved float32 PCM: stereo buffers are
/// `[left0, right0, left1, right1, ...]`, and mono buffers are duplicated to
/// both output channels. Capture taps deliver interleaved float32 PCM through
/// `setCaptureHandler` at the input hardware format.
@MainActor
final class SystemGuestAudioService: GuestAudioServicing {
    private static let captureBufferSize: AVAudioFrameCount = 1024

    private let outputFormat: AVAudioFormat?
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private var captureHandler: (
        @MainActor @Sendable (_ samples: [Float], _ sampleRate: Double, _ channels: Int) -> Void
    )?
    private var isPlaybackRequested = false
    private var isCaptureRequested = false
    private var isGraphConfigured = false
    private var isTapInstalled = false
    private var isAudioSessionActive = false
    private var scheduledFrames = 0
    private var scheduleGeneration = 0
    private var observerTokens: [NSObjectProtocol] = []

    private(set) var state: GuestAudioState = .idle

    init() {
        outputFormat = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: GuestAudioPlaybackPolicy.hostSampleRate,
            channels: AVAudioChannelCount(GuestAudioPlaybackPolicy.hostChannelCount),
            interleaved: false
        )
        refreshSessionState()
        observeAudioSession()
    }

    // MARK: - GuestAudioServicing

    func setPlaybackEnabled(_ enabled: Bool) async {
        guard enabled else {
            isPlaybackRequested = false
            player.pause()
            if !isCaptureRequested {
                player.stop()
                resetScheduledFrames()
                removeCaptureTapIfNeeded()
                engine.stop()
                do {
                    try deactivateAudioSessionIfNeeded()
                    state.errorMessage = nil
                } catch {
                    state.errorMessage = Self.message(for: error)
                }
            } else {
                state.errorMessage = nil
            }
            refreshSessionState()
            updateRunningState()
            return
        }

        let wasPlaybackRequested = isPlaybackRequested
        isPlaybackRequested = true
        do {
            try configureAudioSession()
            try configureGraphIfNeeded()
            try startEngineIfNeeded()
            player.play()
            state.errorMessage = nil
        } catch {
            if !wasPlaybackRequested {
                isPlaybackRequested = false
                player.pause()
                if !isCaptureRequested && !engine.isRunning {
                    do {
                        try deactivateAudioSessionIfNeeded()
                    } catch {}
                }
            }
            state.errorMessage = Self.message(for: error)
        }
        refreshSessionState()
        updateRunningState()
    }

    func setCaptureEnabled(_ enabled: Bool) async throws {
        guard enabled else {
            isCaptureRequested = false
            removeCaptureTapIfNeeded()
            if isPlaybackRequested && state.sessionPhase != .interrupted {
                do {
                    try configureAudioSession()
                    try configureGraphIfNeeded()
                    try startEngineIfNeeded()
                    player.play()
                    state.errorMessage = nil
                } catch {
                    state.errorMessage = Self.message(for: error)
                }
            } else if isPlaybackRequested {
                state.errorMessage = nil
            } else {
                player.stop()
                resetScheduledFrames()
                engine.stop()
                if state.sessionPhase != .interrupted {
                    do {
                        try deactivateAudioSessionIfNeeded()
                        state.errorMessage = nil
                    } catch {
                        state.errorMessage = Self.message(for: error)
                    }
                } else {
                    state.errorMessage = nil
                }
            }
            refreshSessionState()
            updateRunningState()
            return
        }

        do {
            try await ensureCapturePermission()
            isCaptureRequested = true
            try configureAudioSession()
            try configureGraphIfNeeded()
            refreshSessionState()
            guard state.isInputAvailable else {
                throw AnixServiceError(GuestAudioPlaybackPolicy.inputUnavailableMessage)
            }
            try installCaptureTapIfNeeded()
            try startEngineIfNeeded()
            if isPlaybackRequested {
                player.play()
            }
            refreshSessionState()
            state.errorMessage = nil
            updateRunningState()
        } catch {
            isCaptureRequested = false
            removeCaptureTapIfNeeded()
            if !isPlaybackRequested {
                player.stop()
                resetScheduledFrames()
                engine.stop()
                do {
                    try deactivateAudioSessionIfNeeded()
                } catch {}
            }
            let serviceError = Self.serviceError(error)
            state.errorMessage = serviceError.message
            refreshSessionState()
            updateRunningState()
            throw serviceError
        }
    }

    func schedulePlayback(samples: [Float], sampleRate: Double, channels: Int) async throws {
        let wasPlaybackRequested = isPlaybackRequested
        do {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: samples,
                sampleRate: sampleRate,
                channels: channels,
                scheduledFrames: scheduledFrames
            )
            guard let format = outputFormat else {
                throw AnixServiceError(GuestAudioPlaybackPolicy.formatMessage)
            }
            let frameCount = samples.count / channels
            guard frameCount > 0, frameCount <= Int(UInt32.max) else {
                throw AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)
            }
            guard let buffer = AVAudioPCMBuffer(
                pcmFormat: format,
                frameCapacity: AVAudioFrameCount(frameCount)
            ) else {
                throw AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)
            }
            buffer.frameLength = AVAudioFrameCount(frameCount)
            guard let channelData = buffer.floatChannelData else {
                throw AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)
            }

            let left = channelData[0]
            let right = channelData[1]
            if channels == 1 {
                for frame in 0..<frameCount {
                    let sample = samples[frame]
                    left[frame] = sample
                    right[frame] = sample
                }
            } else {
                for frame in 0..<frameCount {
                    left[frame] = samples[frame * 2]
                    right[frame] = samples[frame * 2 + 1]
                }
            }

            isPlaybackRequested = true
            try configureAudioSession()
            try configureGraphIfNeeded()
            try startEngineIfNeeded()
            scheduledFrames += frameCount
            let generation = scheduleGeneration
            player.scheduleBuffer(
                buffer,
                at: nil,
                options: [],
                completionHandler: { [weak self] in
                    Task { @MainActor in
                        self?.completeScheduledBuffer(
                            frames: frameCount,
                            generation: generation
                        )
                    }
                }
            )
            player.play()
            refreshSessionState()
            state.errorMessage = nil
            updateRunningState()
        } catch {
            if !wasPlaybackRequested {
                isPlaybackRequested = false
                if !isCaptureRequested && !engine.isRunning {
                    player.stop()
                    resetScheduledFrames()
                    do {
                        try deactivateAudioSessionIfNeeded()
                    } catch {}
                }
            }
            let serviceError = Self.serviceError(error)
            state.errorMessage = serviceError.message
            refreshSessionState()
            updateRunningState()
            throw serviceError
        }
    }

    func setCaptureHandler(
        _ handler: (
            @MainActor @Sendable (_ samples: [Float], _ sampleRate: Double, _ channels: Int) -> Void
        )?
    ) {
        captureHandler = handler
    }

    func handleInterruption(_ interruption: GuestAudioInterruption) {
        switch interruption {
        case .began:
            player.pause()
            engine.pause()
            refreshSessionState()
            state.isPlaybackRunning = false
            state.isCaptureRunning = false
            state.sessionPhase = .interrupted

        case .ended(let shouldResume):
            guard shouldResume, isPlaybackRequested || isCaptureRequested else {
                if !shouldResume {
                    isPlaybackRequested = false
                    isCaptureRequested = false
                }
                player.stop()
                resetScheduledFrames()
                removeCaptureTapIfNeeded()
                engine.stop()
                do {
                    try deactivateAudioSessionIfNeeded()
                    state.errorMessage = nil
                } catch {
                    state.errorMessage = Self.message(for: error)
                }
                refreshSessionState()
                state.isPlaybackRunning = false
                state.isCaptureRunning = false
                state.sessionPhase = .stopped
                return
            }

            do {
                try configureAudioSession()
                try configureGraphIfNeeded()
                if isCaptureRequested {
                    try installCaptureTapIfNeeded()
                } else {
                    removeCaptureTapIfNeeded()
                }
                try startEngineIfNeeded()
                if isPlaybackRequested {
                    player.play()
                }
                state.errorMessage = nil
                refreshSessionState()
                updateRunningState()
            } catch {
                let serviceError = Self.serviceError(error)
                state.errorMessage = serviceError.message
                isPlaybackRequested = false
                isCaptureRequested = false
                removeCaptureTapIfNeeded()
                player.stop()
                resetScheduledFrames()
                engine.stop()
                do {
                    try deactivateAudioSessionIfNeeded()
                } catch {}
                refreshSessionState()
                state.isPlaybackRunning = false
                state.isCaptureRunning = false
                state.sessionPhase = .stopped
            }
        }
    }

    func handleRouteChange() {
        handleRouteChange(reason: nil)
    }

    func shutdown() {
        isPlaybackRequested = false
        isCaptureRequested = false
        captureHandler = nil
        player.stop()
        resetScheduledFrames()
        removeCaptureTapIfNeeded()
        engine.stop()
        do {
            try deactivateAudioSessionIfNeeded()
        } catch {}
        for token in observerTokens {
            NotificationCenter.default.removeObserver(token)
        }
        observerTokens.removeAll()
        state = .idle
    }

    // MARK: - Audio session and graph

    private func configureAudioSession() throws {
        let session = AVAudioSession.sharedInstance()
        if isCaptureRequested {
            try session.setCategory(
                .playAndRecord,
                mode: .default,
                options: [.defaultToSpeaker]
            )
        } else {
            try session.setCategory(.playback, mode: .default, options: [])
        }
        try session.setActive(true)
        isAudioSessionActive = true
    }

    private func deactivateAudioSessionIfNeeded() throws {
        guard isAudioSessionActive else { return }
        isAudioSessionActive = false
        try AVAudioSession.sharedInstance().setActive(
            false,
            options: .notifyOthersOnDeactivation
        )
    }

    private func configureGraphIfNeeded() throws {
        guard !isGraphConfigured else { return }
        guard let outputFormat else {
            throw AnixServiceError(GuestAudioPlaybackPolicy.formatMessage)
        }
        engine.attach(player)
        engine.connect(player, to: engine.mainMixerNode, format: outputFormat)
        isGraphConfigured = true
    }

    private func startEngineIfNeeded() throws {
        guard !engine.isRunning else { return }
        engine.prepare()
        try engine.start()
    }

    private func ensureCapturePermission() async throws {
        refreshSessionState()
        switch state.capturePermission {
        case .granted:
            return
        case .denied:
            let error = AnixServiceError(GuestAudioPlaybackPolicy.microphoneDeniedMessage)
            state.errorMessage = error.message
            throw error
        case .unknown:
            let granted = await requestCapturePermission()
            state.capturePermission = granted ? .granted : .denied
            guard granted else {
                let error = AnixServiceError(GuestAudioPlaybackPolicy.microphoneDeniedMessage)
                state.errorMessage = error.message
                throw error
            }
        }
    }

    private func requestCapturePermission() async -> Bool {
        await withCheckedContinuation { continuation in
            AVAudioApplication.requestRecordPermission { granted in
                continuation.resume(returning: granted)
            }
        }
    }

    private func installCaptureTapIfNeeded() throws {
        guard !isTapInstalled else { return }
        let inputNode = engine.inputNode
        let format = inputNode.outputFormat(forBus: 0)
        guard format.channelCount > 0, format.sampleRate > 0 else {
            throw AnixServiceError(GuestAudioPlaybackPolicy.inputUnavailableMessage)
        }
        inputNode.installTap(
            onBus: 0,
            bufferSize: Self.captureBufferSize,
            format: format
        ) { [weak self] buffer, _ in
            guard let samples = Self.interleavedSamples(from: buffer) else { return }
            let sampleRate = buffer.format.sampleRate
            let channels = Int(buffer.format.channelCount)
            Task { @MainActor in
                self?.deliverCapturedSamples(
                    samples,
                    sampleRate: sampleRate,
                    channels: channels
                )
            }
        }
        isTapInstalled = true
    }

    private func removeCaptureTapIfNeeded() {
        guard isTapInstalled else { return }
        engine.inputNode.removeTap(onBus: 0)
        isTapInstalled = false
    }

    private func deliverCapturedSamples(
        _ samples: [Float],
        sampleRate: Double,
        channels: Int
    ) {
        guard isCaptureRequested, isTapInstalled, engine.isRunning else { return }
        captureHandler?(samples, sampleRate, channels)
    }

    private func updateRunningState() {
        let engineRunning = engine.isRunning
        state.isPlaybackRunning = isPlaybackRequested && engineRunning
        state.isCaptureRunning = isCaptureRequested && isTapInstalled && engineRunning
        if state.isPlaybackRunning || state.isCaptureRunning {
            state.sessionPhase = .active
        } else if state.sessionPhase != .interrupted {
            state.sessionPhase = .stopped
        }
    }

    private func completeScheduledBuffer(frames: Int, generation: Int) {
        guard generation == scheduleGeneration else { return }
        scheduledFrames = max(0, scheduledFrames - frames)
    }

    private func resetScheduledFrames() {
        scheduleGeneration += 1
        scheduledFrames = 0
    }

    // MARK: - Route and interruption notifications

    private func observeAudioSession() {
        guard observerTokens.isEmpty else { return }
        let center = NotificationCenter.default
        let session = AVAudioSession.sharedInstance()

        let routeToken = center.addObserver(
            forName: AVAudioSession.routeChangeNotification,
            object: session,
            queue: .main
        ) { [weak self] notification in
            let rawReason = notification.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
            Task { @MainActor in
                let reason: AVAudioSession.RouteChangeReason? = rawReason.flatMap { raw in
                    AVAudioSession.RouteChangeReason(rawValue: raw)
                }
                self?.handleRouteChange(reason: reason)
            }
        }

        let interruptionToken = center.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: session,
            queue: .main
        ) { [weak self] notification in
            let rawType = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
            let rawOptions =
                notification.userInfo?[AVAudioSessionInterruptionOptionKey] as? UInt ?? 0
            Task { @MainActor in
                guard let rawType,
                      let type = AVAudioSession.InterruptionType(rawValue: rawType) else {
                    return
                }
                switch type {
                case .began:
                    self?.handleInterruption(.began)
                case .ended:
                    let options = AVAudioSession.InterruptionOptions(rawValue: rawOptions)
                    self?.handleInterruption(
                        .ended(shouldResume: options.contains(.shouldResume))
                    )
                @unknown default:
                    break
                }
            }
        }

        observerTokens = [routeToken, interruptionToken]
    }

    private func handleRouteChange(reason: AVAudioSession.RouteChangeReason?) {
        refreshSessionState()
        let routeLostPlayback = reason == .oldDeviceUnavailable
        if routeLostPlayback && isPlaybackRequested {
            player.pause()
            isPlaybackRequested = false
        }

        guard isPlaybackRequested || isCaptureRequested else {
            player.stop()
            resetScheduledFrames()
            removeCaptureTapIfNeeded()
            engine.stop()
            do {
                try deactivateAudioSessionIfNeeded()
            } catch {
                state.errorMessage = Self.message(for: error)
            }
            state.isPlaybackRunning = false
            state.isCaptureRunning = false
            if state.sessionPhase != .interrupted {
                state.sessionPhase = .stopped
            }
            return
        }

        guard state.sessionPhase != .interrupted else {
            state.isPlaybackRunning = false
            state.isCaptureRunning = false
            state.sessionPhase = .interrupted
            return
        }

        if !engine.isRunning {
            do {
                try configureAudioSession()
                try configureGraphIfNeeded()
                if isCaptureRequested {
                    try installCaptureTapIfNeeded()
                } else {
                    removeCaptureTapIfNeeded()
                }
                try startEngineIfNeeded()
                if isPlaybackRequested {
                    player.play()
                }
                state.errorMessage = nil
            } catch {
                state.errorMessage = Self.message(for: error)
                isPlaybackRequested = false
                isCaptureRequested = false
                removeCaptureTapIfNeeded()
                player.stop()
                resetScheduledFrames()
                engine.stop()
                do {
                    try deactivateAudioSessionIfNeeded()
                } catch {}
                refreshSessionState()
                state.isPlaybackRunning = false
                state.isCaptureRunning = false
                state.sessionPhase = .stopped
                return
            }
        } else if isPlaybackRequested {
            player.play()
        }
        updateRunningState()
    }

    // MARK: - State and helpers

    private func refreshSessionState() {
        let session = AVAudioSession.sharedInstance()
        if let portType = session.currentRoute.outputs.first?.portType {
            state.route = Self.route(for: portType)
        } else {
            state.route = .unknown
        }
        state.isInputAvailable = session.isInputAvailable
        state.capturePermission = Self.capturePermission()
    }

    private static func route(for portType: AVAudioSession.Port) -> GuestAudioOutputRoute {
        switch portType {
        case .builtInSpeaker:
            return .speaker
        case .headphones:
            return .headphones
        case .bluetoothA2DP, .bluetoothHFP, .bluetoothLE:
            return .bluetooth
        case .airPlay:
            return .airPlay
        default:
            return .unknown
        }
    }

    private static func capturePermission() -> GuestAudioCapturePermission {
        switch AVAudioApplication.shared.recordPermission {
        case .granted:
            return .granted
        case .denied:
            return .denied
        case .undetermined:
            return .unknown
        @unknown default:
            return .unknown
        }
    }

    private static func serviceError(_ error: any Error) -> AnixServiceError {
        if let serviceError = error as? AnixServiceError {
            return serviceError
        }
        let message = (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
        return AnixServiceError(message.isEmpty ? "Guest audio failed." : message)
    }

    private static func message(for error: any Error) -> String {
        serviceError(error).message
    }

    private nonisolated static func interleavedSamples(from buffer: AVAudioPCMBuffer) -> [Float]? {
        let frameCount = Int(buffer.frameLength)
        let channelCount = Int(buffer.format.channelCount)
        guard frameCount > 0, channelCount > 0 else { return [] }
        guard frameCount <= Int.max / channelCount else { return nil }
        guard let channelData = buffer.floatChannelData else { return nil }

        let total = frameCount * channelCount
        var samples = [Float](repeating: 0, count: total)
        if buffer.format.isInterleaved {
            let source = channelData[0]
            for index in 0..<total {
                samples[index] = source[index]
            }
        } else {
            for channel in 0..<channelCount {
                let source = channelData[channel]
                for frame in 0..<frameCount {
                    samples[frame * channelCount + channel] = source[frame]
                }
            }
        }
        return samples
    }
}
