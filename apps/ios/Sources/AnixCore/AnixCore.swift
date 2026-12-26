/// The shared core for the anix iOS app.
public enum AnixCore {
    /// The shared core version.
    public static let version = "0.1.0"

    /// The runtime state until the Linux runtime bridge lands.
    public static let runtimeStatus = RuntimeStatus.unavailable
}

/// The state of the guest Linux runtime.
public enum RuntimeStatus: String, Sendable, Equatable {
    /// The runtime is not bundled in this build.
    case unavailable

    /// A short description for the app.
    public var summary: String {
        switch self {
        case .unavailable:
            "Runtime status: unavailable"
        }
    }
}
