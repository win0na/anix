import Foundation

/// Background continued-processing lifecycle events reported by the host
/// service.
public enum BackgroundKeepAliveEvent: Equatable, Sendable {
    /// The system ended the continued-processing task before the guest
    /// runtime stopped.
    case expired
}

/// User-facing state of the host background keep alive task.
public enum BackgroundKeepAlivePhase: Equatable, Sendable {
    case inactive
    case active
    case expired
    case failed(String)

    public var displayName: String {
        switch self {
        case .inactive: "Inactive"
        case .active: "Active"
        case .expired: "Expired"
        case .failed: "Failed"
        }
    }

    /// The failure message when the task failed to start.
    public var errorMessage: String? {
        guard case .failed(let message) = self else { return nil }
        return message
    }
}

/// Decides when the app should request continued processing.
///
/// Only `.allowedBackground` maps to a system continued-processing task, and
/// only when the capability is fully available and the guest runtime is
/// running. `.optInAudio` still checkpoints and pauses on suspend; keeping the
/// guest alive for active audio needs a future AVAudioEngine/AVAudioSession
/// bridge.
public enum BackgroundKeepAlivePolicy {
    public static let continuedProcessingTitle = "anix runtime"
    public static let continuedProcessingSubtitle =
        "Guest runtime continues in the background"

    public static func shouldStartContinuedProcessing(
        settings: RuntimeSettings,
        capability: CapabilityStatus,
        runtimeState: RuntimeState
    ) -> Bool {
        settings.keepAliveMode == .allowedBackground
            && capability.isAvailable
            && runtimeState.isRunning
    }
}

/// Controls a host continued-processing task that keeps the guest runtime
/// alive while the app is backgrounded.
@MainActor
public protocol BackgroundKeepAliveServicing: Sendable {
    func setEventHandler(
        _ handler: (@MainActor @Sendable (BackgroundKeepAliveEvent) async -> Void)?
    )
    func start(title: String, subtitle: String) async throws
    func stop(success: Bool) async
}

/// Placeholder service used when no host continued-processing implementation
/// is linked. Starting fails without blocking the runtime.
@MainActor
public final class UnavailableBackgroundKeepAliveService: BackgroundKeepAliveServicing {
    public init() {}

    public func setEventHandler(
        _ handler: (@MainActor @Sendable (BackgroundKeepAliveEvent) async -> Void)?
    ) {}

    public func start(title: String, subtitle: String) async throws {
        throw AnixServiceError("Background keepalive is unavailable in this build.")
    }

    public func stop(success: Bool) async {}
}
