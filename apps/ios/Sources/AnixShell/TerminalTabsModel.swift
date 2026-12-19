import Foundation
import Observation

// MARK: - Identifiers and value types

/// Stable identity for one terminal tab.
public struct TerminalTabID: Hashable, Codable, Sendable {
    public let rawValue: UUID

    public init(rawValue: UUID = UUID()) {
        self.rawValue = rawValue
    }
}

/// The character grid size reported to a terminal session.
public struct TerminalSize: Equatable, Hashable, Sendable {
    public var columns: Int
    public var rows: Int

    public init(columns: Int = 80, rows: Int = 24) {
        self.columns = columns
        self.rows = rows
    }
}

public enum TerminalTabKind: String, Equatable, Sendable {
    case local
    case ssh

    public var displayName: String {
        switch self {
        case .local: "Local"
        case .ssh: "SSH"
        }
    }
}

public enum TerminalTabState: Equatable, Sendable {
    case connecting
    case running
    case exited(Int32)
    case failed(String)

    public var isRunning: Bool {
        if case .running = self { return true }
        return false
    }
}

/// One poll of terminal output plus an optional exit code.
public struct TerminalSessionOutput: Equatable, Sendable {
    public var output: String
    public var exitCode: Int32?

    public init(output: String = "", exitCode: Int32? = nil) {
        self.output = output
        self.exitCode = exitCode
    }

    public var isEmpty: Bool {
        output.isEmpty && exitCode == nil
    }
}

/// Common keyboard toolbar keys and the control sequences they send.
public enum TerminalKey: String, CaseIterable, Identifiable, Sendable {
    case controlC = "Ctrl-C"
    case tab = "Tab"
    case escape = "Esc"

    public var id: String { rawValue }

    public var title: String { rawValue }

    public var sequence: String {
        switch self {
        case .controlC: "\u{03}"
        case .tab: "\t"
        case .escape: "\u{1B}"
        }
    }
}

/// SSH target validation for native terminal sessions.
///
/// A target is either `user@host` or a bare `host`.
public enum TerminalTarget {
    public static func normalized(_ raw: String) throws -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            throw AnixServiceError("Enter an SSH target.")
        }
        guard !trimmed.contains(where: { $0.isWhitespace }) else {
            throw AnixServiceError("SSH targets cannot contain spaces.")
        }
        let parts = trimmed.split(separator: "@", omittingEmptySubsequences: false)
        switch parts.count {
        case 1:
            let host = String(parts[0])
            guard isValidHost(host) else {
                throw AnixServiceError("Enter a valid SSH host.")
            }
        case 2:
            let user = String(parts[0])
            let host = String(parts[1])
            guard isValidUser(user) else {
                throw AnixServiceError("Enter a valid SSH user.")
            }
            guard isValidHost(host) else {
                throw AnixServiceError("Enter a valid SSH host.")
            }
        default:
            throw AnixServiceError("Use user@host or host.")
        }
        return trimmed
    }

    public static func isValid(_ raw: String) -> Bool {
        (try? normalized(raw)) != nil
    }

    private static func isValidUser(_ user: String) -> Bool {
        guard !user.isEmpty, user.count <= 32 else { return false }
        guard let first = user.first,
              first.isLetter || first.isNumber || first == "_"
        else {
            return false
        }
        return user.allSatisfy { character in
            character.isLetter
                || character.isNumber
                || character == "."
                || character == "_"
                || character == "-"
        }
    }

    private static func isValidHost(_ host: String) -> Bool {
        guard !host.isEmpty, host.count <= 253 else { return false }
        let labels = host.split(separator: ".", omittingEmptySubsequences: false)
        guard !labels.isEmpty else { return false }
        for label in labels {
            guard !label.isEmpty, label.count <= 63 else { return false }
            guard let first = label.first, let last = label.last else { return false }
            guard first.isLetter || first.isNumber else { return false }
            guard last.isLetter || last.isNumber else { return false }
            guard label.allSatisfy({ character in
                character.isLetter || character.isNumber || character == "-"
            }) else {
                return false
            }
        }
        return true
    }
}

/// One terminal tab shown in the workspace tab bar.
public struct TerminalTab: Identifiable, Equatable, Sendable {
    public let id: TerminalTabID
    public var title: String
    public let kind: TerminalTabKind
    public let target: String?
    public var state: TerminalTabState
    public var output: String
    public var exitCode: Int32?
    public var size: TerminalSize

