import Foundation

/// A plain, localizable service error.
///
/// The real services cross the `anix-ios` FFI and map its status codes into
/// this type; fixtures throw it directly.
public struct AnixServiceError: LocalizedError, Equatable, Sendable {
    public let message: String

    public init(_ message: String) {
        self.message = message
    }

    public var errorDescription: String? {
        message
    }
}

// MARK: - Runtime

/// Controls the guest Linux runtime.
///
/// The real implementation lives in the `anix-ios` crate and wraps the
/// `AnixSession` FFI. Fixtures in this module implement the same contract for
/// tests and debug launch arguments.
public protocol RuntimeControlling: Sendable {
    func start() async throws
    func stop() async throws
    func reset() async throws
    func status() async -> RuntimeState

    /// Checkpoints guest state and releases guest file locks before the app is
    /// suspended. Called when every connected scene is in the background.
    func prepareForBackground() async

    /// Resumes guest state after a checkpoint when the app returns to the
    /// foreground.
    func resumeAfterBackground() async
}

public extension RuntimeControlling {
    /// Default no-op for controllers that do not suspend guest state.
    func resumeAfterBackground() async {}
}

/// Reports runtime state transitions to the app model.
///
/// Controllers call the handler after changing state so the model can refresh
/// audio, media, and background keepalive when the guest exits or fails.
@MainActor
public protocol RuntimeStateReporting: AnyObject {
    var onStateChange: (@MainActor @Sendable (RuntimeState) async -> Void)? { get set }
}

// MARK: - Bootstrap

/// Installs the embedded userland, Nix, and CLI.
///
/// The real implementation lives in `anix-ios`; it verifies the sealed archive
/// manifest, extracts into a versioned directory, and switches the atomic
/// pointer. Progress is delivered through the callback so the wizard can stay
/// responsive while the work runs in the background.
public protocol BootstrapServicing: Sendable {
    func run(progress: @escaping @Sendable (BootstrapProgress) async -> Void) async throws
}

// MARK: - Secrets

public enum DeviceAgeKeyState: Equatable, Sendable {
    case missing
    case present
}

/// A recovery payload for the device age key, rendered as a QR code for offline
/// recovery.
public struct RecoveryCode: Equatable, Sendable {
    public let payload: String

    public init(payload: String) {
        self.payload = payload
    }
}

/// Owns the device age X25519 key and its recovery export.
///
/// The real implementation lives in `anix-ios`: the private key stays in the
/// Keychain behind biometric access and never enters the guest.
public protocol SecretsBrokering: Sendable {
    func deviceAgeKeyState() async -> DeviceAgeKeyState
    func generateDeviceAgeKey() async throws -> RecoveryCode
    func recoveryCode() async throws -> RecoveryCode
}

// MARK: - Config repository

/// Stores config repository checkouts. Exactly one repository is active.
///
/// The real implementation lives in `anix-ios` and gives each repository its
/// own namespace for overrides, guest data, and caches.
public protocol ConfigRepoStoring: Sendable {
    func activeRepository() async -> ConfigRepositorySummary?
    func repositories() async -> [ConfigRepositorySummary]
    func createRepository(displayName: String) async throws -> ConfigRepositorySummary
    func cloneRepository(remote: String) async throws -> ConfigRepositorySummary
    func selectRepository(id: String) async throws
}

// MARK: - Inventory

/// Loads the merged host inventory.
///
/// The real implementation lives in `anix-ios` and merges the committed
/// inventory file, the local override, and the device-local iOS entry.
public protocol HostInventoryLoading: Sendable {
    func loadHosts() async throws -> [HostSummary]
}

/// Adds a new host entry and its seeded local preferences.
public protocol HostCreationServicing: Sendable {
    func createHost(_ seed: HostCreationSeed) async throws -> HostSummary
}

public struct UnavailableHostCreationService: HostCreationServicing {
    public init() {}

    public func createHost(_ seed: HostCreationSeed) async throws -> HostSummary {
        throw AnixServiceError("The host creation service is not linked in this build.")
    }
}

/// Moves legacy shared secrets into fresh per-host SOPS files.
public protocol SecretMigrationServicing: Sendable {
    func pendingMigrationRequest() async throws -> SecretMigrationRequest?
    func migrate(_ request: SecretMigrationRequest) async throws -> SecretMigrationReceipt
}

public extension SecretMigrationServicing {
    func pendingMigrationRequest() async throws -> SecretMigrationRequest? {
        nil
    }
}

public struct UnavailableSecretMigrationService: SecretMigrationServicing {
    public init() {}

    public func migrate(_ request: SecretMigrationRequest) async throws -> SecretMigrationReceipt {
        throw AnixServiceError("The secret migration service is not linked in this build.")
    }
}

/// Applies per-host recipient changes and rewraps affected secret files.
public protocol SecretLifecycleServicing: Sendable {
    func apply(_ plan: SecretLifecyclePlan) async throws -> SecretLifecycleReceipt
}

public struct UnavailableSecretLifecycleService: SecretLifecycleServicing {
    public init() {}

