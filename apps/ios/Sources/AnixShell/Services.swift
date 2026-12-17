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

/// A recovery payload for the device age key. The QR renderer is a placeholder
/// until the secrets broker ships.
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
