import Foundation

/// The output route currently used by the guest audio bridge.
public enum GuestAudioOutputRoute: String, CaseIterable, Codable, Identifiable, Hashable, Sendable {
    case speaker
    case headphones
    case bluetooth
    case airPlay
    case unknown

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .speaker: "Speaker"
        case .headphones: "Headphones"
        case .bluetooth: "Bluetooth"
        case .airPlay: "AirPlay"
        case .unknown: "Unknown"
        }
    }
}

/// The lifecycle phase of the guest audio session.
public enum GuestAudioSessionPhase: String, CaseIterable, Codable, Identifiable, Hashable, Sendable {
    case active
    case interrupted
    case suspended
    case stopped

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .active: "Active"
        case .interrupted: "Interrupted"
        case .suspended: "Suspended"
        case .stopped: "Stopped"
        }
    }
}

/// The microphone permission state for guest audio capture.
public enum GuestAudioCapturePermission:
    String, CaseIterable, Codable, Identifiable, Hashable, Sendable
{
    case unknown
    case granted
    case denied

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .unknown: "Unknown"
        case .granted: "Granted"
        case .denied: "Denied"
        }
    }
}

/// A snapshot of the guest audio bridge state.
public struct GuestAudioState: Equatable, Sendable {
    public var isPlaybackRunning: Bool
    public var isCaptureRunning: Bool
    public var route: GuestAudioOutputRoute
    public var sessionPhase: GuestAudioSessionPhase
    public var capturePermission: GuestAudioCapturePermission
    public var isInputAvailable: Bool
    public var errorMessage: String?

    public init(
        isPlaybackRunning: Bool = false,
        isCaptureRunning: Bool = false,
        route: GuestAudioOutputRoute = .unknown,
        sessionPhase: GuestAudioSessionPhase = .stopped,
        capturePermission: GuestAudioCapturePermission = .unknown,
        isInputAvailable: Bool = false,
        errorMessage: String? = nil
    ) {
        self.isPlaybackRunning = isPlaybackRunning
        self.isCaptureRunning = isCaptureRunning
        self.route = route
        self.sessionPhase = sessionPhase
        self.capturePermission = capturePermission
        self.isInputAvailable = isInputAvailable
        self.errorMessage = errorMessage
    }

    public static let idle = GuestAudioState()

    public var isActive: Bool { sessionPhase == .active }

    public var routeDisplayName: String { route.displayName }
}

/// Interruption events delivered by the system audio session.
public enum GuestAudioInterruption: Equatable, Sendable {
    case began
    case ended(shouldResume: Bool)
}

/// Validation and shared constants for guest audio playback buffers.
///
/// Playback buffers are interleaved float32 PCM. Stereo buffers are laid out
/// as `[left0, right0, left1, right1, ...]`; mono buffers are
/// `[sample0, sample1, ...]` and are duplicated to both output channels. The
/// host target is 48 kHz stereo float32. Capture callbacks use the same
/// interleaved layout at the input hardware sample rate and channel count.
///
/// Each playback buffer may contain at most `maxFramesPerBuffer` frames, and
/// pending playback buffers may contain at most `maxScheduledFrames` frames in
/// total.
public enum GuestAudioPlaybackPolicy {
    public static let hostSampleRate: Double = 48_000
    public static let hostChannelCount = 2
    /// Maximum frames accepted in a single playback buffer (one second at 48 kHz).
    public static let maxFramesPerBuffer = 48_000
    /// Maximum frames allowed across pending playback buffers (four seconds at 48 kHz).
    public static let maxScheduledFrames = 192_000
    public static let unavailableMessage = "Guest audio is unavailable until the runtime is linked."
    public static let microphoneDeniedMessage = "Microphone access is denied."
    public static let inputUnavailableMessage = "No audio input is available."
    public static let invalidBufferMessage = "Invalid playback buffer."
    public static let formatMessage = "Guest audio must be 48 kHz stereo float32."
    public static let oversizedBufferMessage =
        "Playback buffer exceeds the 48000-frame limit."
    public static let scheduledLimitMessage =
        "Scheduled playback exceeds the 192000-frame limit."

    public static func validatePlayback(
        samples: [Float],
        sampleRate: Double,
        channels: Int,
        scheduledFrames: Int = 0
    ) throws {
        guard channels > 0,
              sampleRate.isFinite,
              sampleRate > 0,
              !samples.isEmpty,
              samples.count % channels == 0 else {
            throw AnixServiceError(invalidBufferMessage)
        }
        guard sampleRate == hostSampleRate, channels <= hostChannelCount else {
            throw AnixServiceError(formatMessage)
        }
        let frameCount = samples.count / channels
        guard frameCount <= maxFramesPerBuffer else {
            throw AnixServiceError(oversizedBufferMessage)
        }
        guard scheduledFrames >= 0, scheduledFrames <= maxScheduledFrames - frameCount else {
            throw AnixServiceError(scheduledLimitMessage)
        }
    }
}

/// Bridges guest playback and microphone capture through the host audio
/// session.
@MainActor
public protocol GuestAudioServicing: AnyObject, Sendable {
    var state: GuestAudioState { get }

    func setPlaybackEnabled(_ enabled: Bool) async

    func setCaptureEnabled(_ enabled: Bool) async throws

    /// Schedules interleaved float32 PCM for playback on the host output.
    func schedulePlayback(samples: [Float], sampleRate: Double, channels: Int) async throws

    func setCaptureHandler(
        _ handler: (@MainActor @Sendable (_ samples: [Float], _ sampleRate: Double, _ channels: Int) -> Void)?
    )

    func handleInterruption(_ interruption: GuestAudioInterruption)

    func handleRouteChange()

    func shutdown()
}

/// Placeholder service used when the guest audio runtime is not linked.
@MainActor
public final class UnavailableGuestAudioService: GuestAudioServicing {
    public private(set) var state: GuestAudioState = .idle

    public init() {}

    public func setPlaybackEnabled(_ enabled: Bool) async {
        state.isPlaybackRunning = false
        state.sessionPhase = .stopped
        state.errorMessage = enabled
            ? GuestAudioPlaybackPolicy.unavailableMessage
            : nil
    }

    public func setCaptureEnabled(_ enabled: Bool) async throws {
        guard enabled else {
            state.isCaptureRunning = false
            state.errorMessage = nil
            state.sessionPhase = state.isPlaybackRunning ? .active : .stopped
            return
        }
        let error = AnixServiceError(GuestAudioPlaybackPolicy.unavailableMessage)
        state.isCaptureRunning = false
        state.errorMessage = error.message
        state.sessionPhase = state.isPlaybackRunning ? .active : .stopped
        throw error
    }

    public func schedulePlayback(samples: [Float], sampleRate: Double, channels: Int) async throws {
        let error = AnixServiceError(GuestAudioPlaybackPolicy.unavailableMessage)
        state.errorMessage = error.message
        throw error
    }

    public func setCaptureHandler(
        _ handler: (@MainActor @Sendable (_ samples: [Float], _ sampleRate: Double, _ channels: Int) -> Void)?
    ) {}

    public func handleInterruption(_ interruption: GuestAudioInterruption) {}

    public func handleRouteChange() {}

    public func shutdown() {
        state = .idle
    }
}