    public init(
        id: TerminalTabID = TerminalTabID(),
        title: String,
        kind: TerminalTabKind,
        target: String? = nil,
        state: TerminalTabState = .connecting,
        output: String = "",
        exitCode: Int32? = nil,
        size: TerminalSize = TerminalSize()
    ) {
        self.id = id
        self.title = title
        self.kind = kind
        self.target = target
        self.state = state
        self.output = output
        self.exitCode = exitCode
        self.size = size
    }
}

// MARK: - Model

/// Observable state for native terminal tabs and SSH sessions.
///
/// All terminal I/O goes through an injected `TerminalSessionServicing`
/// implementation so tests and debug runs can use deterministic fixtures. The
/// model owns tab lifecycle, selection, input echo, output draining, resize,
/// and error reporting; views stay thin.
@MainActor
@Observable
public final class TerminalTabsModel {
    public private(set) var tabs: [TerminalTab] = []
    public private(set) var activeTabID: TerminalTabID?
    public private(set) var errorMessage: String?
    public var inputText: String = ""

    private let service: any TerminalSessionServicing
    private var openedSessionIDs: Set<TerminalTabID> = []
    private var drainingTabs: Set<TerminalTabID> = []

    public init(service: any TerminalSessionServicing) {
        self.service = service
    }

    // MARK: Derived state

    public var isEmpty: Bool {
        tabs.isEmpty
    }

    public var activeTab: TerminalTab? {
        guard let activeTabID else { return nil }
        return tabs.first { $0.id == activeTabID }
    }

    public var activeTabIsRunning: Bool {
        activeTab?.state.isRunning == true
    }

    public func dismissError() {
        errorMessage = nil
    }

    // MARK: Opening tabs

    @discardableResult
    public func openLocalTab() async -> TerminalTabID? {
        let id = TerminalTabID()
        let tab = TerminalTab(id: id, title: "Local Shell", kind: .local)
        tabs.append(tab)
        activeTabID = id
        errorMessage = nil

        do {
            try await service.openLocalShell(id: id)
        } catch {
            let message = error.localizedDescription
            if let index = tabs.firstIndex(where: { $0.id == id }) {
                tabs[index].state = .failed(message)
                errorMessage = message
                return id
            }
            try? await service.close(id: id)
            return nil
        }
        await finishOpen(id: id)
        return tabs.contains { $0.id == id } ? id : nil
    }

    @discardableResult
    public func openSSHTab(target: String) async -> TerminalTabID? {
        let normalized: String
        do {
            normalized = try TerminalTarget.normalized(target)
        } catch {
            errorMessage = error.localizedDescription
            return nil
        }

        let id = TerminalTabID()
        let tab = TerminalTab(
            id: id,
            title: normalized,
            kind: .ssh,
            target: normalized
        )
        tabs.append(tab)
        activeTabID = id
        errorMessage = nil

        do {
            try await service.openSSH(id: id, target: normalized)
        } catch {
            let message = error.localizedDescription
            if let index = tabs.firstIndex(where: { $0.id == id }) {
                tabs[index].state = .failed(message)
                errorMessage = message
                return id
            }
            try? await service.close(id: id)
            return nil
        }
        await finishOpen(id: id)
        return tabs.contains { $0.id == id } ? id : nil
    }

    private func finishOpen(id: TerminalTabID) async {
        guard let index = tabs.firstIndex(where: { $0.id == id }) else {
            // The tab was closed while the service was opening it.
            try? await service.close(id: id)
            return
        }
        openedSessionIDs.insert(id)
        tabs[index].state = .running
        await drainOutput(for: id)
    }

    // MARK: Tab lifecycle

    public func selectTab(_ id: TerminalTabID) {
        guard tabs.contains(where: { $0.id == id }) else { return }
        activeTabID = id
    }

