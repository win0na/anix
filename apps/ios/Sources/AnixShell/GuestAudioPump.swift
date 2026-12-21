import AnixCore
import Foundation

/// Drains guest playback from the session transport into the guest audio
/// service and forwards captured microphone audio back to the transport.
@MainActor
public final class GuestAudioPump {
    private let service: any GuestAudioServicing
    private let transport: any AnixSessionAudioTransporting
    private let interval: Duration
    private let maxPlaybackBytes: Int

    private var task: Task<Void, Never>?
    private var appliedRoute: AnixAudioBridgeRoute?
    private var appliedInputAvailable: Bool?
    private var appliedPermission: AnixAudioBridgeMicPermission?
    private var appliedSessionState: AnixAudioBridgeSessionState?

    public private(set) var isRunning = false
    public private(set) var lastError: String?
    public private(set) var playbackReads = 0
    public private(set) var playbackFramesScheduled = 0
    public private(set) var captureSubmissions = 0
    public private(set) var captureFramesSubmitted = 0

    public init(
        service: any GuestAudioServicing,
        transport: any AnixSessionAudioTransporting,
        interval: Duration = .milliseconds(20),
        maxPlaybackBytes: Int = 7680
    ) {
        self.service = service
        self.transport = transport
        self.interval = interval
        let clamped = min(max(maxPlaybackBytes, 8), 1_048_576)
        self.maxPlaybackBytes = clamped - (clamped % 8)
    }

