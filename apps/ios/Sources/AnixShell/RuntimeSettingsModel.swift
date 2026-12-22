import Foundation
import Observation

// MARK: - Runtime settings value types

/// Graphics backend requested for guest rendering.
public enum GPUBackend: String, CaseIterable, Codable, Identifiable, Hashable, Sendable {
    case auto
    case virgl
    case venus
    case software

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .auto: "Auto"
        case .virgl: "VirGL"
        case .venus: "Venus"
        case .software: "Software"
        }
    }
}

/// How the guest is kept alive while the app is suspended.
public enum KeepAliveMode: String, CaseIterable, Codable, Identifiable, Hashable, Sendable {
    case pausedOnSuspend
    case optInAudio
    case allowedBackground

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .pausedOnSuspend: "Pause on Suspend"
        case .optInAudio: "Opt-In Audio"
        case .allowedBackground: "Allow in Background"
        }
    }

    public var detailText: String {
        switch self {
        case .pausedOnSuspend:
            "The guest pauses and checkpoints when the app is suspended."
        case .optInAudio:
            "Keeps audio sessions alive in the background while audio is active."
        case .allowedBackground:
            "Allows long-running guest work in the background when the system permits it."
        }
    }

    public var requiresBackgroundKeepAlive: Bool {
        self != .pausedOnSuspend
    }
}

/// Persisted runtime settings for the guest.
public struct RuntimeSettings: Codable, Equatable, Hashable, Sendable {
    public static let memoryOptions = [2048, 4096, 8192]
    public static let minMemoryMB = 1024
    public static let maxMemoryMB = 16384
    public static let memoryRange = minMemoryMB...maxMemoryMB
    public static let minCPUCount = 1
    public static let maxCPUCount = 4
    public static let cpuRange = minCPUCount...maxCPUCount
    public static let networkModeNote = "Guest networking is loopback-only."
    public static let defaults = RuntimeSettings()

    public var guestMemoryMB: Int
    public var guestCPUCount: Int
    public var gpuBackend: GPUBackend
    public var enableJIT: Bool
    public var audioPlaybackEnabled: Bool
    public var audioCaptureEnabled: Bool
    public var keepAliveMode: KeepAliveMode

    public init(
        guestMemoryMB: Int = 4096,
        guestCPUCount: Int = 2,
        gpuBackend: GPUBackend = .auto,
        enableJIT: Bool = false,
        audioPlaybackEnabled: Bool = true,
        audioCaptureEnabled: Bool = false,
        keepAliveMode: KeepAliveMode = .pausedOnSuspend
    ) {
        self.guestMemoryMB = guestMemoryMB
        self.guestCPUCount = guestCPUCount
        self.gpuBackend = gpuBackend
        self.enableJIT = enableJIT
        self.audioPlaybackEnabled = audioPlaybackEnabled
        self.audioCaptureEnabled = audioCaptureEnabled
        self.keepAliveMode = keepAliveMode
    }
}

// MARK: - Capabilities

/// User-facing features whose availability depends on signing, permissions,
/// and hardware.
public enum CapabilityKind: String, CaseIterable, Codable, Identifiable, Hashable, Sendable {
    case jit
    case gpuAcceleration
    case multipleScenes
    case backgroundKeepAlive
    case microphoneCapture
    case iCloudBackup
    case notifications
    case externalDisplay
    case localNetwork
    case faceID
    case appIntentsShortcuts
    case widgets
    case liveActivities
    case urlQRHandling
    case cloudKit
    case appGroups
    case fileProvider
    case associatedDomains

    public var id: String { rawValue }

