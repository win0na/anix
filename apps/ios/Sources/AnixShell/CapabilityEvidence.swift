/// Public evidence used to derive capability statuses.
///
/// Each field records something the app can observe through public iOS APIs:
/// hardware presence, permission state, bundled metadata, and Info.plist
/// declarations. Entitlement-backed capabilities are never promoted by this
/// evidence when an entitlement cannot be proven through public APIs; public
/// builds cannot inspect entitlements with private task-inspection APIs such
/// as `SecTask`.
public struct CapabilityEvidence: Equatable, Sendable {
    /// Whether the shared audio session reports an input route.
    public var hasAudioInput: Bool
    /// The current microphone capture permission.
    public var microphonePermission: GuestAudioCapturePermission
    /// Whether the device exposes a Metal device.
    public var hasMetalDevice: Bool
    /// Whether the app supports multiple scenes.
    public var supportsMultipleScenes: Bool
    /// Whether an iCloud identity token is available.
    public var hasICloudIdentity: Bool
    /// The current notification authorization.
    public var notificationAuthorization: NotificationAuthorization
    /// Whether an external display is connected.
    public var hasExternalDisplay: Bool
    /// Whether Info.plist declares a Face ID usage description.
    public var hasFaceIDUsageDescription: Bool
    /// Whether biometric authentication can be evaluated.
    public var hasBiometrics: Bool
    /// Whether App Intents metadata is bundled.
    public var hasAppIntentsMetadata: Bool
    /// Whether a WidgetKit extension is embedded.
    public var hasWidgetExtension: Bool
    /// Whether Info.plist declares Live Activities support.
    public var declaresLiveActivities: Bool
    /// Whether Live Activities are enabled in Settings.
    public var liveActivitiesEnabled: Bool
    /// Whether Info.plist registers the `anix` URL scheme.
    public var hasAnixURLScheme: Bool
    /// Whether a FileProvider extension is embedded.
    public var hasFileProviderExtension: Bool

    /// Creates evidence with conservative defaults for every input.
    public init(
        hasAudioInput: Bool = false,
        microphonePermission: GuestAudioCapturePermission = .unknown,
        hasMetalDevice: Bool = false,
        supportsMultipleScenes: Bool = false,
        hasICloudIdentity: Bool = false,
        notificationAuthorization: NotificationAuthorization = .notDetermined,
        hasExternalDisplay: Bool = false,
        hasFaceIDUsageDescription: Bool = false,
        hasBiometrics: Bool = false,
        hasAppIntentsMetadata: Bool = false,
        hasWidgetExtension: Bool = false,
        declaresLiveActivities: Bool = false,
        liveActivitiesEnabled: Bool = false,
        hasAnixURLScheme: Bool = false,
        hasFileProviderExtension: Bool = false
    ) {
        self.hasAudioInput = hasAudioInput
        self.microphonePermission = microphonePermission
        self.hasMetalDevice = hasMetalDevice
        self.supportsMultipleScenes = supportsMultipleScenes
        self.hasICloudIdentity = hasICloudIdentity
        self.notificationAuthorization = notificationAuthorization
        self.hasExternalDisplay = hasExternalDisplay
        self.hasFaceIDUsageDescription = hasFaceIDUsageDescription
        self.hasBiometrics = hasBiometrics
        self.hasAppIntentsMetadata = hasAppIntentsMetadata
        self.hasWidgetExtension = hasWidgetExtension
        self.declaresLiveActivities = declaresLiveActivities
        self.liveActivitiesEnabled = liveActivitiesEnabled
        self.hasAnixURLScheme = hasAnixURLScheme
        self.hasFileProviderExtension = hasFileProviderExtension
    }
}

/// Maps public capability evidence to the status shown in Runtime Settings.
///
/// The resolver is pure and deterministic: it never probes the system, asks
/// for permission, or calls private entitlement APIs. When an entitlement
/// cannot be proven from public evidence, the capability keeps its documented
/// fallback or unavailable status.
public enum CapabilityStatusResolver {
    /// Returns a status for every ``CapabilityKind``.
    public static func statuses(
        for evidence: CapabilityEvidence
    ) -> [CapabilityKind: CapabilityStatus] {
        var statuses: [CapabilityKind: CapabilityStatus] = [:]
        statuses.reserveCapacity(CapabilityKind.allCases.count)
        for kind in CapabilityKind.allCases {
            statuses[kind] = status(for: kind, evidence: evidence)
        }
        return statuses
    }

    private static func status(
        for kind: CapabilityKind,
        evidence: CapabilityEvidence
    ) -> CapabilityStatus {
        switch kind {
        case .jit:
            return .degraded(fallback: "Interpreter")
        case .gpuAcceleration:
            return evidence.hasMetalDevice
                ? .available
                : .degraded(fallback: "Software rendering (llvmpipe)")
        case .multipleScenes:
            return evidence.supportsMultipleScenes
                ? .available
                : .degraded(fallback: "Single window only")
        case .backgroundKeepAlive:
            // Continued processing needs an entitlement public APIs cannot
            // inspect, so keep the fixture-compatible fallback.
            return .degraded(fallback: "Paused on Suspend")
        case .microphoneCapture:
            if !evidence.hasAudioInput {
                return .unavailable(reason: "No audio input is available.")
            }
            if evidence.microphonePermission == .denied {
                return .unavailable(reason: "Microphone access is denied.")
            }
            return .available
        case .iCloudBackup:
            return evidence.hasICloudIdentity
                ? .available
                : .degraded(fallback: "Local backup only")
        case .notifications:
            if evidence.notificationAuthorization == .denied {
                return .unavailable(reason: "Notification permission is denied.")
            }
            return .available
        case .externalDisplay:
            return evidence.hasExternalDisplay
                ? .available
                : .degraded(fallback: "Mirrored display only")
        case .localNetwork:
            return .degraded(fallback: "Loopback-only guest networking")
        case .faceID:
            if !evidence.hasFaceIDUsageDescription {
                return .unavailable(reason: "Face ID usage is not declared in Info.plist.")
            }
            if !evidence.hasBiometrics {
                return .unavailable(
                    reason: "Face ID or biometrics are not available on this device."
                )
            }
            return .available
        case .appIntentsShortcuts:
            if !evidence.hasAppIntentsMetadata {
                return .unavailable(reason: "App Intents metadata is not bundled.")
            }
            return .available
        case .widgets:
            if !evidence.hasWidgetExtension {
                return .unavailable(reason: "The WidgetKit extension is not embedded.")
            }
            return .available
        case .liveActivities:
            if !evidence.declaresLiveActivities {
                return .unavailable(
                    reason: "Live Activities are not declared in Info.plist."
                )
            }
            if !evidence.liveActivitiesEnabled {
                return .unavailable(reason: "Live Activities are disabled.")
            }
            return .available
        case .urlQRHandling:
            return evidence.hasAnixURLScheme
                ? .available
                : .degraded(fallback: "In-app QR recovery only")
        case .cloudKit:
            return .unavailable(
                reason: "CloudKit requires a paid developer profile. Local storage remains available."
            )
        case .appGroups:
            return .degraded(fallback: "App container only")
        case .fileProvider:
            return evidence.hasFileProviderExtension
                ? .available
                : .degraded(fallback: "Document picker bookmarks")
        case .associatedDomains:
            return .degraded(fallback: "Manual URL entry")
        }
    }
}