    /// Installs the capture handler and starts the periodic pump task.
    public func start() {
        guard !isRunning else { return }
        isRunning = true
        service.setCaptureHandler { [weak self] samples, sampleRate, channels in
            guard let self, self.isRunning else { return }
            self.handleCapturedSamples(
                samples,
                sampleRate: sampleRate,
                channels: channels
            )
        }
        let interval = self.interval
        task = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                guard let isRunning = self?.isRunning, isRunning else { return }
                await self?.pumpOnce()
                do {
                    try await Task.sleep(for: interval)
                } catch {
                    return
                }
            }
        }
    }

    /// Stops the pump task and removes the capture handler.
    ///
    /// The transport is intentionally left untouched; the session owns any
    /// queued audio.
    public func stop() {
        isRunning = false
        task?.cancel()
        task = nil
        service.setCaptureHandler(nil)
    }

    /// Runs one deterministic pump tick.
    ///
    /// This can be called directly by tests even while the pump is stopped;
    /// the capture handler is still only installed by `start()`.
    public func pumpOnce() async {
        let state = service.state
        do {
            let route = Self.bridgeRoute(state.route)
            if appliedRoute != route || appliedInputAvailable != state.isInputAvailable {
                try transport.setOutputRoute(
                    route,
                    inputAvailable: state.isInputAvailable
                )
                appliedRoute = route
                appliedInputAvailable = state.isInputAvailable
            }
            let permission = Self.bridgePermission(state.capturePermission)
            if appliedPermission != permission {
                try transport.setMicrophonePermission(permission)
                appliedPermission = permission
            }
            let sessionState = Self.bridgeSessionState(state.sessionPhase)
            if appliedSessionState != sessionState {
                try transport.setSessionState(sessionState)
                appliedSessionState = sessionState
            }
        } catch {
            lastError = Self.message(for: error)
            return
        }

        if state.isPlaybackRunning && state.isActive {
            do {
                let data = try transport.readPlayback(maxBytes: maxPlaybackBytes)
                if !data.isEmpty {
                    let samples = try Self.decodePlayback(data)
                    try GuestAudioPlaybackPolicy.validatePlayback(
                        samples: samples,
                        sampleRate: GuestAudioPlaybackPolicy.hostSampleRate,
                        channels: GuestAudioPlaybackPolicy.hostChannelCount
                    )
                    try await service.schedulePlayback(
                        samples: samples,
                        sampleRate: GuestAudioPlaybackPolicy.hostSampleRate,
                        channels: GuestAudioPlaybackPolicy.hostChannelCount
                    )
                    playbackReads += 1
                    playbackFramesScheduled +=
                        samples.count / GuestAudioPlaybackPolicy.hostChannelCount
                }
            } catch {
                lastError = Self.message(for: error)
                return
            }
        }

        lastError = nil
    }

    // MARK: - Capture forwarding

    private func handleCapturedSamples(
        _ samples: [Float],
        sampleRate: Double,
        channels: Int
    ) {
        guard isRunning else { return }
        do {
            let converted = try Self.hostCapturePCM(
                samples: samples,
                sampleRate: sampleRate,
                channels: channels
            )
            guard converted.frames > 0 else { return }
            try transport.pushCapture(
                hostPCM: converted.pcm,
                guestSampleRate: 48_000,
                guestChannels: 2,
                guestFormat: .s16Le
            )
            captureSubmissions += 1
            captureFramesSubmitted += converted.frames
        } catch {
            lastError = Self.message(for: error)
        }
    }

    private static let maxCaptureFrames = 131_072

    private static func hostCapturePCM(
        samples: [Float],
        sampleRate: Double,
        channels: Int
    ) throws -> (pcm: Data, frames: Int) {
        guard !samples.isEmpty, channels == 1 || channels == 2 else {
            throw AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)
        }
        guard samples.count % channels == 0 else {
            throw AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)
        }
        guard sampleRate.isFinite, sampleRate > 0 else {
            throw AnixServiceError(GuestAudioPlaybackPolicy.formatMessage)
        }

        let hostRate = GuestAudioPlaybackPolicy.hostSampleRate
        let sourceFrames = min(samples.count / channels, maxCaptureFrames)
        guard sourceFrames > 0 else {
            throw AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)
        }

        let isHostRate = abs(sampleRate - hostRate) <= 1e-6
        let rawOutputFrames: Int
        if isHostRate {
            rawOutputFrames = sourceFrames
        } else {
            let scaledFrames = Double(sourceFrames) * hostRate / sampleRate
            if !scaledFrames.isFinite {
                rawOutputFrames = scaledFrames > 0 ? maxCaptureFrames : 0
            } else if scaledFrames <= 0 {
                rawOutputFrames = 0
            } else {
                let rounded = scaledFrames.rounded()
                rawOutputFrames = rounded >= Double(maxCaptureFrames)
                    ? maxCaptureFrames
                    : Int(rounded)
            }
        }
        let outputFrames = min(max(rawOutputFrames, 0), maxCaptureFrames)

        var pcm = Data()
        pcm.reserveCapacity(outputFrames * 2 * MemoryLayout<Float>.size)
        for frame in 0..<outputFrames {
            let left: Float
            let right: Float
            if isHostRate {
                let base = frame * channels
                left = samples[base]
                right = channels == 1 ? left : samples[base + 1]
            } else {
                let position = Double(frame) * sampleRate / hostRate
                left = interpolatedSample(
                    samples,
                    channel: 0,
                    channels: channels,
                    sourceFrames: sourceFrames,
                    position: position
                )
                if channels == 1 {
                    right = left
                } else {
                    right = interpolatedSample(
                        samples,
                        channel: 1,
                        channels: channels,
                        sourceFrames: sourceFrames,
                        position: position
                    )
                }
            }
            appendLittleEndian(left, to: &pcm)
            appendLittleEndian(right, to: &pcm)
        }
        return (pcm, outputFrames)
    }

    private static func interpolatedSample(
        _ samples: [Float],
        channel: Int,
        channels: Int,
        sourceFrames: Int,
        position: Double
    ) -> Float {
        let clamped = min(max(position, 0), Double(sourceFrames - 1))
        let lower = Int(clamped)
        let upper = min(lower + 1, sourceFrames - 1)
        let first = samples[lower * channels + channel]
        guard upper != lower else { return first }
        let fraction = Float(clamped - Double(lower))
        guard fraction != 0 else { return first }
        let second = samples[upper * channels + channel]
        return first + (second - first) * fraction
    }

    private static func appendLittleEndian(_ value: Float, to data: inout Data) {
        let bits = value.bitPattern.littleEndian
        data.append(UInt8(truncatingIfNeeded: bits))
        data.append(UInt8(truncatingIfNeeded: bits >> 8))
        data.append(UInt8(truncatingIfNeeded: bits >> 16))
        data.append(UInt8(truncatingIfNeeded: bits >> 24))
    }

    // MARK: - Playback decoding

    private static func decodePlayback(_ data: Data) throws -> [Float] {
        guard !data.isEmpty, data.count % MemoryLayout<Float>.size == 0 else {
            throw AnixServiceError(GuestAudioPlaybackPolicy.invalidBufferMessage)
        }
        return data.withUnsafeBytes { raw in
            var samples: [Float] = []
            samples.reserveCapacity(raw.count / 4)
            var offset = 0
            while offset < raw.count {
                let bits = UInt32(raw[offset])
                    | (UInt32(raw[offset + 1]) << 8)
                    | (UInt32(raw[offset + 2]) << 16)
                    | (UInt32(raw[offset + 3]) << 24)
                samples.append(Float(bitPattern: bits))
                offset += 4
            }
            return samples
        }
    }

    // MARK: - Bridge mapping

    private static func bridgeRoute(
        _ route: GuestAudioOutputRoute
    ) -> AnixAudioBridgeRoute {
        switch route {
        case .speaker:
            .speaker
        case .headphones:
            .headphones
        case .bluetooth:
            .bluetooth
        case .airPlay:
            .airPlay
        case .unknown:
            .unknown
        }
    }

    private static func bridgePermission(
        _ permission: GuestAudioCapturePermission
    ) -> AnixAudioBridgeMicPermission {
        switch permission {
        case .unknown:
            .unknown
        case .granted:
            .granted
        case .denied:
            .denied
        }
    }

    private static func bridgeSessionState(
        _ phase: GuestAudioSessionPhase
    ) -> AnixAudioBridgeSessionState {
        switch phase {
        case .active:
            .active
        case .interrupted:
            .interrupted
        case .suspended:
            .suspended
        case .stopped:
            .stopped
        }
    }

    private static func message(for error: any Error) -> String {
        if let serviceError = error as? AnixServiceError {
            return serviceError.message
        }
        let message = (error as? LocalizedError)?.errorDescription
            ?? error.localizedDescription
        return message.isEmpty ? "Guest audio pump failed." : message
    }
}