    public func apply(_ plan: SecretLifecyclePlan) async throws -> SecretLifecycleReceipt {
        throw AnixServiceError("The secret lifecycle service is not linked in this build.")
    }
}

// MARK: - Files

/// Lists, searches, and mutates files for the unified native file browser.
///
/// `SystemFileBrowserService` reads the guest filesystem root through the
/// `anix-ios` files bridge over FFI in read-only mode; fixtures provide
/// deterministic trees for tests and debug runs.
public protocol FileBrowserServicing: Sendable {
    func rootPath(for location: FileBrowserLocation) async throws -> String
    func listDirectory(_ path: String) async throws -> [FileEntry]
    func search(_ query: String, in directory: String) async throws -> [FileEntry]
    func rename(_ path: String, to newName: String) async throws
    func move(_ paths: [String], to directory: String) async throws
    func copy(_ paths: [String], to directory: String) async throws
    func delete(_ paths: [String]) async throws
    func prepareShareItems(for paths: [String], in directory: URL) async throws -> [URL]
}

public extension FileBrowserServicing {
    func prepareShareItems(for paths: [String], in directory: URL) async throws -> [URL] {
        throw AnixServiceError("Sharing is unavailable until the file browser service is linked.")
    }
}

/// A placeholder file service used until the `anix-ios` bridge is linked.
public struct UnavailableFileBrowserService: FileBrowserServicing {
    private static let unavailableMessage = "The file browser service is not linked in this build."

    public init() {}

    public func rootPath(for location: FileBrowserLocation) async throws -> String {
        throw AnixServiceError("\(location.title) is unavailable until the file browser service is linked.")
    }

    public func listDirectory(_ path: String) async throws -> [FileEntry] {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func search(_ query: String, in directory: String) async throws -> [FileEntry] {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func rename(_ path: String, to newName: String) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func move(_ paths: [String], to directory: String) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func copy(_ paths: [String], to directory: String) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func delete(_ paths: [String]) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }
}

// MARK: - Terminal

/// Opens and drives local guest terminals and SSH sessions.
///
/// The real implementation will bridge guest PTYs and the SSH transport over
/// `anix-ios`; `UnavailableTerminalService` reports the missing bridge and
/// debug fixtures provide deterministic transcripts.
public protocol TerminalSessionServicing: Sendable {
    func openLocalShell(id: TerminalTabID) async throws
    func openSSH(id: TerminalTabID, target: String) async throws
    func write(_ input: String, to id: TerminalTabID) async throws
    func readOutput(from id: TerminalTabID) async throws -> TerminalSessionOutput
    func resize(id: TerminalTabID, size: TerminalSize) async throws
    func close(id: TerminalTabID) async throws
}

/// A placeholder terminal service used until the `anix-ios` bridge exports
/// PTY and SSH session control.
public struct UnavailableTerminalService: TerminalSessionServicing {
    private static let unavailableMessage = "The terminal service is not linked in this build."

    public init() {}

