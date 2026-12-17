#if DEBUG
import Foundation

// Deterministic doubles for unit tests and simulator UI runs. Every fixture
// type is DEBUG-only so release builds carry none of this code. The launch
// arguments are parsed here and wired by `FixtureContainer`.

/// Debug launch arguments understood by the app.
///
/// Any recognized `-anix*` argument selects the fixture container so UI tests
/// can pass a single flag without naming `-anixFixture` every time. Wide
/// argument handling (`-anixWideLayout`, appearance) belongs to the UI test
/// harness later.
public struct LaunchOptions: Equatable, Sendable {
    public static let fixtureArgument = "-anixFixture"
    public static let skipBootstrapArgument = "-anixSkipBootstrap"
    public static let fixtureInventoryArgument = "-anixFixtureInventory"
    public static let disableBiometricsArgument = "-anixDisableBiometrics"
    public static let disableNetworkArgument = "-anixDisableNetwork"

    public var fixture: Bool
    public var skipBootstrap: Bool
    public var fixtureInventory: Bool
    public var disableBiometrics: Bool
    public var disableNetwork: Bool

    public var useFixtures: Bool {
        fixture || skipBootstrap || fixtureInventory || disableBiometrics || disableNetwork
    }

    public init(arguments: [String] = ProcessInfo.processInfo.arguments) {
        let arguments = Set(arguments)
        self.fixture = arguments.contains(Self.fixtureArgument)
        self.skipBootstrap = arguments.contains(Self.skipBootstrapArgument)
        self.fixtureInventory = arguments.contains(Self.fixtureInventoryArgument)
        self.disableBiometrics = arguments.contains(Self.disableBiometricsArgument)
        self.disableNetwork = arguments.contains(Self.disableNetworkArgument)
    }
}

// MARK: - Fixture services

public struct FixtureClock: Clock {
    public var now: Date

    public init(now: Date = Date(timeIntervalSince1970: 1_767_000_000)) {
        self.now = now
    }
}

public actor FixtureRuntimeController: RuntimeControlling {
    public private(set) var state: RuntimeState
    public private(set) var startCount = 0
    public private(set) var stopCount = 0
    public private(set) var resetCount = 0
    public private(set) var backgroundPreparations = 0

    public init(state: RuntimeState = .running) {
        self.state = state
    }

    public func start() async throws {
        startCount += 1
        state = .running
    }

    public func stop() async throws {
        stopCount += 1
        state = .stopped
    }

    public func reset() async throws {
        resetCount += 1
        state = .stopped
    }

    public func status() async -> RuntimeState {
        state
    }

    public func prepareForBackground() async {
        backgroundPreparations += 1
    }
}

public actor FixtureBootstrapService: BootstrapServicing {
    public private(set) var runCount = 0
    private let steps: [BootstrapProgress]
    private let failsFirstRun: Bool

    public init(
        steps: [BootstrapProgress] = [
            BootstrapProgress(fraction: 0.2, message: "Unpacking userland"),
            BootstrapProgress(fraction: 0.55, message: "Installing Nix"),
            BootstrapProgress(fraction: 0.85, message: "Linking the anix CLI"),
            BootstrapProgress(fraction: 1.0, message: "Ready"),
        ],
        failsFirstRun: Bool = false
    ) {
        self.steps = steps
        self.failsFirstRun = failsFirstRun
    }

    public func run(progress: @escaping @Sendable (BootstrapProgress) async -> Void) async throws {
        runCount += 1
        for step in steps {
            await progress(step)
        }
        if failsFirstRun && runCount == 1 {
            throw AnixServiceError("The fixture bootstrap failed once.")
        }
    }
}

public actor FixtureSecretsBroker: SecretsBrokering {
    public private(set) var state: DeviceAgeKeyState
    public private(set) var generated: RecoveryCode?

    public init(state: DeviceAgeKeyState = .missing) {
        self.state = state
    }

    public func deviceAgeKeyState() async -> DeviceAgeKeyState {
        state
    }

    public func generateDeviceAgeKey() async throws -> RecoveryCode {
        let code = RecoveryCode(payload: "anix-age:fixture-device-key")
        generated = code
        state = .present
        return code
    }

    public func recoveryCode() async throws -> RecoveryCode {
        if let generated {
            return generated
        }
        throw AnixServiceError("No device age key exists yet.")
    }
}

