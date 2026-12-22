#if DEBUG
import AnixCore
import Foundation

// Deterministic doubles for unit tests and simulator UI runs. Every fixture
// type is DEBUG-only so release builds carry none of this code. The launch
// arguments are parsed here and wired by `FixtureContainer`.

/// Debug launch arguments understood by the app.
///
/// Any recognized `-anix*` argument selects the fixture container so UI tests
/// can pass a single flag without naming `-anixFixture` every time.
/// `-anixWorstCase` layers max-length names, Unicode text, long paths, and
/// large counts onto the default fixtures for layout stress runs.
public struct LaunchOptions: Equatable, Sendable {
    public static let fixtureArgument = "-anixFixture"
    public static let skipBootstrapArgument = "-anixSkipBootstrap"
    public static let fixtureInventoryArgument = "-anixFixtureInventory"
    public static let fixtureTerminalArgument = "-anixFixtureTerminal"
    public static let fixtureDeveloperSignedArgument = "-anixFixtureDeveloperSigned"
    public static let disableBiometricsArgument = "-anixDisableBiometrics"
    public static let disableNetworkArgument = "-anixDisableNetwork"
    public static let worstCaseArgument = "-anixWorstCase"

    public var fixture: Bool
    public var skipBootstrap: Bool
    public var fixtureInventory: Bool
    public var fixtureTerminal: Bool
    public var fixtureDeveloperSigned: Bool
    public var disableBiometrics: Bool
    public var disableNetwork: Bool
    public var worstCase: Bool

    public var useFixtures: Bool {
        fixture
            || skipBootstrap
            || fixtureInventory
            || fixtureTerminal
            || fixtureDeveloperSigned
            || disableBiometrics
            || disableNetwork
            || worstCase
    }

    public init(arguments: [String] = ProcessInfo.processInfo.arguments) {
        let arguments = Set(arguments)
        self.fixture = arguments.contains(Self.fixtureArgument)
        self.skipBootstrap = arguments.contains(Self.skipBootstrapArgument)
        self.fixtureInventory = arguments.contains(Self.fixtureInventoryArgument)
        self.fixtureTerminal = arguments.contains(Self.fixtureTerminalArgument)
        self.fixtureDeveloperSigned = arguments.contains(Self.fixtureDeveloperSignedArgument)
        self.disableBiometrics = arguments.contains(Self.disableBiometricsArgument)
        self.disableNetwork = arguments.contains(Self.disableNetworkArgument)
        self.worstCase = arguments.contains(Self.worstCaseArgument)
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
    public private(set) var backgroundResumptions = 0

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

    public func resumeAfterBackground() async {
        backgroundResumptions += 1
    }
}

/// In-memory background keepalive service for tests and debug runs.
@MainActor
public final class FixtureBackgroundKeepAliveService: BackgroundKeepAliveServicing {
    private var handler: (@MainActor @Sendable (BackgroundKeepAliveEvent) async -> Void)?

    public var startError: (any Error)?
    public private(set) var startCount = 0
    public private(set) var stopCount = 0
    public private(set) var stopSuccessValues: [Bool] = []
    public private(set) var lastTitle: String?
    public private(set) var lastSubtitle: String?
    public private(set) var isActive = false

    public init() {}

    public func setEventHandler(
        _ handler: (@MainActor @Sendable (BackgroundKeepAliveEvent) async -> Void)?
    ) {
        self.handler = handler
    }

    public func start(title: String, subtitle: String) async throws {
        startCount += 1
        lastTitle = title
        lastSubtitle = subtitle
        if let startError {
            throw startError
        }
        isActive = true
    }

    public func stop(success: Bool) async {
        stopCount += 1
        stopSuccessValues.append(success)
        isActive = false
    }