    public func openLocalShell(id: TerminalTabID) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func openSSH(id: TerminalTabID, target: String) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func write(_ input: String, to id: TerminalTabID) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func readOutput(from id: TerminalTabID) async throws -> TerminalSessionOutput {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func resize(id: TerminalTabID, size: TerminalSize) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func close(id: TerminalTabID) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }
}

// MARK: - Host hub

/// Loads host details, doctor checks, and logs, and runs host actions.
///
/// The real implementation will bridge host status, doctor, and rebuild
/// commands over `anix-ios`; `UnavailableHostHubService` reports the missing
/// bridge and debug fixtures provide deterministic hosts, checks, and logs.
public protocol HostHubServicing: Sendable {
    func loadDetail(for hostID: String) async throws -> HostDetail
    func loadDoctorChecks(for hostID: String) async throws -> [HostDoctorCheck]
    func loadLogs(for hostID: String) async throws -> [HostLogLine]
    func runDoctor(
        for hostID: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async throws -> [HostDoctorCheck]
    func rebuild(
        for hostID: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async throws
}

/// A placeholder host hub service used until the `anix-ios` bridge is linked.
public struct UnavailableHostHubService: HostHubServicing {
    private static let unavailableMessage = "The host hub service is not linked in this build."

    public init() {}

    public func loadDetail(for hostID: String) async throws -> HostDetail {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func loadDoctorChecks(for hostID: String) async throws -> [HostDoctorCheck] {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func loadLogs(for hostID: String) async throws -> [HostLogLine] {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func runDoctor(
        for hostID: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async throws -> [HostDoctorCheck] {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func rebuild(
        for hostID: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }
}

// MARK: - Provisioning

/// Runs a host onboarding flow: preflight the target, verify its SSH host
/// key, and execute the installer.
///
/// The real implementation will bridge provisioning over `anix-ios`;
/// `UnavailableHostProvisioningService` reports the missing bridge and debug
/// fixtures provide deterministic preflight and installer output.
public protocol HostProvisioningServicing: Sendable {
    func preflight(for target: ProvisioningTarget) async throws -> ProvisioningPreflight
    func hostKey(for target: ProvisioningTarget) async throws -> String
    func installerArtifact(for target: ProvisioningTarget) async throws -> InstallerArtifact
    func downloadInstaller(_ artifact: InstallerArtifact) async throws -> Data
    func run(
        target: ProvisioningTarget,
        hostKey: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async throws
}

/// A placeholder provisioning service used until the `anix-ios` bridge is linked.
public struct UnavailableHostProvisioningService: HostProvisioningServicing {
    private static let unavailableMessage =
        "The host provisioning service is not linked in this build."

    public init() {}

    public func preflight(for target: ProvisioningTarget) async throws -> ProvisioningPreflight {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func hostKey(for target: ProvisioningTarget) async throws -> String {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func installerArtifact(for target: ProvisioningTarget) async throws -> InstallerArtifact {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func downloadInstaller(_ artifact: InstallerArtifact) async throws -> Data {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func run(
        target: ProvisioningTarget,
        hostKey: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }
}

// MARK: - SOPS recipients

/// Loads and edits the per-host age recipients used by SOPS.
///
/// The real implementation will read and update `.sops.yaml` in the active
/// config repository; `UnavailableSopsRecipientService` reports the missing
/// bridge and debug fixtures provide an in-memory roster.
public protocol SopsRecipientServicing: Sendable {
    func recipients() async throws -> [SopsRecipient]
    func addRecipient(hostName: String, publicKey: String) async throws -> SopsRecipient
    func rotateRecipient(hostName: String, publicKey: String) async throws -> SopsRecipient
    func removeRecipient(hostName: String) async throws
}

/// A placeholder SOPS recipient service used until the bridge is linked.
public struct UnavailableSopsRecipientService: SopsRecipientServicing {
    private static let unavailableMessage =
        "The SOPS recipient service is not linked in this build."

    public init() {}

    public func recipients() async throws -> [SopsRecipient] {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func addRecipient(hostName: String, publicKey: String) async throws -> SopsRecipient {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func rotateRecipient(hostName: String, publicKey: String) async throws -> SopsRecipient {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func removeRecipient(hostName: String) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }
}

// MARK: - Account defaults

/// Loads, saves, and syncs the account defaults document.
///
/// The real implementation stores defaults in local app settings and syncs
/// through iCloud only when the signed app has the entitlement.
public protocol AccountDefaultsStoring: Sendable {
    func load() async throws -> AccountDefaultsDocument
    func save(_ document: AccountDefaultsDocument) async throws
    func syncAvailability() async -> AccountDefaultsSyncAvailability
    func sync(local: AccountDefaultsDocument) async throws -> AccountDefaultsSyncResult
}

/// A placeholder account defaults store used until the app services are linked.
public struct UnavailableAccountDefaultsStore: AccountDefaultsStoring {
    private static let unavailableMessage =
        "The account defaults service is not linked in this build."

    public init() {}

    public func load() async throws -> AccountDefaultsDocument {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func save(_ document: AccountDefaultsDocument) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func syncAvailability() async -> AccountDefaultsSyncAvailability {
        AccountDefaultsSync.availability(iCloudEntitled: false)
    }

    public func sync(local: AccountDefaultsDocument) async throws -> AccountDefaultsSyncResult {
        throw AnixServiceError(Self.unavailableMessage)
    }
}

// MARK: - Backup

/// Stores config, settings, and selected guest home backup snapshots.
///
/// The real implementation writes to the iCloud container when entitled and
/// keeps local backups otherwise.
public protocol BackupServicing: Sendable {
    func store(
        _ manifest: BackupManifest,
        iCloudStatus: CapabilityStatus
    ) async throws -> BackupReceipt
}

/// A placeholder backup service used until the app services are linked.
public struct UnavailableBackupService: BackupServicing {
    public init() {}

    public func store(
        _ manifest: BackupManifest,
        iCloudStatus: CapabilityStatus
    ) async throws -> BackupReceipt {
        throw AnixServiceError("The backup service is not linked in this build.")
    }
}

// MARK: - Platform services

/// A testable wall clock.
public protocol Clock: Sendable {
    var now: Date { get }
}

/// Requests biometric approval for sensitive operations.
///
/// The real implementation lives in the app target over LocalAuthentication;
/// fixtures approve or deny deterministically.
public protocol BiometricAuthorizing: Sendable {
    func authorize(reason: String) async -> Bool
}

// MARK: - Widgets

/// A no-op snapshot store used by tests and builds without an app group.
public struct UnavailableWidgetSnapshotStore: WidgetSnapshotStoring {
    public init() {}

    public func save(_ snapshot: WidgetSnapshot) throws {}

    public func load() -> WidgetSnapshot? {
        nil
    }
}

/// Asks WidgetKit to reload the status widget after the snapshot changes.
///
/// The real implementation lives in the app target over WidgetKit; fixtures
/// record reloads without touching WidgetCenter.
@MainActor
public protocol WidgetTimelineReloading: Sendable {
    func reload()
}

/// A no-op reloader used when the widget extension is unavailable.
@MainActor
public final class UnavailableWidgetTimelineReloader: WidgetTimelineReloading {
    public init() {}

    public func reload() {}
}