    @discardableResult
    public func renameTab(_ id: TerminalTabID, to title: String) -> Bool {
        let trimmed = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            errorMessage = "Enter a tab name."
            return false
        }
        guard let index = tabs.firstIndex(where: { $0.id == id }) else {
            errorMessage = "The terminal tab no longer exists."
            return false
        }
        tabs[index].title = trimmed
        errorMessage = nil
        return true
    }

    public func closeTab(_ id: TerminalTabID) async {
        guard let index = tabs.firstIndex(where: { $0.id == id }) else { return }
        tabs.remove(at: index)
        if activeTabID == id {
            if index < tabs.count {
                activeTabID = tabs[index].id
            } else if let last = tabs.last {
                activeTabID = last.id
            } else {
                activeTabID = nil
            }
        }
        guard openedSessionIDs.remove(id) != nil else { return }
        do {
            try await service.close(id: id)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    // MARK: Input

    /// Submits one line to the active tab. The model echoes the submitted line
    /// so fixture and bridged services only need to return program output and
    /// the next prompt.
    @discardableResult
    public func submitInput(_ text: String? = nil) async -> Bool {
        let raw = text ?? inputText
        guard let id = activeTabID,
              let index = tabs.firstIndex(where: { $0.id == id })
        else {
            errorMessage = "Open a terminal tab first."
            return false
        }
        guard tabs[index].state.isRunning else {
            errorMessage = "This terminal tab is not running."
            return false
        }

        var line = raw
        while line.hasSuffix("\n") || line.hasSuffix("\r") {
            line.removeLast()
        }
        let payload = line + "\n"
        errorMessage = nil

        do {
            try await service.write(payload, to: id)
        } catch {
            let message = error.localizedDescription
            if let currentIndex = tabs.firstIndex(where: { $0.id == id }) {
                tabs[currentIndex].state = .failed(message)
            }
            errorMessage = message
            return false
        }

        guard let currentIndex = tabs.firstIndex(where: { $0.id == id }) else {
            return false
        }
        tabs[currentIndex].output += payload
        inputText = ""
        await drainOutput(for: id)
        return true
    }

    public func sendKey(_ key: TerminalKey) async {
        guard let id = activeTabID,
              let index = tabs.firstIndex(where: { $0.id == id })
        else {
            errorMessage = "Open a terminal tab first."
            return
        }
        guard tabs[index].state.isRunning else {
            errorMessage = "This terminal tab is not running."
            return
        }
        errorMessage = nil
        do {
            try await service.write(key.sequence, to: id)
        } catch {
            let message = error.localizedDescription
            if let currentIndex = tabs.firstIndex(where: { $0.id == id }) {
                tabs[currentIndex].state = .failed(message)
            }
            errorMessage = message
            return
        }
        await drainOutput(for: id)
    }

    // MARK: Output and resize

    /// Drains pending output for every running tab.
    public func drainOutput() async {
        let runningIDs = tabs.filter { $0.state.isRunning }.map(\.id)
        for id in runningIDs {
            await drainOutput(for: id)
        }
    }

    /// Polls the service for one tab until it has no more output or exits.
    public func drainOutput(for id: TerminalTabID) async {
        guard !drainingTabs.contains(id) else { return }
        drainingTabs.insert(id)
        defer { drainingTabs.remove(id) }

        var iterations = 0
        while iterations < 1_024 {
            iterations += 1
            guard let index = tabs.firstIndex(where: { $0.id == id }),
                  tabs[index].state.isRunning
            else {
                return
            }

            let chunk: TerminalSessionOutput
            do {
                chunk = try await service.readOutput(from: id)
            } catch {
                let message = error.localizedDescription
                guard let currentIndex = tabs.firstIndex(where: { $0.id == id }) else {
                    return
                }
                tabs[currentIndex].state = .failed(message)
                errorMessage = message
                return
            }

            guard let currentIndex = tabs.firstIndex(where: { $0.id == id }) else {
                return
            }
            if !chunk.output.isEmpty {
                tabs[currentIndex].output += chunk.output
            }
            if let exitCode = chunk.exitCode {
                tabs[currentIndex].exitCode = exitCode
                tabs[currentIndex].state = .exited(exitCode)
                return
            }
            if chunk.output.isEmpty {
                return
            }
        }
    }

    public func resize(_ id: TerminalTabID, columns: Int, rows: Int) async {
        guard columns > 0, rows > 0 else {
            errorMessage = "Terminal size must be positive."
            return
        }
        guard let index = tabs.firstIndex(where: { $0.id == id }) else { return }
        let newSize = TerminalSize(columns: columns, rows: rows)
        guard tabs[index].size != newSize else { return }
        tabs[index].size = newSize

        guard tabs[index].state.isRunning else { return }
        errorMessage = nil
        do {
            try await service.resize(id: id, size: newSize)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    public func resizeActive(columns: Int, rows: Int) async {
        guard let id = activeTabID else { return }
        await resize(id, columns: columns, rows: rows)
    }
}
