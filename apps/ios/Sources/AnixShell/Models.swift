import Foundation

// MARK: - Identity

/// Stable identity for a workspace.
///
/// The raw UUID is stable for the lifetime of the workspace and is what scene
/// coordination uses when a workspace's windows are activated or dismissed.
public struct WorkspaceID: Hashable, Codable, Sendable {
    public let rawValue: UUID

    public init(rawValue: UUID = UUID()) {
        self.rawValue = rawValue
    }
}

/// Stable identity for one guest window scene.
///
/// `WindowGroup(for: GuestWindowID.self)` restores this value, so it must stay
/// `Codable` and `Hashable`. The value identifies the scene, not the guest
/// surface; the runtime bridge attaches a surface to it later.
public struct GuestWindowID: Hashable, Codable, Sendable {
    public let rawValue: UUID

    public init(rawValue: UUID = UUID()) {
        self.rawValue = rawValue
    }
}

// MARK: - Apps and windows

/// One launchable app shown in the dock and the launcher grid.
public struct AppDescriptor: Identifiable, Hashable, Sendable {
    public let id: String
    public var name: String
    public var systemImage: String
    public var isPinned: Bool

    public init(id: String, name: String, systemImage: String, isPinned: Bool = false) {
        self.id = id
        self.name = name
        self.systemImage = systemImage
        self.isPinned = isPinned
    }
}

public extension AppDescriptor {
    /// Placeholder guest apps until the userland package list is available.
    static let defaultCatalog: [AppDescriptor] = [
        AppDescriptor(id: "editor", name: "Editor", systemImage: "pencil"),
        AppDescriptor(id: "browser", name: "Browser", systemImage: "safari"),
        AppDescriptor(id: "notes", name: "Notes", systemImage: "note.text"),
        AppDescriptor(id: "gallery", name: "Gallery", systemImage: "photo"),
    ]
}

/// One open guest window tracked by the workspace model.
public struct GuestWindow: Identifiable, Equatable, Sendable {
    public let id: GuestWindowID
    public var appID: String
    public var title: String
    public var isRunning: Bool
    /// Whether the window belongs to the active workspace. Inactive windows
    /// keep their state but their scenes are asked to dismiss.
    public var isActive: Bool

    public init(
        id: GuestWindowID = GuestWindowID(),
        appID: String,
        title: String,
        isRunning: Bool = true,
        isActive: Bool = true
    ) {
        self.id = id
        self.appID = appID
        self.title = title
        self.isRunning = isRunning
        self.isActive = isActive
    }
}

/// A named virtual desktop that groups guest windows.
public struct Workspace: Identifiable, Equatable, Sendable {
    public let id: WorkspaceID
    public var name: String
    public var windows: [GuestWindow]

    public init(id: WorkspaceID = WorkspaceID(), name: String, windows: [GuestWindow] = []) {
        self.id = id
        self.name = name
        self.windows = windows
    }
}

/// The scene work a workspace transition asks the view layer to perform.
///
/// `dismiss` is a request: iPadOS owns scene placement and can refuse it.
/// `deactivate` lists the same windows so their content can be marked inactive
/// even when the system keeps the scene visible.
public struct SceneActivation: Equatable, Sendable {
    public var open: [GuestWindowID] = []
    public var dismiss: [GuestWindowID] = []
    public var deactivate: [GuestWindowID] = []

    public var isEmpty: Bool {
        open.isEmpty && dismiss.isEmpty && deactivate.isEmpty
    }

    public static let none = SceneActivation()

    public init() {}
}

// MARK: - Hosts

public enum HostKind: String, CaseIterable, Codable, Sendable {
    case ios
    case nixos
    case nixosWSL = "nixos-wsl"
    case darwin
    case windows

    public var displayName: String {
        switch self {
        case .ios: "iOS"
        case .nixos: "NixOS"
        case .nixosWSL: "NixOS WSL"
        case .darwin: "macOS"
        case .windows: "Windows"
        }
    }

    public var systemImage: String {
        switch self {
        case .ios: "iphone"
        case .nixos: "desktopcomputer"
        case .nixosWSL: "terminal"
        case .darwin: "laptopcomputer"
        case .windows: "pc"
        }
    }
}

