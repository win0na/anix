import AnixShell
import Foundation

// Placeholders for the services that will come from the `anix-ios` crate.
// Each one reports an unavailable state instead of pretending to succeed, so
// the shell never shows fabricated runtime, bootstrap, secret, or inventory
// data. Debug builds can opt into deterministic fixtures with `-anixFixture`.

struct UnlinkedRuntimeController: RuntimeControlling {
    func start() async throws {
        throw AnixServiceError("The anix runtime is not linked in this build.")
    }

    func stop() async throws {
        throw AnixServiceError("The anix runtime is not linked in this build.")
    }

    func reset() async throws {
        throw AnixServiceError("The anix runtime is not linked in this build.")
    }

    func status() async -> RuntimeState {
        .unavailable
    }

    func prepareForBackground() async {}
}

struct UnlinkedBootstrapService: BootstrapServicing {
    func run(progress: @escaping @concurrent @Sendable (BootstrapProgress) async -> Void) async throws {
        await progress(BootstrapProgress(fraction: 0, message: "Waiting for the anix runtime bridge"))
        throw AnixServiceError("The embedded bootstrap is not linked in this build.")
    }
}

struct UnlinkedSecretsBroker: SecretsBrokering {
    func deviceAgeKeyState() async -> DeviceAgeKeyState {
        .missing
    }

    func generateDeviceAgeKey() async throws -> RecoveryCode {
        throw AnixServiceError("The secrets broker is not linked in this build.")
    }

    func recoveryCode() async throws -> RecoveryCode {
        throw AnixServiceError("The secrets broker is not linked in this build.")
    }
}

struct UnlinkedConfigRepositoryStore: ConfigRepoStoring {
    func activeRepository() async -> ConfigRepositorySummary? {
        nil
    }

    func repositories() async -> [ConfigRepositorySummary] {
        []
    }

    func createRepository(displayName: String) async throws -> ConfigRepositorySummary {
        throw AnixServiceError("The config repository store is not linked in this build.")
    }

    func cloneRepository(remote: String) async throws -> ConfigRepositorySummary {
        throw AnixServiceError("The config repository store is not linked in this build.")
    }

    func selectRepository(id: String) async throws {
        throw AnixServiceError("The config repository store is not linked in this build.")
    }
}

struct UnlinkedHostInventoryLoader: HostInventoryLoading {
    func loadHosts() async throws -> [HostSummary] {
        []
    }
}

struct SystemClock: Clock {
    var now: Date {
        Date()
    }
}

struct UnlinkedBiometricAuthorizer: BiometricAuthorizing {
    func authorize(reason: String) async -> Bool {
        false
    }
}