    public var displayTitle: String {
        switch self {
        case .jit: "JIT Compilation"
        case .gpuAcceleration: "GPU Acceleration"
        case .multipleScenes: "Multiple Windows"
        case .backgroundKeepAlive: "Background Keep Alive"
        case .microphoneCapture: "Microphone Capture"
        case .iCloudBackup: "iCloud Backup"
        case .notifications: "Notifications"
        case .externalDisplay: "External Display"
        case .localNetwork: "Local Network"
        case .faceID: "Face ID and Biometrics"
        case .appIntentsShortcuts: "App Intents and Shortcuts"
        case .widgets: "Widgets"
        case .liveActivities: "Live Activities"
        case .urlQRHandling: "URL and QR Actions"
        case .cloudKit: "CloudKit Sync"
        case .appGroups: "App Groups"
        case .fileProvider: "FileProvider"
        case .associatedDomains: "Associated Domains"
        }
    }

    public var systemImage: String {
        switch self {
        case .jit: "bolt.fill"
        case .gpuAcceleration: "speedometer"
        case .multipleScenes: "rectangle.on.rectangle"
        case .backgroundKeepAlive: "clock"
        case .microphoneCapture: "mic.fill"
        case .iCloudBackup: "icloud"
        case .notifications: "bell.fill"
        case .externalDisplay: "display"
        case .localNetwork: "network"
        case .faceID: "faceid"
        case .appIntentsShortcuts: "square.stack.3d.up"
        case .widgets: "rectangle.3.group"
        case .liveActivities: "waveform.path.ecg.rectangle"
        case .urlQRHandling: "qrcode.viewfinder"
        case .cloudKit: "icloud.and.arrow.up"
        case .appGroups: "square.grid.2x2"
        case .fileProvider: "folder.badge.person.crop"
        case .associatedDomains: "link"
        }
    }
}

/// Result of probing one capability.
public enum CapabilityStatus: Equatable, Hashable, Sendable {
    case available
    case degraded(fallback: String)
    case unavailable(reason: String)

    public var isAvailable: Bool {
        if case .available = self { return true }
        return false
    }

    public var isDegraded: Bool {
        if case .degraded = self { return true }
        return false
    }

    public var isUnavailable: Bool {
        if case .unavailable = self { return true }
        return false
    }

    public var displayTitle: String {
        switch self {
        case .available: "Available"
        case .degraded: "Degraded"
        case .unavailable: "Unavailable"
        }
    }

    public var fallback: String? {
        guard case .degraded(let fallback) = self else { return nil }
        return fallback
    }

    public var unavailableReason: String? {
        guard case .unavailable(let reason) = self else { return nil }
        return reason
    }

    public var fallbackExplanation: String? {
        guard case .degraded(let fallback) = self else { return nil }
        return "Fallback: \(fallback)."
    }

    public var detailText: String {
        switch self {
        case .available: "Available on this device."
        case .degraded(let fallback): "Using fallback: \(fallback)."
        case .unavailable(let reason): reason
        }
    }
}

/// Probes the current build and device for feature capability statuses.
public protocol CapabilityProbing: Sendable {
    func probe() async -> [CapabilityKind: CapabilityStatus]
}

/// A placeholder capability probe used until the `anix-ios` bridge is linked.
public struct UnavailableCapabilityProbe: CapabilityProbing {
    private static let unavailableMessage = "Capability probing is not linked in this build."

    public init() {}

    public func probe() async -> [CapabilityKind: CapabilityStatus] {
        var statuses: [CapabilityKind: CapabilityStatus] = [:]
        for kind in CapabilityKind.allCases {
            statuses[kind] = .unavailable(reason: Self.unavailableMessage)
        }
        return statuses
    }
}

// MARK: - Settings service

/// Loads, saves, and resets persisted runtime settings.
public protocol RuntimeSettingsServicing: Sendable {
    func loadSettings() async throws -> RuntimeSettings
    func saveSettings(_ settings: RuntimeSettings) async throws
    func resetSettings() async throws -> RuntimeSettings
}

/// A placeholder runtime settings service used until the `anix-ios` bridge is
/// linked.
public struct UnavailableRuntimeSettingsService: RuntimeSettingsServicing {
    private static let unavailableMessage = "The runtime settings service is not linked in this build."

    public init() {}