public enum HostStatus: String, CaseIterable, Codable, Sendable {
    case online
    case offline
    case unknown

    public var displayName: String {
        switch self {
        case .online: "Online"
        case .offline: "Offline"
        case .unknown: "Unknown"
        }
    }
}

/// One inventory entry as the app displays it.
public struct HostSummary: Identifiable, Hashable, Sendable {
    public let id: String
    public var name: String
    public var kind: HostKind
    public var status: HostStatus

    public init(id: String? = nil, name: String, kind: HostKind, status: HostStatus = .unknown) {
        self.id = id ?? name
        self.name = name
        self.kind = kind
        self.status = status
    }
}

// MARK: - Config repository

/// The active config repository. One repository is active per device.
public struct ConfigRepositorySummary: Identifiable, Hashable, Sendable {
    public let id: String
    public var displayName: String
    public var location: String
    public var remote: String?

    public init(
        id: String = UUID().uuidString,
        displayName: String,
        location: String,
        remote: String? = nil
    ) {
        self.id = id
        self.displayName = displayName
        self.location = location
        self.remote = remote
    }
}

// MARK: - Runtime and bootstrap

public enum RuntimeState: Equatable, Sendable {
    case unavailable
    case stopped
    case starting
    case running
    case stopping
    case failed(String)

    public var displayName: String {
        switch self {
        case .unavailable: "Unavailable"
        case .stopped: "Stopped"
        case .starting: "Starting"
        case .running: "Running"
        case .stopping: "Stopping"
        case .failed(let message): "Failed: \(message)"
        }
    }

    public var isRunning: Bool {
        self == .running
    }
}

public struct BootstrapProgress: Equatable, Sendable {
    public var fraction: Double
    public var message: String

    public init(fraction: Double, message: String) {
        self.fraction = fraction
        self.message = message
    }
}

public enum BootstrapState: Equatable, Sendable {
    case idle
    case running(BootstrapProgress)
    case failed(String)
    case complete

    public var isRunning: Bool {
        if case .running = self { return true }
        return false
    }
}

public enum LoadState: Equatable, Sendable {
    case idle
    case loading
    case loaded
    case failed(String)

    public var isLoading: Bool {
        self == .loading
    }

    public var errorMessage: String? {
        if case .failed(let message) = self { return message }
        return nil
    }
}

// MARK: - Lifecycle

/// A scene-agnostic view of `ScenePhase` so the model stays testable.
public enum AppLifecyclePhase: String, Equatable, Sendable, CaseIterable {
    case active
    case inactive
    case background
}

// MARK: - Wizard

/// The required first-run wizard steps for the local device.
public enum WizardStep: Int, CaseIterable, Equatable, Sendable {
    case configRepository = 0
    case deviceHostName
    case deviceKey
    case bootstrap

    public var title: String {
        switch self {
        case .configRepository: "Config repository"
        case .deviceHostName: "Device name"
        case .deviceKey: "Device key"
        case .bootstrap: "Bootstrap"
        }
    }
}

public enum WizardState: Equatable, Sendable {
    case active(WizardStep)
    case ready

    public var step: WizardStep? {
        if case .active(let step) = self { return step }
        return nil
    }
}

// MARK: - Launch

public enum LaunchPhase: Equatable, Sendable {
    case launching
    case wizard
    case desktop
}

/// The device form factor that seeds the local host name.
public enum DeviceKind: Equatable, Sendable {
    case phone
    case pad

    public var defaultHostName: String {
        switch self {
        case .phone: "aphone"
        case .pad: "apad"
        }
    }
}

/// Compact system status shown in the top panel and the hub launcher.
public struct SystemStatus: Equatable, Sendable {
    public var networkAvailable: Bool
    public var batteryLevel: Double?
    public var memoryLimitBytes: UInt64?
    public var isLowPowerMode: Bool

    public init(
        networkAvailable: Bool = true,
        batteryLevel: Double? = nil,
        memoryLimitBytes: UInt64? = nil,
        isLowPowerMode: Bool = false
    ) {
        self.networkAvailable = networkAvailable
        self.batteryLevel = batteryLevel
        self.memoryLimitBytes = memoryLimitBytes
        self.isLowPowerMode = isLowPowerMode
    }
}