public actor FixtureConfigRepositoryStore: ConfigRepoStoring {
    public private(set) var active: ConfigRepositorySummary?
    public private(set) var created: [ConfigRepositorySummary] = []
    public private(set) var cloned: [ConfigRepositorySummary] = []

    public init(active: ConfigRepositorySummary? = nil) {
        self.active = active
    }

    public func activeRepository() async -> ConfigRepositorySummary? {
        active
    }

    public func createRepository(displayName: String) async throws -> ConfigRepositorySummary {
        let repository = ConfigRepositorySummary(
            displayName: displayName,
            location: "fixture://config/\(displayName)"
        )
        created.append(repository)
        active = repository
        return repository
    }

    public func cloneRepository(remote: String) async throws -> ConfigRepositorySummary {
        let repository = ConfigRepositorySummary(
            displayName: "Cloned Config",
            location: "fixture://config/clone",
            remote: remote
        )
        cloned.append(repository)
        active = repository
        return repository
    }

    public func selectRepository(id: String) async throws {
        if active?.id == id { return }
        if let match = (created + cloned).first(where: { $0.id == id }) {
            active = match
            return
        }
        throw AnixServiceError("Unknown fixture repository \(id).")
    }
}

public struct FixtureHostInventory: HostInventoryLoading {
    public var hosts: [HostSummary]

    public init(hosts: [HostSummary] = []) {
        self.hosts = hosts
    }

    public func loadHosts() async throws -> [HostSummary] {
        hosts
    }
}

public actor FixtureBiometricAuthorizer: BiometricAuthorizing {
    public private(set) var requests: [String] = []
    private let allows: Bool

    public init(allows: Bool = true) {
        self.allows = allows
    }

    public func authorize(reason: String) async -> Bool {
        requests.append(reason)
        return allows
    }
}

// MARK: - Container

/// Wires fixture services from debug launch arguments.
@MainActor
public struct FixtureContainer {
    public let options: LaunchOptions
    public let runtime: FixtureRuntimeController
    public let bootstrap: FixtureBootstrapService
    public let secrets: FixtureSecretsBroker
    public let configRepository: FixtureConfigRepositoryStore
    public let inventory: FixtureHostInventory
    public let clock: FixtureClock
    public let biometrics: FixtureBiometricAuthorizer

    public init(
        arguments: [String] = ProcessInfo.processInfo.arguments,
        clock: FixtureClock = FixtureClock()
    ) {
        let options = LaunchOptions(arguments: arguments)
        self.options = options
        self.runtime = FixtureRuntimeController()
        self.bootstrap = FixtureBootstrapService()
        self.secrets = FixtureSecretsBroker(state: options.skipBootstrap ? .present : .missing)
        self.configRepository = FixtureConfigRepositoryStore(
            active: options.skipBootstrap
                ? ConfigRepositorySummary(
                    displayName: "Fixture Config",
                    location: "fixture://config"
                )
                : nil
        )
        self.inventory = FixtureHostInventory(
            hosts: options.fixtureInventory
                ? Self.makeHosts(networkAvailable: !options.disableNetwork)
                : []
        )
        self.clock = clock
        self.biometrics = FixtureBiometricAuthorizer()
    }

    public func makeModel() -> AppModel {
        let model = AppModel(
            runtime: runtime,
            bootstrap: bootstrap,
            secrets: secrets,
            configRepository: configRepository,
            inventory: inventory,
            clock: clock,
            biometrics: biometrics,
            deviceKind: .pad,
            launchAtDesktop: options.skipBootstrap,
            systemStatus: SystemStatus(
                networkAvailable: !options.disableNetwork,
                batteryLevel: 0.62,
                memoryLimitBytes: 8 * 1024 * 1024 * 1024
            ),
            biometricsEnabled: !options.disableBiometrics
        )

        if options.skipBootstrap {
            model.togglePin("editor")
            _ = model.launchWindow(appID: "editor", title: "Editor")
        }

        return model
    }

    private static func makeHosts(networkAvailable: Bool) -> [HostSummary] {
        let onlineStatus: HostStatus = networkAvailable ? .online : .offline
        return [
            HostSummary(name: "aphone", kind: .ios, status: onlineStatus),
            HostSummary(name: "awsl", kind: .nixosWSL, status: onlineStatus),
            HostSummary(name: "amac", kind: .darwin, status: .offline),
        ]
    }
}
#endif