    public func loadSettings() async throws -> RuntimeSettings {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func saveSettings(_ settings: RuntimeSettings) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func resetSettings() async throws -> RuntimeSettings {
        throw AnixServiceError(Self.unavailableMessage)
    }
}

// MARK: - Model

/// Observable state for the native Runtime Settings panel.
///
/// The model keeps the loaded settings separate from the editable draft so the
/// view can show a dirty state and discard edits. All I/O goes through injected
/// services so tests and debug runs use deterministic fixtures.
@MainActor
@Observable
public final class RuntimeSettingsModel {
    public private(set) var savedSettings: RuntimeSettings
    public var draftSettings: RuntimeSettings
    public private(set) var capabilityStatuses: [CapabilityKind: CapabilityStatus] = [:]
    public private(set) var loadState: LoadState = .idle
    public private(set) var isSaving = false
    public private(set) var isResetting = false
    public private(set) var errorMessage: String?

    private let service: any RuntimeSettingsServicing
    private let capabilityProbe: any CapabilityProbing

    public init(
        service: any RuntimeSettingsServicing = UnavailableRuntimeSettingsService(),
        capabilities: any CapabilityProbing = UnavailableCapabilityProbe(),
        initialSettings: RuntimeSettings = .defaults
    ) {
        self.service = service
        self.capabilityProbe = capabilities
        self.savedSettings = initialSettings
        self.draftSettings = initialSettings
    }

    // MARK: Derived state

    public var isLoading: Bool {
        loadState.isLoading
    }

    public var isBusy: Bool {
        isSaving || isResetting
    }

    public var isDirty: Bool {
        draftSettings != savedSettings
    }

    public var validationErrors: [String] {
        validate(draftSettings)
    }

    public var validationMessage: String? {
        validationErrors.first
    }

    public var gpuCapabilityStatus: CapabilityStatus {
        capabilityStatus(for: .gpuAcceleration)
    }

    public var jitCapabilityStatus: CapabilityStatus {
        capabilityStatus(for: .jit)
    }

    public var microphoneCapabilityStatus: CapabilityStatus {
        capabilityStatus(for: .microphoneCapture)
    }

    public var keepAliveCapabilityStatus: CapabilityStatus {
        capabilityStatus(for: .backgroundKeepAlive)
    }

    public var canEnableJIT: Bool {
        jitCapabilityStatus.isAvailable
    }

    public var canEnableAudioCapture: Bool {
        microphoneCapabilityStatus.isAvailable
    }

    public func capabilityStatus(for kind: CapabilityKind) -> CapabilityStatus {
        capabilityStatuses[kind]
            ?? .unavailable(reason: "No capability status was reported for \(kind.displayTitle).")
    }

    // MARK: Capability fallbacks

    /// The backend that will actually run. Hardware backends fall back to
    /// software unless GPU acceleration is available.
    public func effectiveGPUBackend(for settings: RuntimeSettings) -> GPUBackend {
        gpuCapabilityStatus.isAvailable ? settings.gpuBackend : .software
    }

    public var effectiveGPUBackend: GPUBackend {
        effectiveGPUBackend(for: draftSettings)
    }

    /// The keep alive behavior that will actually apply. Background modes fall
    /// back to pausing on suspend unless background keep alive is available.
    public func effectiveKeepAliveMode(for settings: RuntimeSettings) -> KeepAliveMode {
        keepAliveCapabilityStatus.isAvailable ? settings.keepAliveMode : .pausedOnSuspend
    }

    public var effectiveKeepAliveMode: KeepAliveMode {
        effectiveKeepAliveMode(for: draftSettings)
    }

    public var gpuFallbackExplanation: String? {
        let status = gpuCapabilityStatus
        guard !status.isAvailable, draftSettings.gpuBackend != .software else { return nil }
        switch status {
        case .available:
            return nil
        case .degraded:
            return "Selected GPU backend falls back to software rendering. \(status.detailText)"
        case .unavailable(let reason):
            return "GPU acceleration is unavailable; using software rendering. \(reason)"
        }
    }