    public func simulateExpiration() async {
        isActive = false
        if let handler {
            await handler(.expired)
        }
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
        if state == .present {
            let code = RecoveryCode(payload: "anix-age:fixture-device-key")
            generated = code
            return code
        }
        throw AnixServiceError("No device age key exists yet.")
    }
}

public actor FixtureConfigRepositoryStore: ConfigRepoStoring {
    public private(set) var active: ConfigRepositorySummary?
    public private(set) var created: [ConfigRepositorySummary] = []
    public private(set) var cloned: [ConfigRepositorySummary] = []
    private let initialActive: ConfigRepositorySummary?

    public init(active: ConfigRepositorySummary? = nil) {
        self.active = active
        self.initialActive = active
    }

    public func activeRepository() async -> ConfigRepositorySummary? {
        active
    }

    public func repositories() async -> [ConfigRepositorySummary] {
        var result: [ConfigRepositorySummary] = []
        if let active {
            result.append(active)
        }
        let known = created + cloned + (initialActive.map { [$0] } ?? [])
        for repository in known where !result.contains(where: { $0.id == repository.id }) {
            result.append(repository)
        }
        return result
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
        let known = created + cloned + (initialActive.map { [$0] } ?? [])
        if let match = known.first(where: { $0.id == id }) {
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

public actor FixtureHostCreationService: HostCreationServicing {
    public private(set) var seeds: [HostCreationSeed] = []
    private let failureMessage: String?

    public init(failureMessage: String? = nil) {
        self.failureMessage = failureMessage
    }

    public func createHost(_ seed: HostCreationSeed) async throws -> HostSummary {
        if let failureMessage {
            throw AnixServiceError(failureMessage)
        }
        seeds.append(seed)
        return HostSummary(name: seed.hostName, kind: seed.kind, status: .unknown)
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

// MARK: - File browser

/// Deterministic in-memory file tree for the native Files browser.
///
/// Paths use the same POSIX-style shape the real host bridge will report so the
/// browser's breadcrumbs, sorting, and search behave identically in tests.
public actor FixtureFileBrowserService: FileBrowserServicing {
    public static let guestHomePath = "/home/guest"
    public static let appContainerPath = "/app/container"

    private struct Node: Sendable {
        var kind: FileKind
        var sizeBytes: Int64
        var modifiedAt: Date
    }

    private var nodes: [String: Node]

    public init(worstCase: Bool = false) {
        let base = Date(timeIntervalSince1970: 1_767_000_000)
        var seeded: [String: Node] = [:]

        func stamp(_ day: Double, _ hour: Double = 0) -> Date {
            base.addingTimeInterval(day * 86_400 + hour * 3_600)
        }

        func add(
            _ path: String,
            _ kind: FileKind,
            size: Int64 = 0,
            day: Double,
            hour: Double = 0
        ) {
            seeded[path] = Node(
                kind: kind,
                sizeBytes: size,
                modifiedAt: stamp(day, hour)
            )
        }

        // Guest home.
        add("/home/guest", .directory, day: 15)
        add("/home/guest/Documents", .directory, day: 12, hour: 10)
        add("/home/guest/Documents/journal.md", .document, size: 4_096, day: 14, hour: 8)
        add("/home/guest/Documents/notes.txt", .document, size: 2_048, day: 10, hour: 9)
        add("/home/guest/Documents/Projects", .directory, day: 11, hour: 12)
        add("/home/guest/Documents/Projects/demo.sh", .other, size: 256, day: 2, hour: 3)
        add("/home/guest/Documents/Projects/anix-config", .directory, day: 7, hour: 10)
        add(
            "/home/guest/Documents/Projects/anix-config/flake.nix",
            .document,
            size: 4_096,
            day: 7,
            hour: 9
        )
        add(
            "/home/guest/Documents/Projects/anix-config/README.md",
            .document,
            size: 1_024,
            day: 7,
            hour: 8
        )
        add("/home/guest/Downloads", .directory, day: 9, hour: 8)
        add("/home/guest/Downloads/anix.iso", .archive, size: 52_428_800, day: 9, hour: 7)
        add("/home/guest/Downloads/wallpaper.png", .image, size: 3_145_728, day: 8, hour: 18)
        add("/home/guest/Empty", .directory, day: 2, hour: 1)
        add("/home/guest/Pictures", .directory, day: 8, hour: 15)
        add("/home/guest/Pictures/avatar.jpg", .image, size: 262_144, day: 4, hour: 5)
        add("/home/guest/Pictures/desktop.png", .image, size: 2_097_152, day: 8, hour: 15)
        add("/home/guest/README.md", .document, size: 1_536, day: 6, hour: 9)
        add("/home/guest/archive.tar.gz", .archive, size: 1_048_576, day: 5, hour: 14)
        add("/home/guest/config.nix", .document, size: 2_048, day: 11, hour: 7)
        add("/home/guest/snapshot.png", .image, size: 8_192, day: 3, hour: 16)

        if worstCase {
            add(
                "/home/guest/Documents/2026-Q4-northwind-industries-holdings-acquisition-agreement-final-v12-signed.pdf",
                .document,
                size: 4_194_304,
                day: 13,
                hour: 6
            )
            add("/home/guest/Documents/研究と開発", .directory, day: 12, hour: 11)
            add(
                "/home/guest/Documents/研究と開発/設計書.md",
                .document,
                size: 12_288,
                day: 12,
                hour: 10
            )
            add(
                "/home/guest/Documents/🚀 launch checklist ✅.md",
                .document,
                size: 2_560,
                day: 11,
                hour: 4
            )
            add("/home/guest/Documents/a.txt", .document, size: 12, day: 9, hour: 2)
            add(
                "/home/guest/Documents/production-workstation-configuration-and-policy-review",
                .directory,
                day: 8,
                hour: 14
            )
        }

        // App container.
        add("/app/container", .directory, day: 15)
        add("/app/container/cache", .directory, day: 1, hour: 2)
        add("/app/container/config", .directory, day: 6, hour: 12)
        add("/app/container/config/settings.json", .document, size: 512, day: 6, hour: 11)
        add("/app/container/logs", .directory, day: 10, hour: 4)
        add("/app/container/logs/bootstrap.log", .document, size: 10_240, day: 10, hour: 3)

        self.nodes = seeded
    }

    public func rootPath(for location: FileBrowserLocation) async throws -> String {
        switch location {
        case .guestHome:
            return Self.guestHomePath
        case .appContainer:
            return Self.appContainerPath
        case .iCloudDrive:
            throw AnixServiceError("Open an iCloud Drive folder with the document picker first.")
        case .remoteHosts:
            throw AnixServiceError("Connect a remote host to browse its files over SFTP.")
        }
    }

    public func listDirectory(_ path: String) async throws -> [FileEntry] {
        guard let node = nodes[path] else {
            throw AnixServiceError("No folder at \(path).")
        }
        guard node.kind == .directory else {
            throw AnixServiceError("\(path) is not a folder.")
        }
        let children = nodes.compactMap { key, value -> FileEntry? in
            guard FileBrowserPath.parent(of: key) == path else { return nil }
            return makeEntry(key, value)
        }
        return children.sorted { $0.path < $1.path }
    }

    public func search(_ query: String, in directory: String) async throws -> [FileEntry] {
        guard let node = nodes[directory], node.kind == .directory else {
            throw AnixServiceError("No folder at \(directory).")
        }
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return [] }
        let prefix = directory.hasSuffix("/") ? directory : directory + "/"
        let matches = nodes.compactMap { path, value -> FileEntry? in
            guard path.hasPrefix(prefix) else { return nil }
            let name = FileBrowserPath.name(of: path)
            guard name.localizedCaseInsensitiveContains(trimmed) else { return nil }
            return makeEntry(path, value)
        }
        return matches.sorted { $0.path < $1.path }
    }

    public func rename(_ path: String, to newName: String) async throws {
        let trimmed = newName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains("/") else {
            throw AnixServiceError("Enter a valid name.")
        }
        guard nodes[path] != nil else {
            throw AnixServiceError("The item no longer exists.")
        }
        if FileBrowserPath.name(of: path) == trimmed { return }
        guard let parent = FileBrowserPath.parent(of: path) else {
            throw AnixServiceError("The item cannot be renamed.")
        }
        let destination = FileBrowserPath.join(parent, trimmed)
        guard nodes[destination] == nil else {
            throw AnixServiceError("An item named “\(trimmed)” already exists.")
        }
        moveEntry(from: path, to: destination)
    }

    public func move(_ paths: [String], to directory: String) async throws {
        guard let destinationNode = nodes[directory], destinationNode.kind == .directory else {
            throw AnixServiceError("No folder at \(directory).")
        }
        let items = unique(paths)
        guard !items.isEmpty else {
            throw AnixServiceError("Select at least one item.")
        }
        var pending: [(source: String, destination: String)] = []
        var plannedDestinations = Set<String>()
        for path in items {
            guard let node = nodes[path] else {
                throw AnixServiceError("No item at \(path).")
            }
            let name = FileBrowserPath.name(of: path)
            guard let parent = FileBrowserPath.parent(of: path) else {
                throw AnixServiceError("“\(name)” cannot be moved.")
            }
            if parent == directory { continue }
            if node.kind == .directory {
                let prefix = path.hasSuffix("/") ? path : path + "/"
                if directory == path || directory.hasPrefix(prefix) {
                    throw AnixServiceError("Cannot move “\(name)” into itself.")
                }
            }
            let target = FileBrowserPath.join(directory, name)
            if nodes[target] != nil || plannedDestinations.contains(target) {
                throw AnixServiceError("An item named “\(name)” already exists in the destination folder.")
            }
            plannedDestinations.insert(target)
            pending.append((source: path, destination: target))
        }
        for item in pending {
            moveEntry(from: item.source, to: item.destination)
        }
    }

    public func copy(_ paths: [String], to directory: String) async throws {
        guard let destinationNode = nodes[directory], destinationNode.kind == .directory else {
            throw AnixServiceError("No folder at \(directory).")
        }
        let items = unique(paths)
        guard !items.isEmpty else {
            throw AnixServiceError("Select at least one item.")
        }
        var pending: [(source: String, destination: String)] = []
        var plannedDestinations = Set<String>()
        for path in items {
            guard let node = nodes[path] else {
                throw AnixServiceError("No item at \(path).")
            }
            let name = FileBrowserPath.name(of: path)
            guard FileBrowserPath.parent(of: path) != nil else {
                throw AnixServiceError("“\(name)” cannot be copied.")
            }
            if node.kind == .directory {
                let prefix = path.hasSuffix("/") ? path : path + "/"
                if directory == path || directory.hasPrefix(prefix) {
                    throw AnixServiceError("Cannot copy “\(name)” into itself.")
                }
            }
            let target = FileBrowserPath.join(directory, name)
            if nodes[target] != nil || plannedDestinations.contains(target) {
                throw AnixServiceError("An item named “\(name)” already exists in the destination folder.")
            }
            plannedDestinations.insert(target)
            pending.append((source: path, destination: target))
        }
        for item in pending {
            copySubtree(from: item.source, to: item.destination)
        }
    }

    public func delete(_ paths: [String]) async throws {
        let items = unique(paths)
        guard !items.isEmpty else {
            throw AnixServiceError("Select at least one item.")
        }
        for path in items {
            guard nodes[path] != nil else {
                throw AnixServiceError("No item at \(path).")
            }
            if path == Self.guestHomePath || path == Self.appContainerPath {
                throw AnixServiceError("The location root cannot be deleted.")
            }
        }
        for path in items {
            removeSubtree(path)
        }
    }

    public func prepareShareItems(for paths: [String], in directory: URL) async throws -> [URL] {
        let items = unique(paths)
        guard !items.isEmpty else {
            throw AnixServiceError("Select at least one item.")
        }

        // Validate every source before touching the destination so a bad path
        // leaves no partially materialized files behind.
        for path in items {
            guard let node = nodes[path] else {
                throw AnixServiceError("No item at \(path).")
            }
            let name = FileBrowserPath.name(of: path)
            guard Self.isSafeShareComponent(name) else {
                throw AnixServiceError("The item at \(path) cannot be shared.")
            }
            guard node.kind == .directory else { continue }
            let prefix = path.hasSuffix("/") ? path : path + "/"
            for descendant in nodes.keys where descendant.hasPrefix(prefix) {
                let components = Self.shareComponents(of: descendant, under: prefix)
                guard !components.isEmpty,
                      components.allSatisfy(Self.isSafeShareComponent)
                else {
                    throw AnixServiceError("The item at \(path) cannot be shared.")
                }
            }
        }

        let fileManager = FileManager.default
        let directoryURL = directory.standardizedFileURL
        var isDirectory: ObjCBool = false
        if fileManager.fileExists(atPath: directoryURL.path, isDirectory: &isDirectory) {
            guard isDirectory.boolValue else {
                throw AnixServiceError("The share destination is not a folder.")
            }
        } else {
            try fileManager.createDirectory(
                at: directoryURL,
                withIntermediateDirectories: true
            )
        }

        var reservedNames = Set<String>()
        var created: [URL] = []
        for path in items {
            guard let node = nodes[path] else {
                throw AnixServiceError("No item at \(path).")
            }
            let sourceName = FileBrowserPath.name(of: path)
            let targetName = Self.availableShareName(
                sourceName,
                in: directoryURL,
                reserved: &reservedNames
            )
            let target = try Self.shareDestination(
                in: directoryURL,
                components: [targetName]
            )
            if node.kind == .directory {
                try fileManager.createDirectory(
                    at: target,
                    withIntermediateDirectories: true
                )
                let prefix = path.hasSuffix("/") ? path : path + "/"
                let descendants = nodes.keys
                    .filter { $0.hasPrefix(prefix) }
                    .sorted()
                for descendant in descendants {
                    guard let descendantNode = nodes[descendant] else { continue }
                    let components = Self.shareComponents(of: descendant, under: prefix)
                    let destination = try Self.shareDestination(
                        in: target,
                        components: components
                    )
                    if descendantNode.kind == .directory {
                        try fileManager.createDirectory(
                            at: destination,
                            withIntermediateDirectories: true
                        )
                    } else {
                        try fileManager.createDirectory(
                            at: destination.deletingLastPathComponent(),
                            withIntermediateDirectories: true
                        )
                        try Self.shareData(for: descendant).write(to: destination)
                    }
                }
            } else {
                try Self.shareData(for: path).write(to: target)
            }
            created.append(target)
        }
        return created
    }

    private static func shareComponents(of path: String, under prefix: String) -> [String] {
        guard path.hasPrefix(prefix) else { return [] }
        return path.dropFirst(prefix.count)
            .split(separator: "/", omittingEmptySubsequences: false)
            .map(String.init)
    }

    private static func isSafeShareComponent(_ component: String) -> Bool {
        guard !component.isEmpty, component != ".", component != ".." else { return false }
        return !component.contains("/") && !component.contains("\0")
    }

    private static func shareDestination(
        in directory: URL,
        components: [String]
    ) throws -> URL {
        let root = directory.standardizedFileURL
        var url = root
        for component in components {
            guard isSafeShareComponent(component) else {
                throw AnixServiceError("A selected item has an invalid name.")
            }
            url.appendPathComponent(component)
        }
        let rootPath = root.path
        let prefix = rootPath.hasSuffix("/") ? rootPath : rootPath + "/"
        let target = url.standardizedFileURL
        guard target.path != rootPath, target.path.hasPrefix(prefix) else {
            throw AnixServiceError("Refusing to write outside the share folder.")
        }
        return target
    }

    private static func availableShareName(
        _ name: String,
        in directory: URL,
        reserved: inout Set<String>
    ) -> String {
        var index = 1
        while true {
            let candidate = numberedShareName(name, index: index)
            let key = candidate.lowercased()
            let url = directory.appendingPathComponent(candidate)
            if !reserved.contains(key),
               !FileManager.default.fileExists(atPath: url.path) {
                reserved.insert(key)
                return candidate
            }
            index += 1
        }
    }

    private static func numberedShareName(_ name: String, index: Int) -> String {
        guard index > 1 else { return name }
        let nsName = name as NSString
        let pathExtension = nsName.pathExtension
        guard !pathExtension.isEmpty else { return "\(name)-\(index)" }
        let base = nsName.deletingPathExtension
        return "\(base)-\(index).\(pathExtension)"
    }

    private static func shareData(for path: String) -> Data {
        Data("Fixture share item: \(path)\n".utf8)
    }

    private func makeEntry(_ path: String, _ node: Node) -> FileEntry {
        FileEntry(
            path: path,
            name: FileBrowserPath.name(of: path),
            kind: node.kind,
            sizeBytes: node.sizeBytes,
            modifiedAt: node.modifiedAt
        )
    }

    private func unique(_ paths: [String]) -> [String] {
        var seen = Set<String>()
        return paths.filter { !$0.isEmpty && seen.insert($0).inserted }
    }

    private func moveEntry(from source: String, to destination: String) {
        guard let node = nodes[source] else { return }
        if node.kind == .directory {
            let prefix = source.hasSuffix("/") ? source : source + "/"
            let keys = nodes.keys.filter { $0 == source || $0.hasPrefix(prefix) }
            var moved: [String: Node] = [:]
            for key in keys {
                guard let value = nodes[key] else { continue }
                let suffix = key.dropFirst(source.count)
                moved[destination + String(suffix)] = value
                nodes.removeValue(forKey: key)
            }
            for (key, value) in moved {
                nodes[key] = value
            }
        } else {
            nodes.removeValue(forKey: source)
            nodes[destination] = node
        }
    }

    private func copySubtree(from source: String, to destination: String) {
        guard let node = nodes[source] else { return }
        if node.kind == .directory {
            let prefix = source.hasSuffix("/") ? source : source + "/"
            let keys = nodes.keys.filter { $0 == source || $0.hasPrefix(prefix) }
            for key in keys {
                guard let value = nodes[key] else { continue }
                let suffix = key.dropFirst(source.count)
                nodes[destination + String(suffix)] = value
            }
        } else {
            nodes[destination] = node
        }
    }

    private func removeSubtree(_ path: String) {
        let prefix = path.hasSuffix("/") ? path : path + "/"
        let keys = nodes.keys.filter { $0 == path || $0.hasPrefix(prefix) }
        for key in keys {
            nodes.removeValue(forKey: key)
        }
    }
}

// MARK: - Terminal

/// Error injection for fixture terminal sessions.
public struct FixtureTerminalBehavior: Equatable, Sendable {
    public var failsOpen: Bool
    public var failsWrite: Bool
    public var failsRead: Bool
    public var failsResize: Bool
    public var failsClose: Bool

    public init(
        failsOpen: Bool = false,
        failsWrite: Bool = false,
        failsRead: Bool = false,
        failsResize: Bool = false,
        failsClose: Bool = false
    ) {
        self.failsOpen = failsOpen
        self.failsWrite = failsWrite
        self.failsRead = failsRead
        self.failsResize = failsResize
        self.failsClose = failsClose
    }
}

/// Deterministic in-memory terminal sessions for tests and debug runs.
///
/// The fixture emits fixed banners and prompts, answers a few shell commands,
/// records every call, and never spawns a process or opens a socket.
public actor FixtureTerminalService: TerminalSessionServicing {
    public static let localPrompt = "guest@anix:~$ "
    public static let localTranscript = "anix guest shell (fixture)\nguest@anix:~$ "

    public static func sshPrompt(for target: String) -> String {
        "\(target):~$ "
    }

    public static func sshTranscript(for target: String) -> String {
        "Connected to \(target)\n\(sshPrompt(for: target))"
    }

    private struct Session: Sendable {
        var kind: TerminalTabKind
        var target: String?
        var pendingOutput: String
        var exitCode: Int32?
        var columns: Int
        var rows: Int
    }

    private let behavior: FixtureTerminalBehavior
    private var sessions: [TerminalTabID: Session] = [:]

    public private(set) var openedLocalIDs: [TerminalTabID] = []
    public private(set) var openedSSHTargets: [TerminalTabID: String] = [:]
    public private(set) var writtenInputs: [TerminalTabID: [String]] = [:]
    public private(set) var resizedSizes: [TerminalTabID: [TerminalSize]] = [:]
    public private(set) var closedIDs: [TerminalTabID] = []

    public init(behavior: FixtureTerminalBehavior = FixtureTerminalBehavior()) {
        self.behavior = behavior
    }

    public var openSessionCount: Int {
        sessions.count
    }

    public func openLocalShell(id: TerminalTabID) async throws {
        if behavior.failsOpen {
            throw AnixServiceError("The fixture terminal could not open a local shell.")
        }
        guard sessions[id] == nil else {
            throw AnixServiceError("A terminal session with this id is already open.")
        }
        sessions[id] = Session(
            kind: .local,
            target: nil,
            pendingOutput: Self.localTranscript,
            exitCode: nil,
            columns: 80,
            rows: 24
        )
        openedLocalIDs.append(id)
    }

    public func openSSH(id: TerminalTabID, target: String) async throws {
        let normalized = try TerminalTarget.normalized(target)
        if behavior.failsOpen {
            throw AnixServiceError("The fixture terminal could not open an SSH session.")
        }
        guard sessions[id] == nil else {
            throw AnixServiceError("A terminal session with this id is already open.")
        }
        sessions[id] = Session(
            kind: .ssh,
            target: normalized,
            pendingOutput: Self.sshTranscript(for: normalized),
            exitCode: nil,
            columns: 80,
            rows: 24
        )
        openedSSHTargets[id] = normalized
    }

    public func write(_ input: String, to id: TerminalTabID) async throws {
        guard var session = sessions[id] else {
            throw AnixServiceError("No terminal session is open.")
        }
        if behavior.failsWrite {
            throw AnixServiceError("The fixture terminal could not write input.")
        }
        guard session.exitCode == nil else {
            throw AnixServiceError("The terminal session has ended.")
        }
        writtenInputs[id, default: []].append(input)

        let currentPrompt = prompt(for: session)
        if input == TerminalKey.controlC.sequence {
            session.pendingOutput += "^C\n" + currentPrompt
        } else if input == TerminalKey.tab.sequence || input == TerminalKey.escape.sequence {
            // Tab and Escape have no deterministic output in the fixture.
        } else {
            var line = input
            while line.hasSuffix("\n") || line.hasSuffix("\r") {
                line.removeLast()
            }
            respond(to: line, prompt: currentPrompt, session: &session)
        }
        sessions[id] = session
    }

    public func readOutput(from id: TerminalTabID) async throws -> TerminalSessionOutput {
        guard var session = sessions[id] else {
            throw AnixServiceError("No terminal session is open.")
        }
        if behavior.failsRead {
            throw AnixServiceError("The fixture terminal could not read output.")
        }
        let output = session.pendingOutput
        session.pendingOutput = ""
        let exitCode = session.exitCode
        sessions[id] = session
        return TerminalSessionOutput(output: output, exitCode: exitCode)
    }

    public func resize(id: TerminalTabID, size: TerminalSize) async throws {
        guard var session = sessions[id] else {
            throw AnixServiceError("No terminal session is open.")
        }
        guard size.columns > 0, size.rows > 0 else {
            throw AnixServiceError("Terminal size must be positive.")
        }
        if behavior.failsResize {
            throw AnixServiceError("The fixture terminal could not resize.")
        }
        session.columns = size.columns
        session.rows = size.rows
        sessions[id] = session
        resizedSizes[id, default: []].append(size)
    }

    public func close(id: TerminalTabID) async throws {
        if behavior.failsClose {
            throw AnixServiceError("The fixture terminal could not close the session.")
        }
        guard sessions.removeValue(forKey: id) != nil else { return }
        closedIDs.append(id)
    }

    private func prompt(for session: Session) -> String {
        switch session.kind {
        case .local:
            Self.localPrompt
        case .ssh:
            if let target = session.target {
                Self.sshPrompt(for: target)
            } else {
                Self.localPrompt
            }
        }
    }

    private func respond(to line: String, prompt: String, session: inout Session) {
        let command = line.trimmingCharacters(in: .whitespaces)
        if command.isEmpty {
            session.pendingOutput += prompt
            return
        }
        if command == "exit" || command == "logout" {
            session.pendingOutput += "logout\n"
            session.exitCode = 0
            return
        }
        if command.hasPrefix("exit "),
           let code = Int32(
               String(command.dropFirst(5)).trimmingCharacters(in: .whitespaces)
           )
        {
            session.pendingOutput += "logout\n"
            session.exitCode = max(0, min(255, code))
            return
        }
        switch command {
        case "pwd":
            session.pendingOutput += "/home/guest\n" + prompt
        case "ls":
            session.pendingOutput += "Documents  Downloads  README.md\n" + prompt
        case "whoami":
            let user = sshUser(in: session) ?? "guest"
            session.pendingOutput += user + "\n" + prompt
        case "echo":
            session.pendingOutput += "\n" + prompt
        default:
            if command.hasPrefix("echo ") {
                session.pendingOutput += String(command.dropFirst(5)) + "\n" + prompt
            } else {
                session.pendingOutput += "fixture: \(command): command not found\n" + prompt
            }
        }
    }

    private func sshUser(in session: Session) -> String? {
        guard session.kind == .ssh,
              let target = session.target,
              target.contains("@")
        else {
            return nil
        }
        return target.split(separator: "@").first.map(String.init)
    }
}

// MARK: - Host hub

/// Error injection for fixture host hub requests and actions.
public struct FixtureHostHubBehavior: Equatable, Sendable {
    public var failsDetailLoad: Bool
    public var failsDoctorChecks: Bool
    public var failsLogLoad: Bool
    public var failsDoctorAction: Bool
    public var failsRebuildAction: Bool

    public init(
        failsDetailLoad: Bool = false,
        failsDoctorChecks: Bool = false,
        failsLogLoad: Bool = false,
        failsDoctorAction: Bool = false,
        failsRebuildAction: Bool = false
    ) {
        self.failsDetailLoad = failsDetailLoad
        self.failsDoctorChecks = failsDoctorChecks
        self.failsLogLoad = failsLogLoad
        self.failsDoctorAction = failsDoctorAction
        self.failsRebuildAction = failsRebuildAction
    }
}

/// Deterministic host hub data for tests and debug runs.
///
/// The fixture serves `aphone`, `awsl`, and `amac` with fixed overview fields,
/// doctor findings, and log transcripts. Actions append fixed log lines and
/// report them through the callback; no process or network is touched.
public actor FixtureHostHubService: HostHubServicing {
    public static let baseDate = Date(timeIntervalSince1970: 1_767_000_000)
    public static let configRevision = "fixture-config@8a20a8c"

    private struct HostFixture: Sendable {
        var detail: HostDetail
        var checks: [HostDoctorCheck]
        var logs: [HostLogLine]
    }

    private let behavior: FixtureHostHubBehavior
    private var fixtures: [String: HostFixture]
    private var logCounters: [String: Int] = [:]

    public private(set) var detailRequests: [String] = []
    public private(set) var doctorRequests: [String] = []
    public private(set) var rebuildRequests: [String] = []

    public init(
        networkAvailable: Bool = true,
        behavior: FixtureHostHubBehavior = FixtureHostHubBehavior()
    ) {
        self.behavior = behavior
        self.fixtures = Self.makeFixtures(networkAvailable: networkAvailable)
    }

    // MARK: Loading

    public func loadDetail(for hostID: String) async throws -> HostDetail {
        detailRequests.append(hostID)
        if behavior.failsDetailLoad {
            throw AnixServiceError(
                "The fixture host hub could not load host details for \(hostID)."
            )
        }
        guard let fixture = fixtures[hostID] else {
            throw AnixServiceError("Unknown fixture host \(hostID).")
        }
        return fixture.detail
    }

    public func loadDoctorChecks(for hostID: String) async throws -> [HostDoctorCheck] {
        if behavior.failsDoctorChecks {
            throw AnixServiceError(
                "The fixture host hub could not load doctor checks for \(hostID)."
            )
        }
        guard let fixture = fixtures[hostID] else {
            throw AnixServiceError("Unknown fixture host \(hostID).")
        }
        return fixture.checks
    }

    public func loadLogs(for hostID: String) async throws -> [HostLogLine] {
        if behavior.failsLogLoad {
            throw AnixServiceError("The fixture host hub could not load logs for \(hostID).")
        }
        guard let fixture = fixtures[hostID] else {
            throw AnixServiceError("Unknown fixture host \(hostID).")
        }
        return fixture.logs
    }

    // MARK: Actions

    public func runDoctor(
        for hostID: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async throws -> [HostDoctorCheck] {
        doctorRequests.append(hostID)
        guard let fixture = fixtures[hostID] else {
            throw AnixServiceError("Unknown fixture host \(hostID).")
        }
        if behavior.failsDoctorAction {
            await emit(
                hostID: hostID,
                timestamp: Self.stamp(30),
                level: .error,
                message: "doctor: fixture failure injected",
                onLog: onLog
            )
            throw AnixServiceError("The fixture doctor run failed for \(hostID).")
        }
        await emit(
            hostID: hostID,
            timestamp: Self.stamp(3_600),
            level: .info,
            message: "doctor: checking \(hostID)",
            onLog: onLog
        )
        await emit(
            hostID: hostID,
            timestamp: Self.stamp(3_601),
            level: .info,
            message: "doctor: inspected \(fixture.checks.count) checks",
            onLog: onLog
        )
        await emit(
            hostID: hostID,
            timestamp: Self.stamp(3_602),
            level: .info,
            message: "doctor: finished for \(hostID)",
            onLog: onLog
        )
        return fixture.checks
    }

    public func rebuild(
        for hostID: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async throws {
        rebuildRequests.append(hostID)
        guard let fixture = fixtures[hostID] else {
            throw AnixServiceError("Unknown fixture host \(hostID).")
        }
        guard fixture.detail.summary.status == .online else {
            throw AnixServiceError(
                "Host \(hostID) is offline; rebuild requires a reachable host."
            )
        }
        if behavior.failsRebuildAction {
            await emit(
                hostID: hostID,
                timestamp: Self.stamp(60),
                level: .error,
                message: "rebuild: fixture failure injected",
                onLog: onLog
            )
            throw AnixServiceError("The fixture rebuild failed for \(hostID).")
        }
        await emit(
            hostID: hostID,
            timestamp: Self.stamp(7_200),
            level: .info,
            message: "rebuild: evaluating \(Self.configRevision)",
            onLog: onLog
        )
        await emit(
            hostID: hostID,
            timestamp: Self.stamp(7_201),
            level: .info,
            message: "rebuild: activating configuration",
            onLog: onLog
        )
        await emit(
            hostID: hostID,
            timestamp: Self.stamp(7_202),
            level: .info,
            message: "rebuild: complete",
            onLog: onLog
        )
    }

    // MARK: Emission

    private func emit(
        hostID: String,
        timestamp: Date,
        level: HostLogLevel,
        message: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async {
        let index = logCounters[hostID, default: 0]
        logCounters[hostID] = index + 1
        let line = HostLogLine(
            id: "\(hostID)-action-\(index)",
            timestamp: timestamp,
            level: level,
            message: message
        )
        if var fixture = fixtures[hostID] {
            fixture.logs.append(line)
            fixtures[hostID] = fixture
        }
        await onLog(line)
    }

    // MARK: Fixture data

    private static func stamp(_ seconds: TimeInterval) -> Date {
        baseDate.addingTimeInterval(seconds)
    }

    private static func makeFixtures(networkAvailable: Bool) -> [String: HostFixture] {
        let onlineStatus: HostStatus = networkAvailable ? .online : .offline
        let revision = configRevision

        let aphoneSummary = HostSummary(name: "aphone", kind: .ios, status: onlineStatus)
        let aphoneDetail = HostDetail(
            summary: aphoneSummary,
            overview: HostOverview(
                address: "127.0.0.1 (local)",
                operatingSystem: "iOS 26.0",
                architecture: "arm64",
                uptime: networkAvailable ? "2d 4h" : nil,
                configRevision: revision,
                lastSeen: stamp(networkAvailable ? 0 : -3_600)
            )
        )
        let aphoneChecks = [
            HostDoctorCheck(
                id: "aphone-runtime",
                title: "Runtime",
                status: .pass,
                detail: "Guest Linux runtime is running."
            ),
            HostDoctorCheck(
                id: "aphone-config",
                title: "Config repository",
                status: .pass,
                detail: "\(revision) is current."
            ),
            HostDoctorCheck(
                id: "aphone-memory",
                title: "Guest memory",
                status: .warn,
                detail: "Guest memory is capped at 8 GiB on this device."
            ),
        ]
        let aphoneLogs = [
            HostLogLine(
                id: "aphone-log-0",
                timestamp: stamp(-300),
                level: .info,
                message: "hub: connected to aphone"
            ),
            HostLogLine(
                id: "aphone-log-1",
                timestamp: stamp(-240),
                level: .info,
                message: "runtime: guest Linux is running"
            ),
            HostLogLine(
                id: "aphone-log-2",
                timestamp: stamp(-180),
                level: .info,
                message: "config: \(revision) is current"
            ),
            HostLogLine(
                id: "aphone-log-3",
                timestamp: stamp(-120),
                level: .warn,
                message: "memory: guest memory limited to 8 GiB"
            ),
        ]

        let awslSummary = HostSummary(name: "awsl", kind: .nixosWSL, status: onlineStatus)
        let awslDetail = HostDetail(
            summary: awslSummary,
            overview: HostOverview(
                address: "100.64.0.21",
                operatingSystem: "NixOS 26.05 (WSL2)",
                architecture: "x86_64",
                uptime: networkAvailable ? "5d 11h" : nil,
                configRevision: revision,
                lastSeen: stamp(networkAvailable ? -60 : -3_600)
            )
        )
        let awslChecks = [
            HostDoctorCheck(
                id: "awsl-ssh",
                title: "SSH host key",
                status: .pass,
                detail: "Pinned SHA-256 fingerprint matches the inventory."
            ),
            HostDoctorCheck(
                id: "awsl-nix",
                title: "Nix daemon",
                status: .fail,
                detail: "systemd unit nix-daemon.service is not active."
            ),
            HostDoctorCheck(
                id: "awsl-memory",
                title: "WSL memory",
                status: .warn,
                detail: "WSL2 memory limit is unset."
            ),
        ]
        let awslLogs = [
            HostLogLine(
                id: "awsl-log-0",
                timestamp: stamp(-300),
                level: .debug,
                message: "ssh: negotiating cipher aes256-gcm@openssh.com"
            ),
            HostLogLine(
                id: "awsl-log-1",
                timestamp: stamp(-290),
                level: .info,
                message: "ssh: connected to guest@awsl"
            ),
            HostLogLine(
                id: "awsl-log-2",
                timestamp: stamp(-240),
                level: .info,
                message: "nix-daemon: starting rebuild"
            ),
            HostLogLine(
                id: "awsl-log-3",
                timestamp: stamp(-200),
                level: .warn,
                message: "wsl: memory limit is unset"
            ),
            HostLogLine(
                id: "awsl-log-4",
                timestamp: stamp(-180),
                level: .error,
                message: "nix-daemon: unit nix-daemon.service failed"
            ),
        ]

        let amacSummary = HostSummary(name: "amac", kind: .darwin, status: .offline)
        let amacDetail = HostDetail(
            summary: amacSummary,
            overview: HostOverview(
                address: "100.64.0.31",
                operatingSystem: "macOS 26.0",
                architecture: "arm64",
                uptime: nil,
                configRevision: revision,
                lastSeen: stamp(-86_400)
            )
        )
        let amacChecks = [
            HostDoctorCheck(
                id: "amac-config",
                title: "Config repository",
                status: .pass,
                detail: "Cached checkout \(revision) is available."
            ),
            HostDoctorCheck(
                id: "amac-connectivity",
                title: "Connectivity",
                status: .warn,
                detail: "Host is offline; showing the last known state."
            ),
            HostDoctorCheck(
                id: "amac-ssh",
                title: "SSH reachability",
                status: .fail,
                detail: "No response from 100.64.0.31."
            ),
        ]
        let amacLogs = [
            HostLogLine(
                id: "amac-log-0",
                timestamp: stamp(-86_400),
                level: .info,
                message: "hub: last successful contact with amac"
            ),
            HostLogLine(
                id: "amac-log-1",
                timestamp: stamp(-3_600),
                level: .warn,
                message: "hub: host amac is offline"
            ),
            HostLogLine(
                id: "amac-log-2",
                timestamp: stamp(-60),
                level: .error,
                message: "ssh: connection to guest@amac timed out"
            ),
        ]

        return [
            "aphone": HostFixture(
                detail: aphoneDetail,
                checks: aphoneChecks,
                logs: aphoneLogs
            ),
            "awsl": HostFixture(
                detail: awslDetail,
                checks: awslChecks,
                logs: awslLogs
            ),
            "amac": HostFixture(
                detail: amacDetail,
                checks: amacChecks,
                logs: amacLogs
            ),
        ]
    }
}

// MARK: - Provisioning

/// Error injection and deterministic output for fixture provisioning flows.
public struct FixtureHostProvisioningBehavior: Equatable, Sendable {
    public var failsPreflight: Bool
    public var failsHostKey: Bool
    public var failsRun: Bool
    public var failsInstallerMetadata: Bool
    public var failsInstallerDownload: Bool
    public var presentedKey: String
    public var preflightOverride: ProvisioningPreflight?
    public var installerArtifactOverride: InstallerArtifact?
    public var installerPayload: Data?

    public init(
        failsPreflight: Bool = false,
        failsHostKey: Bool = false,
        failsRun: Bool = false,
        failsInstallerMetadata: Bool = false,
        failsInstallerDownload: Bool = false,
        presentedKey: String = "SHA256:fixture-host-key",
        preflightOverride: ProvisioningPreflight? = nil,
        installerArtifactOverride: InstallerArtifact? = nil,
        installerPayload: Data? = nil
    ) {
        self.failsPreflight = failsPreflight
        self.failsHostKey = failsHostKey
        self.failsRun = failsRun
        self.failsInstallerMetadata = failsInstallerMetadata
        self.failsInstallerDownload = failsInstallerDownload
        self.presentedKey = presentedKey
        self.preflightOverride = preflightOverride
        self.installerArtifactOverride = installerArtifactOverride
        self.installerPayload = installerPayload
    }
}

/// One recorded fixture installer request.
public struct FixtureProvisioningRun: Equatable, Sendable {
    public let target: ProvisioningTarget
    public let hostKey: String

    public init(target: ProvisioningTarget, hostKey: String) {
        self.target = target
        self.hostKey = hostKey
    }
}

/// Deterministic provisioning service for tests and debug runs.
public actor FixtureHostProvisioningService: HostProvisioningServicing {
    private let behavior: FixtureHostProvisioningBehavior

    private static let defaultInstallerPayload = Data("anix-installer-fixture".utf8)

    public private(set) var preflightRequests: [ProvisioningTarget] = []
    public private(set) var hostKeyRequests: [ProvisioningTarget] = []
    public private(set) var installerArtifactRequests: [ProvisioningTarget] = []
    public private(set) var installerDownloadRequests: [InstallerArtifact] = []
    public private(set) var runRequests: [FixtureProvisioningRun] = []

    public init(behavior: FixtureHostProvisioningBehavior = FixtureHostProvisioningBehavior()) {
        self.behavior = behavior
    }

    public func preflight(for target: ProvisioningTarget) async throws -> ProvisioningPreflight {
        preflightRequests.append(target)
        if behavior.failsPreflight {
            throw AnixServiceError(
                "The fixture preflight failed for \(target.expectedHostname)."
            )
        }
        if let override = behavior.preflightOverride {
            return override
        }
        let disks: [ProvisioningDisk]
        if let diskPath = target.diskPath {
            disks = [
                ProvisioningDisk(
                    path: diskPath,
                    sizeBytes: max(target.minimumDiskBytes, 32 * 1024 * 1024 * 1024)
                )
            ]
        } else {
            disks = []
        }
        return ProvisioningPreflight(
            hostname: target.expectedHostname,
            operatingSystem: "NixOS 26.05",
            architecture: target.expectedArchitecture,
            machineModel: "anix fixture",
            disks: disks,
            networkAvailable: true
        )
    }

    public func hostKey(for target: ProvisioningTarget) async throws -> String {
        hostKeyRequests.append(target)
        if behavior.failsHostKey {
            throw AnixServiceError(
                "The fixture host key could not be read for \(target.expectedHostname)."
            )
        }
        return behavior.presentedKey
    }

    public func installerArtifact(for target: ProvisioningTarget) async throws -> InstallerArtifact {
        installerArtifactRequests.append(target)
        if behavior.failsInstallerMetadata {
            throw AnixServiceError(
                "The fixture installer metadata failed for \(target.expectedHostname)."
            )
        }
        if let override = behavior.installerArtifactOverride {
            return override
        }
        return InstallerArtifact(
            name: "anix-installer.sh",
            version: "1.0.0-fixture",
            sha256: InstallerVerifier.sha256Hex(of: Self.defaultInstallerPayload),
            sizeBytes: Int64(Self.defaultInstallerPayload.count),
            sourceURL: URL(string: "https://example.invalid/anix-installer.sh")
                ?? URL(fileURLWithPath: "/anix-installer.sh")
        )
    }

    public func downloadInstaller(_ artifact: InstallerArtifact) async throws -> Data {
        installerDownloadRequests.append(artifact)
        if behavior.failsInstallerDownload {
            throw AnixServiceError(
                "The fixture installer download failed for \(artifact.name)."
            )
        }
        return behavior.installerPayload ?? Self.defaultInstallerPayload
    }

    public func run(
        target: ProvisioningTarget,
        hostKey: String,
        onLog: @escaping @Sendable (HostLogLine) async -> Void
    ) async throws {
        runRequests.append(FixtureProvisioningRun(target: target, hostKey: hostKey))
        if behavior.failsRun {
            await onLog(
                HostLogLine(
                    id: "provisioning-error",
                    timestamp: Self.stamp(4),
                    level: .error,
                    message: "installer: fixture failure injected"
                )
            )
            throw AnixServiceError(
                "The fixture installer failed for \(target.expectedHostname)."
            )
        }
        await onLog(
            HostLogLine(
                id: "provisioning-0",
                timestamp: Self.stamp(1),
                level: .info,
                message: "preflight: verified host key \(hostKey)"
            )
        )
        await onLog(
            HostLogLine(
                id: "provisioning-1",
                timestamp: Self.stamp(2),
                level: .info,
                message: "installer: verifying artifacts"
            )
        )
        await onLog(
            HostLogLine(
                id: "provisioning-2",
                timestamp: Self.stamp(3),
                level: .info,
                message: "installer: running \(target.kind.displayName) on \(target.expectedHostname)"
            )
        )
        await onLog(
            HostLogLine(
                id: "provisioning-3",
                timestamp: Self.stamp(4),
                level: .info,
                message: "installer: complete"
            )
        )
    }

    private static func stamp(_ seconds: TimeInterval) -> Date {
        FixtureHostHubService.baseDate.addingTimeInterval(seconds)
    }
}

// MARK: - Runtime settings

/// Distribution profile used by the deterministic capability fixture.
public enum FixtureCapabilityProfile: String, CaseIterable, Equatable, Sendable {
    case freeSideload
    case developerSigned

    public var displayName: String {
        switch self {
        case .freeSideload: "Free Sideload"
        case .developerSigned: "Developer Signed"
        }
    }
}

/// Deterministic capability probe for debug runs and tests.
///
/// The free sideload profile reports the restricted capabilities a free Apple
/// developer build has, and the developer-signed profile reports the
/// capabilities of a paid developer build with the needed entitlements.
public struct FixtureCapabilityProbe: CapabilityProbing {
    public var profile: FixtureCapabilityProfile

    public init(profile: FixtureCapabilityProfile = .freeSideload) {
        self.profile = profile
    }

    public var statuses: [CapabilityKind: CapabilityStatus] {
        switch profile {
        case .freeSideload:
            Self.freeSideloadStatuses
        case .developerSigned:
            Self.developerSignedStatuses
        }
    }

    public func probe() async -> [CapabilityKind: CapabilityStatus] {
        statuses
    }

    private static let freeSideloadStatuses: [CapabilityKind: CapabilityStatus] = [
        .jit: .unavailable(reason: "JIT requires a developer-signed build."),
        .gpuAcceleration: .degraded(fallback: "Software rendering (llvmpipe)"),
        .multipleScenes: .available,
        .backgroundKeepAlive: .degraded(fallback: "Paused on Suspend"),
        .microphoneCapture: .unavailable(
            reason: "Microphone permission is restricted for this build."
        ),
        .iCloudBackup: .unavailable(
            reason: "iCloud requires a paid developer profile. Local backup remains available."
        ),
        .notifications: .available,
        .externalDisplay: .degraded(fallback: "Mirrored display only"),
        .localNetwork: .available,
        .faceID: .available,
        .appIntentsShortcuts: .available,
        .widgets: .available,
        .liveActivities: .available,
        .urlQRHandling: .available,
        .cloudKit: .unavailable(
            reason: "CloudKit requires a paid developer profile. Local storage remains available."
        ),
        .appGroups: .degraded(fallback: "App container only"),
        .fileProvider: .degraded(fallback: "Document picker bookmarks"),
        .associatedDomains: .degraded(fallback: "Manual URL entry"),
    ]

    private static let developerSignedStatuses: [CapabilityKind: CapabilityStatus] = [
        .jit: .available,
        .gpuAcceleration: .available,
        .multipleScenes: .available,
        .backgroundKeepAlive: .available,
        .microphoneCapture: .available,
        .iCloudBackup: .available,
        .notifications: .available,
        .externalDisplay: .available,
        .localNetwork: .available,
        .faceID: .available,
        .appIntentsShortcuts: .available,
        .widgets: .available,
        .liveActivities: .available,
        .urlQRHandling: .available,
        .cloudKit: .available,
        .appGroups: .available,
        .fileProvider: .available,
        .associatedDomains: .available,
    ]
}

/// Error injection for the fixture runtime settings service.
public struct FixtureRuntimeSettingsBehavior: Equatable, Sendable {
    public var failsLoad: Bool
    public var failsSave: Bool
    public var failsReset: Bool

    public init(
        failsLoad: Bool = false,
        failsSave: Bool = false,
        failsReset: Bool = false
    ) {
        self.failsLoad = failsLoad
        self.failsSave = failsSave
        self.failsReset = failsReset
    }
}

/// Deterministic in-memory runtime settings storage for tests and debug runs.
public actor FixtureRuntimeSettingsService: RuntimeSettingsServicing {
    private let behavior: FixtureRuntimeSettingsBehavior
    private var settings: RuntimeSettings

    public private(set) var loadCount = 0
    public private(set) var saveRequests: [RuntimeSettings] = []
    public private(set) var resetCount = 0

    public init(
        settings: RuntimeSettings = .defaults,
        behavior: FixtureRuntimeSettingsBehavior = FixtureRuntimeSettingsBehavior()
    ) {
        self.settings = settings
        self.behavior = behavior
    }

    public var currentSettings: RuntimeSettings {
        settings
    }

    public func loadSettings() async throws -> RuntimeSettings {
        loadCount += 1
        if behavior.failsLoad {
            throw AnixServiceError("The fixture runtime settings could not be loaded.")
        }
        return settings
    }

    public func saveSettings(_ settings: RuntimeSettings) async throws {
        saveRequests.append(settings)
        if behavior.failsSave {
            throw AnixServiceError("The fixture runtime settings could not be saved.")
        }
        self.settings = settings
    }

    public func resetSettings() async throws -> RuntimeSettings {
        resetCount += 1
        if behavior.failsReset {
            throw AnixServiceError("The fixture runtime settings could not be reset.")
        }
        settings = .defaults
        return settings
    }
}

// MARK: - SOPS recipients

public struct FixtureSopsRecipientBehavior: Sendable {
    public var failsLoad: Bool
    public var failsMutation: Bool

    public init(failsLoad: Bool = false, failsMutation: Bool = false) {
        self.failsLoad = failsLoad
        self.failsMutation = failsMutation
    }
}

/// Deterministic in-memory SOPS recipient roster for tests and debug builds.
public actor FixtureSopsRecipientService: SopsRecipientServicing {
    private var roster: SopsRecipientRoster
    private let behavior: FixtureSopsRecipientBehavior

    public private(set) var loadCount = 0

    public init(
        recipients: [SopsRecipient] = [],
        behavior: FixtureSopsRecipientBehavior = FixtureSopsRecipientBehavior()
    ) {
        self.roster = SopsRecipientRoster(recipients: recipients)
        self.behavior = behavior
    }

    public func recipients() async throws -> [SopsRecipient] {
        loadCount += 1
        if behavior.failsLoad {
            throw AnixServiceError("The fixture SOPS recipients could not be loaded.")
        }
        return roster.recipients
    }

    public func addRecipient(hostName: String, publicKey: String) async throws -> SopsRecipient {
        try checkMutation()
        return try roster.add(hostName: hostName, publicKey: publicKey)
    }

    public func rotateRecipient(hostName: String, publicKey: String) async throws -> SopsRecipient {
        try checkMutation()
        return try roster.rotate(hostName: hostName, publicKey: publicKey)
    }

    public func removeRecipient(hostName: String) async throws {
        try checkMutation()
        _ = try roster.remove(hostName: hostName)
    }

    public func replaceRoster(_ roster: SopsRecipientRoster) throws {
        try checkMutation()
        self.roster = roster
    }

    private func checkMutation() throws {
        if behavior.failsMutation {
            throw AnixServiceError("The fixture SOPS recipients could not be saved.")
        }
    }
}

/// Deterministic secret lifecycle service that records the applied roster so
/// fixture views see the same recipients after a plan is applied.
public actor FixtureSecretLifecycleService: SecretLifecycleServicing {
    private let recipients: FixtureSopsRecipientService?

    public init(recipients: FixtureSopsRecipientService? = nil) {
        self.recipients = recipients
    }

    public func apply(_ plan: SecretLifecyclePlan) async throws -> SecretLifecycleReceipt {
        if let recipients {
            try await recipients.replaceRoster(plan.roster)
        }
        return SecretLifecycleReceipt(
            plan: plan,
            rewrittenFiles: plan.repositoryPaths
        )
    }
}

/// Deterministic legacy migration service that plans a fresh per-host file set
/// and records what it verified.
public actor FixtureSecretMigrationService: SecretMigrationServicing {
    private var pendingRequest: SecretMigrationRequest?

    public init(pendingRequest: SecretMigrationRequest? = nil) {
        self.pendingRequest = pendingRequest
    }

    public func pendingMigrationRequest() async throws -> SecretMigrationRequest? {
        pendingRequest
    }

    public func migrate(_ request: SecretMigrationRequest) async throws -> SecretMigrationReceipt {
        let plan = try SecretMigrationPlanner.plan(request)
        pendingRequest = nil
        return SecretMigrationReceipt(
            plan: plan,
            writtenFiles: plan.files.map(\.repositoryPath),
            verifiedHosts: plan.files.map(\.hostName)
        )
    }
}

/// Deterministic backup store that applies iCloud fallback, quota, and
/// conflict-copy naming rules.
public actor FixtureBackupService: BackupServicing {
    private let quotaBytes: Int64?
    public private(set) var receipts: [BackupReceipt] = []

    public init(quotaBytes: Int64? = nil) {
        self.quotaBytes = quotaBytes
    }

    public func store(
        _ manifest: BackupManifest,
        iCloudStatus: CapabilityStatus
    ) async throws -> BackupReceipt {
        guard manifest.schemaVersion == BackupManifest.currentSchemaVersion else {
            throw BackupError.unsupportedSchemaVersion(manifest.schemaVersion)
        }
        let requestedBytes = receipts.reduce(0) { $0 + $1.totalBytes } + manifest.totalBytes
        if let quotaBytes, requestedBytes > quotaBytes {
            throw BackupError.quotaExceeded(
                limitBytes: quotaBytes,
                requestedBytes: requestedBytes
            )
        }

        let baseName = "anix-backup-\(Int(manifest.createdAt.timeIntervalSince1970)).json"
        let fileName = BackupNameResolver.availableName(
            baseName: baseName,
            existing: receipts.map(\.fileName)
        )
        let receipt = BackupReceipt(
            manifest: manifest,
            destination: iCloudStatus.isAvailable ? .iCloud : .local,
            fileName: fileName,
            isConflictCopy: fileName != baseName,
            iCloudUnavailableReason: iCloudStatus.isAvailable
                ? nil
                : iCloudStatus.detailText,
            totalBytes: manifest.totalBytes
        )
        receipts.append(receipt)
        return receipt
    }
}

// MARK: - Account defaults

public struct FixtureAccountDefaultsBehavior: Equatable, Sendable {
    public var failsLoad: Bool
    public var failsSave: Bool
    public var failsSync: Bool

    public init(failsLoad: Bool = false, failsSave: Bool = false, failsSync: Bool = false) {
        self.failsLoad = failsLoad
        self.failsSave = failsSave
        self.failsSync = failsSync
    }
}

/// Deterministic account defaults store for tests and debug builds.
public actor FixtureAccountDefaultsStore: AccountDefaultsStoring {
    private var document: AccountDefaultsDocument
    private let remote: AccountDefaultsDocument
    private let availability: AccountDefaultsSyncAvailability
    private let behavior: FixtureAccountDefaultsBehavior

    public private(set) var loadCount = 0
    public private(set) var saveRequests: [AccountDefaultsDocument] = []
    public private(set) var syncRequests: [AccountDefaultsDocument] = []

    public init(
        document: AccountDefaultsDocument = AccountDefaultsDocument(),
        remote: AccountDefaultsDocument = AccountDefaultsDocument(),
        availability: AccountDefaultsSyncAvailability = .localOnly(
            reason: AccountDefaultsSync.localOnlyReason
        ),
        behavior: FixtureAccountDefaultsBehavior = FixtureAccountDefaultsBehavior()
    ) {
        self.document = document
        self.remote = remote
        self.availability = availability
        self.behavior = behavior
    }

    public var currentDocument: AccountDefaultsDocument {
        document
    }

    public func load() async throws -> AccountDefaultsDocument {
        loadCount += 1
        if behavior.failsLoad {
            throw AnixServiceError("The fixture account defaults could not be loaded.")
        }
        return document
    }

    public func save(_ document: AccountDefaultsDocument) async throws {
        saveRequests.append(document)
        if behavior.failsSave {
            throw AnixServiceError("The fixture account defaults could not be saved.")
        }
        self.document = document
    }

    public func syncAvailability() async -> AccountDefaultsSyncAvailability {
        availability
    }

    public func sync(local: AccountDefaultsDocument) async throws -> AccountDefaultsSyncResult {
        syncRequests.append(local)
        if behavior.failsSync {
            throw AnixServiceError("The fixture account defaults could not be synced.")
        }
        return try AccountDefaultsSync.reconcile(
            local: local,
            remote: remote,
            iCloudEntitled: availability.isAvailable
        )
    }
}

/// Deterministic security-scoped bookmark store for Drive mount tests.
public actor FixtureDriveBookmarkService: DriveBookmarkServicing {
    private var stored: [DriveBookmarkMount]
    private var nextID = 1

    public init(mounts: [DriveBookmarkMount] = []) {
        self.stored = mounts
    }

    public func mounts() async throws -> [DriveBookmarkMount] {
        stored
    }

    public func add(
        displayName: String,
        bookmarkData: Data
    ) async throws -> DriveBookmarkMount {
        let name = try DriveBookmarkValidator.name(displayName)
        guard !stored.contains(where: {
            $0.displayName.caseInsensitiveCompare(name) == .orderedSame
        }) else {
            throw DriveBookmarkError.duplicateName(name)
        }
        let data = try DriveBookmarkValidator.bookmarkData(bookmarkData)
        var id = "drive-bookmark-\(nextID)"
        while stored.contains(where: { $0.id == id }) {
            nextID += 1
            id = "drive-bookmark-\(nextID)"
        }
        nextID += 1
        let mount = DriveBookmarkMount(
            id: id,
            displayName: name,
            bookmarkData: data
        )
        stored.append(mount)
        return mount
    }

    public func remove(id: String) async throws {
        guard let index = stored.firstIndex(where: { $0.id == id }) else {
            throw DriveBookmarkError.notFound(id)
        }
        stored.remove(at: index)
    }

    public func refresh(id: String) async throws -> DriveBookmarkMount {
        guard let index = stored.firstIndex(where: { $0.id == id }) else {
            throw DriveBookmarkError.notFound(id)
        }
        stored[index].isStale = false
        return stored[index]
    }
}

/// Deterministic clipboard with bounded history for debug and tests.
@MainActor
public final class FixtureClipboardService: ClipboardServicing {
    private var history = ClipboardHistory()
    private var currentText: String?

    public init(initialText: String? = "anix fixture clipboard") {
        self.currentText = initialText
    }

    public func entries() -> [ClipboardEntry] {
        history.entries
    }

    public func clipboardText() -> String? {
        currentText
    }

    @discardableResult
    public func writeText(
        _ text: String,
        source: ClipboardSource,
        at date: Date
    ) throws -> ClipboardEntry {
        let validated = try ClipboardPolicy.validate(text)
        currentText = validated
        return history.record(validated, source: source, at: date)
    }

    public func clearClipboard() {
        currentText = nil
    }

    public func removeEntry(id: UUID) {
        history.remove(id: id)
    }

    public func clearHistory() {
        history.removeAll()
    }
}

/// Deterministic local notification permission and delivery store.
@MainActor
public final class FixtureNotificationService: NotificationServicing {
    private var status: NotificationAuthorization
    private var items: [AppNotification] = []

    public init(authorization: NotificationAuthorization = .notDetermined) {
        self.status = authorization
    }

    public func authorization() async -> NotificationAuthorization {
        status
    }

    public func requestAuthorization() async throws -> NotificationAuthorization {
        if status == .notDetermined {
            status = .authorized
        }
        return status
    }

    public func history() -> [AppNotification] {
        items
    }

    @discardableResult
    public func send(
        title: String,
        body: String,
        at date: Date
    ) async throws -> AppNotification {
        let validated = try NotificationPolicy.validate(title: title, body: body)
        let notification = AppNotification(
            title: validated.title,
            body: validated.body,
            createdAt: date
        )
        items.insert(notification, at: 0)
        if items.count > NotificationPolicy.maxHistoryEntries {
            items.removeLast(items.count - NotificationPolicy.maxHistoryEntries)
        }
        return notification
    }

    public func clearHistory() {
        items.removeAll()
    }
}

// MARK: - Live activities

/// Deterministic Live Activity service for tests and debug runs.
///
/// Records every lifecycle call and the state passed to it. Set `failsStart`
/// to simulate a start failure without touching ActivityKit.
@MainActor
public final class FixtureLiveActivityService: LiveActivityServicing {
    public var failsStart: Bool
    public private(set) var startCount = 0
    public private(set) var startedAt: Date?
    public private(set) var states: [BootstrapActivityState] = []
    public private(set) var updateCount = 0
    public private(set) var endCount = 0
    public private(set) var lastDismissDelay: TimeInterval?
    public private(set) var startFailure: (any Error)?

    private let failureMessage: String

    public init(
        failsStart: Bool = false,
        failureMessage: String = "The fixture live activity could not start."
    ) {
        self.failsStart = failsStart
        self.failureMessage = failureMessage
    }

    public func start(startedAt: Date, state: BootstrapActivityState) async throws {
        startCount += 1
        if failsStart {
            let error = AnixServiceError(failureMessage)
            startFailure = error
            throw error
        }
        self.startedAt = startedAt
        states.append(state)
    }

    public func update(_ state: BootstrapActivityState) async {
        updateCount += 1
        states.append(state)
    }

    public func end(_ state: BootstrapActivityState, keepVisibleFor seconds: TimeInterval) async {
        endCount += 1
        lastDismissDelay = seconds
        states.append(state)
    }
}

// MARK: - Media session

/// Deterministic media session service for tests and debug runs.
///
/// Seeds normalized Now Playing metadata, records every update, and can fail
/// updates without touching MediaPlayer.
@MainActor
public final class FixtureMediaSessionService: MediaSessionServicing {
    public var failsUpdate: Bool
    public let failureMessage: String
    public private(set) var updateCount = 0
    public private(set) var updates: [NowPlayingMetadata?] = []
    public private(set) var lastFailure: (any Error)?

    private var current: NowPlayingMetadata?
    private var handler: (@MainActor @Sendable (MediaRemoteCommand) -> Void)?

    public init(
        nowPlaying: NowPlayingMetadata? = nil,
        failsUpdate: Bool = false,
        failureMessage: String = "The fixture media session update failed."
    ) {
        self.failsUpdate = failsUpdate
        self.failureMessage = failureMessage
        self.current = nowPlaying.map(MediaSessionPolicy.normalize)
    }

    public func currentNowPlaying() -> NowPlayingMetadata? {
        current
    }

    public func update(_ metadata: NowPlayingMetadata?) throws {
        updateCount += 1
        if failsUpdate {
            let error = AnixServiceError(failureMessage)
            lastFailure = error
            throw error
        }
        let normalized = metadata.map(MediaSessionPolicy.normalize)
        updates.append(normalized)
        current = normalized
    }

    public func setRemoteCommandHandler(
        _ handler: (@MainActor @Sendable (MediaRemoteCommand) -> Void)?
    ) {
        self.handler = handler
    }

    public func simulateRemoteCommand(_ command: MediaRemoteCommand) {
        handler?(command)
    }
}

// MARK: - Guest audio

/// One playback buffer recorded by the fixture guest audio service.
public struct FixtureGuestAudioBuffer: Equatable, Sendable {
    public let samples: [Float]
    public let sampleRate: Double
    public let channels: Int

    public init(samples: [Float], sampleRate: Double, channels: Int) {
        self.samples = samples
        self.sampleRate = sampleRate
        self.channels = channels
    }
}

/// Deterministic guest audio service for tests and debug runs.
///
/// The default state starts stopped with a headphone output route and an
/// available input. Capture requests grant an unknown permission
/// automatically; set `capturePermission` to `.denied` or configure
/// `playbackError`/`captureError` to inject failures without touching
/// AVFoundation.
@MainActor
public final class FixtureGuestAudioService: GuestAudioServicing {
    public static let defaultState = GuestAudioState(
        route: .headphones,
        isInputAvailable: true
    )

    public private(set) var state: GuestAudioState
    public var playbackError: (any Error)?
    public var captureError: (any Error)?
    public private(set) var captureHandler: (
        @MainActor @Sendable (_ samples: [Float], _ sampleRate: Double, _ channels: Int) -> Void
    )?
    public private(set) var playbackEnabledCalls: [Bool] = []
    public private(set) var captureEnabledCalls: [Bool] = []
    public private(set) var scheduledBuffers: [FixtureGuestAudioBuffer] = []
    public private(set) var scheduledSamples: [Float] = []
    public private(set) var pendingScheduledFrames = 0
    public private(set) var interruptions: [GuestAudioInterruption] = []
    public private(set) var routeChangeCount = 0
    public private(set) var shutdownCount = 0

    private var isPlaybackRequested = false
    private var isCaptureRequested = false

    public init(
        state: GuestAudioState = GuestAudioState(route: .headphones, isInputAvailable: true),
        playbackError: (any Error)? = nil,
        captureError: (any Error)? = nil
    ) {
        self.state = state
        self.playbackError = playbackError
        self.captureError = captureError
        self.isPlaybackRequested = state.isPlaybackRunning
        self.isCaptureRequested = state.isCaptureRunning
    }

    public var route: GuestAudioOutputRoute {
        get { state.route }
        set { state.route = newValue }
    }

    public var capturePermission: GuestAudioCapturePermission {
        get { state.capturePermission }
        set { state.capturePermission = newValue }
    }

    public var isInputAvailable: Bool {
        get { state.isInputAvailable }
        set { state.isInputAvailable = newValue }
    }

    public var scheduledCount: Int { scheduledBuffers.count }

    public var lastScheduledSamples: [Float]? { scheduledBuffers.last?.samples }

    public var lastScheduledSampleRate: Double? { scheduledBuffers.last?.sampleRate }

    public var lastScheduledChannels: Int? { scheduledBuffers.last?.channels }

    public func setPlaybackEnabled(_ enabled: Bool) async {
        playbackEnabledCalls.append(enabled)
        guard enabled else {
            isPlaybackRequested = false
            pendingScheduledFrames = 0
            state.isPlaybackRunning = false
            state.errorMessage = nil
            updateSessionPhase()
            return
        }
        if let playbackError {
            isPlaybackRequested = false
            state.isPlaybackRunning = false
            state.errorMessage = Self.message(for: playbackError)
            updateSessionPhase()
            return
        }
        isPlaybackRequested = true
        state.isPlaybackRunning = true
        state.errorMessage = nil
        updateSessionPhase()
    }

    public func setCaptureEnabled(_ enabled: Bool) async throws {
        captureEnabledCalls.append(enabled)
        guard enabled else {
            isCaptureRequested = false
            state.isCaptureRunning = false
            state.errorMessage = nil
            updateSessionPhase()
            return
        }
        if state.capturePermission == .denied {
            let error = captureError
                ?? AnixServiceError(GuestAudioPlaybackPolicy.microphoneDeniedMessage)
            failCapture(error)
            throw error
        }
        if state.capturePermission == .unknown {
            state.capturePermission = .granted
        }
        if let captureError {
            failCapture(captureError)
            throw captureError
        }
        guard state.isInputAvailable else {
            let error = AnixServiceError(GuestAudioPlaybackPolicy.inputUnavailableMessage)
            failCapture(error)
            throw error
        }
        isCaptureRequested = true
        state.isCaptureRunning = true
        state.errorMessage = nil
        updateSessionPhase()
    }

    public func schedulePlayback(samples: [Float], sampleRate: Double, channels: Int) async throws {
        do {
            try GuestAudioPlaybackPolicy.validatePlayback(
                samples: samples,
                sampleRate: sampleRate,
                channels: channels,
                scheduledFrames: pendingScheduledFrames
            )
        } catch {
            state.errorMessage = Self.message(for: error)
            throw error
        }
        if let playbackError {
            state.errorMessage = Self.message(for: playbackError)
            throw playbackError
        }
        scheduledBuffers.append(
            FixtureGuestAudioBuffer(
                samples: samples,
                sampleRate: sampleRate,
                channels: channels
            )
        )
        scheduledSamples.append(contentsOf: samples)
        pendingScheduledFrames += samples.count / channels
        isPlaybackRequested = true
        state.isPlaybackRunning = true
        state.errorMessage = nil
        updateSessionPhase()
    }

    /// Clears pending scheduled frames as if every queued buffer finished.
    public func completeScheduledPlayback() {
        pendingScheduledFrames = 0
    }

    public func setCaptureHandler(
        _ handler: (
            @MainActor @Sendable (_ samples: [Float], _ sampleRate: Double, _ channels: Int) -> Void
        )?
    ) {
        captureHandler = handler
    }

    public func simulateCapture(samples: [Float], sampleRate: Double, channels: Int) {
        guard state.isCaptureRunning else { return }
        captureHandler?(samples, sampleRate, channels)
    }

    public func handleInterruption(_ interruption: GuestAudioInterruption) {
        interruptions.append(interruption)
        switch interruption {
        case .began:
            state.isPlaybackRunning = false
            state.isCaptureRunning = false
            state.sessionPhase = .interrupted
        case .ended(let shouldResume):
            if shouldResume && (isPlaybackRequested || isCaptureRequested) {
                state.isPlaybackRunning = isPlaybackRequested
                state.isCaptureRunning = isCaptureRequested
                state.sessionPhase = .active
            } else {
                if !shouldResume {
                    isPlaybackRequested = false
                    isCaptureRequested = false
                }
                pendingScheduledFrames = 0
                state.isPlaybackRunning = false
                state.isCaptureRunning = false
                state.sessionPhase = .stopped
            }
        }
    }

    public func handleRouteChange() {
        routeChangeCount += 1
        if state.isPlaybackRunning || state.isCaptureRunning {
            state.sessionPhase = .active
        }
    }

    public func shutdown() {
        shutdownCount += 1
        isPlaybackRequested = false
        isCaptureRequested = false
        pendingScheduledFrames = 0
        captureHandler = nil
        state = .idle
    }

    private func updateSessionPhase() {
        if state.isPlaybackRunning || state.isCaptureRunning {
            state.sessionPhase = .active
        } else if state.sessionPhase != .interrupted {
            state.sessionPhase = .stopped
        }
    }

    private func failCapture(_ error: any Error) {
        isCaptureRequested = false
        state.isCaptureRunning = false
        state.errorMessage = Self.message(for: error)
        updateSessionPhase()
    }

    private static func message(for error: any Error) -> String {
        (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
    }
}

/// One capture buffer pushed to the fixture session audio transport.
public struct FixtureCapturePush: Equatable, Sendable {
    public let hostPCM: Data
    public let guestSampleRate: UInt32
    public let guestChannels: UInt8
    public let guestFormat: AnixAudioBridgeSampleFormat

    public init(
        hostPCM: Data,
        guestSampleRate: UInt32,
        guestChannels: UInt8,
        guestFormat: AnixAudioBridgeSampleFormat
    ) {
        self.hostPCM = hostPCM
        self.guestSampleRate = guestSampleRate
        self.guestChannels = guestChannels
        self.guestFormat = guestFormat
    }
}

/// Deterministic session audio transport for tests and debug runs.
@MainActor
public final class FixtureGuestAudioSessionTransport: AnixSessionAudioTransporting {
    public var playbackChunks: [Data]
    public var failApply: Bool
    public var failRead: Bool
    public var failCapture: Bool
    public var errorMessage: String

    public private(set) var appliedRoutes: [AnixAudioBridgeRoute] = []
    public private(set) var inputAvailableValues: [Bool] = []
    public private(set) var appliedPermissions: [AnixAudioBridgeMicPermission] = []
    public private(set) var appliedStates: [AnixAudioBridgeSessionState] = []
    public private(set) var clearCount = 0
    public private(set) var capturePushes: [FixtureCapturePush] = []
    public private(set) var readCount = 0
    public private(set) var readMaxBytes: [Int] = []

    public init(
        playbackChunks: [Data] = [],
        failApply: Bool = false,
        failRead: Bool = false,
        failCapture: Bool = false,
        errorMessage: String = "Fixture audio transport failed."
    ) {
        self.playbackChunks = playbackChunks
        self.failApply = failApply
        self.failRead = failRead
        self.failCapture = failCapture
        self.errorMessage = errorMessage
    }

    public func setOutputRoute(
        _ route: AnixAudioBridgeRoute,
        inputAvailable: Bool
    ) throws {
        if failApply {
            throw AnixServiceError(errorMessage)
        }
        appliedRoutes.append(route)
        inputAvailableValues.append(inputAvailable)
    }

    public func setMicrophonePermission(
        _ permission: AnixAudioBridgeMicPermission
    ) throws {
        if failApply {
            throw AnixServiceError(errorMessage)
        }
        appliedPermissions.append(permission)
    }

    public func setSessionState(_ state: AnixAudioBridgeSessionState) throws {
        if failApply {
            throw AnixServiceError(errorMessage)
        }
        appliedStates.append(state)
    }

    public func clear() throws {
        clearCount += 1
    }

    public func readPlayback(maxBytes: Int) throws -> Data {
        readCount += 1
        readMaxBytes.append(maxBytes)
        if failRead {
            throw AnixServiceError(errorMessage)
        }
        guard !playbackChunks.isEmpty else { return Data() }
        return playbackChunks.removeFirst()
    }

    public func pushCapture(
        hostPCM: Data,
        guestSampleRate: UInt32,
        guestChannels: UInt8,
        guestFormat: AnixAudioBridgeSampleFormat
    ) throws {
        if failCapture {
            throw AnixServiceError(errorMessage)
        }
        capturePushes.append(
            FixtureCapturePush(
                hostPCM: hostPCM,
                guestSampleRate: guestSampleRate,
                guestChannels: guestChannels,
                guestFormat: guestFormat
            )
        )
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
    public let fileBrowser: FixtureFileBrowserService
    public let terminal: FixtureTerminalService
    public let hostHub: FixtureHostHubService
    public let hostProvisioning: FixtureHostProvisioningService
    public let hostCreation: FixtureHostCreationService
    public let sopsRecipients: FixtureSopsRecipientService
    public let secretLifecycle: FixtureSecretLifecycleService
    public let secretMigration: FixtureSecretMigrationService
    public let runtimeSettings: FixtureRuntimeSettingsService
    public let backups: FixtureBackupService
    public let driveBookmarks: FixtureDriveBookmarkService
    public let clipboard: FixtureClipboardService
    public let notifications: FixtureNotificationService
    public let capabilities: FixtureCapabilityProbe
    public let accountDefaults: FixtureAccountDefaultsStore
    public let liveActivities: FixtureLiveActivityService
    public let mediaSession: FixtureMediaSessionService
    public let backgroundKeepAlive: FixtureBackgroundKeepAliveService
    public let guestAudio: FixtureGuestAudioService
    public let guestAudioTransport: FixtureGuestAudioSessionTransport

    public init(
        arguments: [String] = ProcessInfo.processInfo.arguments,
        clock: FixtureClock = FixtureClock(),
        liveActivities: FixtureLiveActivityService = FixtureLiveActivityService(),
        mediaSession: FixtureMediaSessionService? = nil,
        backgroundKeepAlive: FixtureBackgroundKeepAliveService = FixtureBackgroundKeepAliveService(),
        guestAudio: FixtureGuestAudioService = FixtureGuestAudioService(),
        runtime: FixtureRuntimeController = FixtureRuntimeController(),
        guestAudioTransport: FixtureGuestAudioSessionTransport = FixtureGuestAudioSessionTransport()
    ) {
        let options = LaunchOptions(arguments: arguments)
        self.options = options
        self.runtime = runtime
        self.bootstrap = FixtureBootstrapService()
        self.secrets = FixtureSecretsBroker(state: options.skipBootstrap ? .present : .missing)
        let activeRepository: ConfigRepositorySummary?
        if options.skipBootstrap {
            activeRepository = options.worstCase
                ? Self.makeWorstCaseRepository()
                : ConfigRepositorySummary(
                    displayName: "Fixture Config",
                    location: "fixture://config"
                )
        } else {
            activeRepository = nil
        }
        self.configRepository = FixtureConfigRepositoryStore(active: activeRepository)
        let hosts: [HostSummary]
        if options.worstCase {
            hosts = Self.makeWorstCaseHosts(networkAvailable: !options.disableNetwork)
        } else if options.fixtureInventory {
            hosts = Self.makeHosts(networkAvailable: !options.disableNetwork)
        } else {
            hosts = []
        }
        self.inventory = FixtureHostInventory(hosts: hosts)
        self.clock = clock
        self.biometrics = FixtureBiometricAuthorizer()
        self.fileBrowser = FixtureFileBrowserService(worstCase: options.worstCase)
        self.terminal = FixtureTerminalService()
        self.hostHub = FixtureHostHubService(networkAvailable: !options.disableNetwork)
        self.hostProvisioning = FixtureHostProvisioningService()
        self.hostCreation = FixtureHostCreationService()
        let sopsRecipients = FixtureSopsRecipientService(
            recipients: options.skipBootstrap ? Self.makeSopsRecipients() : []
        )
        self.sopsRecipients = sopsRecipients
        self.secretLifecycle = FixtureSecretLifecycleService(recipients: sopsRecipients)
        self.secretMigration = FixtureSecretMigrationService(
            pendingRequest: options.skipBootstrap ? Self.makeSecretMigrationRequest() : nil
        )
        self.runtimeSettings = FixtureRuntimeSettingsService()
        self.backups = FixtureBackupService()
        var driveMounts = [
            DriveBookmarkMount(
                id: "drive-documents",
                displayName: "Drive Documents",
                bookmarkData: Data("fixture-bookmark-documents".utf8)
            ),
            DriveBookmarkMount(
                id: "drive-shared",
                displayName: "Shared Review",
                bookmarkData: Data("fixture-bookmark-shared".utf8),
                isStale: true
            ),
        ]
        if options.worstCase {
            driveMounts.append(
                DriveBookmarkMount(
                    id: "drive-worst-case-policy-review",
                    displayName: "Northwind Production Workstations Policy Review Archives 2026-Q4",
                    bookmarkData: Data("fixture-bookmark-worst-case".utf8),
                    isStale: true
                )
            )
        }
        self.driveBookmarks = FixtureDriveBookmarkService(mounts: driveMounts)
        self.clipboard = options.worstCase
            ? FixtureClipboardService(initialText: Self.worstCaseClipboardText)
            : FixtureClipboardService()
        self.notifications = FixtureNotificationService()
        self.capabilities = FixtureCapabilityProbe(
            profile: options.fixtureDeveloperSigned ? .developerSigned : .freeSideload
        )
        self.accountDefaults = FixtureAccountDefaultsStore(
            document: options.skipBootstrap
                ? Self.makeAccountDefaults(at: clock.now)
                : AccountDefaultsDocument(),
            availability: AccountDefaultsSync.availability(
                iCloudEntitled: options.fixtureDeveloperSigned
            )
        )
        self.liveActivities = liveActivities
        let initialNowPlaying: NowPlayingMetadata?
        if options.worstCase {
            initialNowPlaying = Self.makeWorstCaseNowPlaying()
        } else if options.skipBootstrap {
            initialNowPlaying = Self.makeFixtureNowPlaying()
        } else {
            initialNowPlaying = nil
        }
        self.mediaSession = mediaSession
            ?? FixtureMediaSessionService(nowPlaying: initialNowPlaying)
        self.backgroundKeepAlive = backgroundKeepAlive
        self.guestAudio = guestAudio
        self.guestAudioTransport = guestAudioTransport
    }

    public func makeModel() -> AppModel {
        let terminalService: any TerminalSessionServicing
        if options.fixtureTerminal {
            terminalService = terminal
        } else {
            terminalService = UnavailableTerminalService()
        }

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
            biometricsEnabled: !options.disableBiometrics,
            fileBrowser: fileBrowser,
            terminal: terminalService,
            hostHub: hostHub,
            hostProvisioning: hostProvisioning,
            hostCreation: hostCreation,
            secretMigration: secretMigration,
            secretLifecycle: secretLifecycle,
            sopsRecipients: sopsRecipients,
            runtimeSettings: runtimeSettings,
            capabilities: capabilities,
            accountDefaults: accountDefaults,
            backups: backups,
            driveBookmarks: driveBookmarks,
            clipboard: clipboard,
            notifications: notifications,
            widgetSnapshots: UnavailableWidgetSnapshotStore(),
            widgetTimelineReloader: UnavailableWidgetTimelineReloader(),
            liveActivities: liveActivities,
            mediaSession: mediaSession,
            backgroundKeepAlive: backgroundKeepAlive,
            guestAudio: guestAudio,
            guestAudioTransport: guestAudioTransport
        )

        if options.skipBootstrap {
            model.togglePin("editor")
            _ = model.launchWindow(appID: "editor", title: "Editor")

            if options.worstCase {
                let originalWorkspaceID = model.activeWorkspaceID
                model.renameWorkspace(
                    originalWorkspaceID,
                    to: "Aleksandra’s Workspace — 研究と開発 🚀"
                )

                let singleLetterWorkspaceID = model.createWorkspace(named: "A")
                _ = model.switchWorkspace(to: singleLetterWorkspaceID)
                _ = model.launchWindow(appID: "editor", title: "Editor")

                let migrationWorkspaceID = model.createWorkspace(
                    named: "northwind-industries-holdings-platform-migration-2026-q4"
                )
                _ = model.switchWorkspace(to: migrationWorkspaceID)
                for _ in 0..<1_284 {
                    _ = model.launchWindow(appID: "editor", title: "Editor")
                }

                let rtlWorkspaceID = model.createWorkspace(named: "مساحة العمل الرئيسية")
                _ = model.switchWorkspace(to: rtlWorkspaceID)

                _ = model.switchWorkspace(to: originalWorkspaceID)
            }
        }

        return model
    }

    private static func makeAccountDefaults(at date: Date) -> AccountDefaultsDocument {
        var document = AccountDefaultsDocument()
        document.set(.string("wi"), for: .linuxLogin, at: date)
        document.set(.string("wi"), for: .macLogin, at: date)
        document.set(.string("~/projects"), for: .projectsDir, at: date)
        document.set(.string("UTC"), for: .timeZone, at: date)
        document.set(.strings(["desktop"]), for: .modules, at: date)
        document.set(
            .stringMap(["home": "secrets/aphone.yaml"]),
            for: .secretReferences,
            at: date
        )
        return document
    }

    private static func makeHosts(networkAvailable: Bool) -> [HostSummary] {
        let onlineStatus: HostStatus = networkAvailable ? .online : .offline
        return [
            HostSummary(name: "aphone", kind: .ios, status: onlineStatus),
            HostSummary(name: "awsl", kind: .nixosWSL, status: onlineStatus),
            HostSummary(name: "amac", kind: .darwin, status: .offline),
        ]
    }

    private static func makeWorstCaseHosts(networkAvailable: Bool) -> [HostSummary] {
        let onlineStatus: HostStatus = networkAvailable ? .online : .offline
        return [
            HostSummary(name: "aphone", kind: .ios, status: onlineStatus),
            HostSummary(name: "awsl", kind: .nixosWSL, status: onlineStatus),
            HostSummary(name: "amac", kind: .darwin, status: .offline),
            HostSummary(
                name: "aworkstation-production-cluster",
                kind: .nixos,
                status: onlineStatus
            ),
            HostSummary(
                name: "amacbook-pro-16-inch-space-black",
                kind: .darwin,
                status: .unknown
            ),
            HostSummary(
                name: "anorthwind-production-cluster-01",
                kind: .nixos,
                status: .offline
            ),
            HostSummary(
                name: "ahomelab-storage-builder",
                kind: .nixosWSL,
                status: .unknown
            ),
        ]
    }

    private static func makeWorstCaseRepository() -> ConfigRepositorySummary {
        ConfigRepositorySummary(
            id: "fixture-worst-case-config",
            displayName: "Northwind Industries Holdings — Production Workstations Policy Configuration 2026",
            location: "file:///Users/aleksandra/Library/Mobile%20Documents/com~apple~CloudDocs/anix-configurations/production/wiśniewska-kowalczyk-workstations"
        )
    }

    private static func makeFixtureNowPlaying() -> NowPlayingMetadata {
        NowPlayingMetadata(
            id: "fixture-northwind-theme",
            title: "Northwind Systems Theme",
            artist: "Aleksandra Wiśniewska-Kowalczyk",
            album: "Guest Sessions",
            duration: 245,
            elapsedTime: 73,
            playbackState: .playing
        )
    }

    private static func makeWorstCaseNowPlaying() -> NowPlayingMetadata {
        NowPlayingMetadata(
            id: "fixture-worst-case-track-" + String(repeating: "northwind-", count: 16),
            title: "Northwind Industries Holdings — Production Workstations Policy Configuration 2026 Q4: 研究と開発 🚀 launch checklist ✅ — "
                + String(repeating: "production review ", count: 4),
            artist: "Aleksandra Wiśniewska-Kowalczyk & The Northwind Production Workstation Ensemble — 研究と開発 🚀 "
                + String(repeating: "featuring guest artists ", count: 4),
            album: "Guest Sessions from the Northwind Production Cluster — Complete Archive Edition 2026 "
                + String(repeating: "deluxe remastered ", count: 4),
            duration: 2 * 3600 + 45,
            elapsedTime: 95,
            playbackState: .paused
        )
    }

    private static let worstCaseClipboardText = """
    cd "/Users/aleksandra/Library/Mobile Documents/com~apple~CloudDocs/anix-configurations/production/wiśniewska-kowalczyk-workstations"
    nix flake check --print-build-logs
    sudo nixos-rebuild switch --flake .#aworkstation-production-cluster --show-trace
    echo "🚀 研究と開発 deployment checklist ✅ — 2026-Q4 Northwind production policy review complete"
    """

    private static func makeSopsRecipients() -> [SopsRecipient] {
        [
            SopsRecipient(
                hostName: "aphone",
                publicKey: "age1" + String(repeating: "q", count: 58)
            ),
            SopsRecipient(
                hostName: "awsl",
                publicKey: "age1" + String(repeating: "p", count: 58)
            ),
        ]
    }

    private static func makeSecretMigrationRequest() -> SecretMigrationRequest {
        SecretMigrationRequest(
            legacySharedRecipient: "age1" + String(repeating: "z", count: 58),
            hosts: makeSopsRecipients().map {
                SecretMigrationHost(
                    hostName: $0.hostName,
                    recipientPublicKey: $0.publicKey
                )
            },
            legacySecrets: ["hcli-api-key", "tailscale-authkey"],
            usage: [
                "hcli-api-key": ["aphone", "awsl"],
                "tailscale-authkey": ["awsl"],
            ]
        )
    }
}
#endif
