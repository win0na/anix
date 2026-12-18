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
    public static let fixtureTerminalArgument = "-anixFixtureTerminal"
    public static let disableBiometricsArgument = "-anixDisableBiometrics"
    public static let disableNetworkArgument = "-anixDisableNetwork"

    public var fixture: Bool
    public var skipBootstrap: Bool
    public var fixtureInventory: Bool
    public var fixtureTerminal: Bool
    public var disableBiometrics: Bool
    public var disableNetwork: Bool

    public var useFixtures: Bool {
        fixture
            || skipBootstrap
            || fixtureInventory
            || fixtureTerminal
            || disableBiometrics
            || disableNetwork
    }

    public init(arguments: [String] = ProcessInfo.processInfo.arguments) {
        let arguments = Set(arguments)
        self.fixture = arguments.contains(Self.fixtureArgument)
        self.skipBootstrap = arguments.contains(Self.skipBootstrapArgument)
        self.fixtureInventory = arguments.contains(Self.fixtureInventoryArgument)
        self.fixtureTerminal = arguments.contains(Self.fixtureTerminalArgument)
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

    public init() {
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
        self.fileBrowser = FixtureFileBrowserService()
        self.terminal = FixtureTerminalService()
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
            terminal: terminalService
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