    public var keepAliveFallbackExplanation: String? {
        let status = keepAliveCapabilityStatus
        guard !status.isAvailable, draftSettings.keepAliveMode != .pausedOnSuspend else { return nil }
        switch status {
        case .available:
            return nil
        case .degraded:
            return "Background keep alive falls back to Pause on Suspend. \(status.detailText)"
        case .unavailable(let reason):
            return "Background keep alive is unavailable; using Pause on Suspend. \(reason)"
        }
    }

    /// Applies capability fallbacks to settings before they are persisted.
    public func normalizedForSave(_ settings: RuntimeSettings) -> RuntimeSettings {
        var normalized = settings
        normalized.gpuBackend = effectiveGPUBackend(for: settings)
        normalized.keepAliveMode = effectiveKeepAliveMode(for: settings)
        return normalized
    }

    // MARK: Validation

    public func validate(_ settings: RuntimeSettings) -> [String] {
        var errors: [String] = []
        if !RuntimeSettings.memoryRange.contains(settings.guestMemoryMB) {
            errors.append(
                "Guest memory must be between \(RuntimeSettings.minMemoryMB) MB "
                    + "and \(RuntimeSettings.maxMemoryMB) MB."
            )
        }
        if !RuntimeSettings.cpuRange.contains(settings.guestCPUCount) {
            errors.append(
                "Guest CPUs must be between \(RuntimeSettings.minCPUCount) "
                    + "and \(RuntimeSettings.maxCPUCount)."
            )
        }

        let jit = capabilityStatus(for: .jit)
        if settings.enableJIT, !jit.isAvailable {
            errors.append("JIT cannot be enabled: \(jit.detailText) Turn JIT off to save.")
        }

        let microphone = capabilityStatus(for: .microphoneCapture)
        if settings.audioCaptureEnabled, !microphone.isAvailable {
            errors.append(
                "Microphone capture cannot be enabled: \(microphone.detailText) "
                    + "Turn audio capture off to save."
            )
        }

        let keepAlive = capabilityStatus(for: .backgroundKeepAlive)
        if keepAlive.isUnavailable, settings.keepAliveMode.requiresBackgroundKeepAlive {
            errors.append(
                "Background keep alive is unavailable while the mode is "
                    + "\(settings.keepAliveMode.displayName). \(keepAlive.detailText) "
                    + "Choose Pause on Suspend to save."
            )
        }
        return errors
    }

    // MARK: Loading, saving, and resetting

    public func load() async {
        loadState = .loading
        errorMessage = nil
        capabilityStatuses = await capabilityProbe.probe()
        do {
            let loaded = try await service.loadSettings()
            savedSettings = loaded
            draftSettings = loaded
            loadState = .loaded
        } catch {
            loadState = .failed(error.localizedDescription)
            errorMessage = error.localizedDescription
        }
    }

    @discardableResult
    public func save() async -> Bool {
        guard !isSaving, !isResetting else { return false }
        let errors = validate(draftSettings)
        guard errors.isEmpty else {
            errorMessage = errors.joined(separator: " ")
            return false
        }

        let settingsToSave = normalizedForSave(draftSettings)
        isSaving = true
        errorMessage = nil
        do {
            try await service.saveSettings(settingsToSave)
            savedSettings = settingsToSave
            draftSettings = settingsToSave
            isSaving = false
            return true
        } catch {
            isSaving = false
            errorMessage = error.localizedDescription
            return false
        }
    }

    /// Resets the persisted settings to defaults. The caller invokes this
    /// explicitly, usually after confirmation; nothing resets on load or init.
    @discardableResult
    public func resetToDefaults() async -> Bool {
        guard !isSaving, !isResetting else { return false }
        isResetting = true
        errorMessage = nil
        do {
            let defaults = try await service.resetSettings()
            savedSettings = defaults
            draftSettings = defaults
            isResetting = false
            return true
        } catch {
            isResetting = false
            errorMessage = error.localizedDescription
            return false
        }
    }

    public func discardChanges() {
        draftSettings = savedSettings
        errorMessage = nil
    }
}
