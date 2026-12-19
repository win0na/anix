import Foundation
import Observation

// MARK: - Host detail value types

/// The per-host overview fields shown at the top of the host detail.
public struct HostOverview: Equatable, Hashable, Sendable {
    public var address: String
    public var operatingSystem: String
    public var architecture: String
    public var uptime: String?
    public var configRevision: String?
    public var lastSeen: Date?

    public init(
        address: String,
        operatingSystem: String,
        architecture: String,
        uptime: String? = nil,
        configRevision: String? = nil,
        lastSeen: Date? = nil
    ) {
        self.address = address
        self.operatingSystem = operatingSystem
        self.architecture = architecture
        self.uptime = uptime
        self.configRevision = configRevision
        self.lastSeen = lastSeen
    }
}

/// One host's inventory summary plus the detail fields for the hub.
public struct HostDetail: Identifiable, Equatable, Hashable, Sendable {
    public var id: String {
        summary.id
    }

    public var summary: HostSummary
    public var overview: HostOverview

    public init(summary: HostSummary, overview: HostOverview) {
        self.summary = summary
        self.overview = overview
    }
}

// MARK: - Doctor checks

public enum DoctorCheckStatus: String, CaseIterable, Equatable, Hashable, Sendable {
    case pass
    case warn
    case fail

    public var displayName: String {
        switch self {
        case .pass: "Pass"
        case .warn: "Warning"
        case .fail: "Fail"
        }
    }
}

/// One doctor finding for a host.
public struct HostDoctorCheck: Identifiable, Equatable, Hashable, Sendable {
    public let id: String
    public var title: String
    public var status: DoctorCheckStatus
    public var detail: String

    public init(
        id: String? = nil,
        title: String,
        status: DoctorCheckStatus,
        detail: String
    ) {
        self.id = id ?? title
        self.title = title
        self.status = status
        self.detail = detail
    }
}

// MARK: - Logs

public enum HostLogLevel: String, CaseIterable, Equatable, Hashable, Sendable {
    case debug
    case info
    case warn
    case error

    public var displayName: String {
        switch self {
        case .debug: "Debug"
        case .info: "Info"
        case .warn: "Warn"
        case .error: "Error"
        }
    }
}

/// One log line returned by the host hub or appended by a running action.
public struct HostLogLine: Identifiable, Equatable, Hashable, Sendable {
    public let id: String
    public var timestamp: Date
    public var level: HostLogLevel
    public var message: String

    public init(
        id: String = UUID().uuidString,
        timestamp: Date,
        level: HostLogLevel,
        message: String
    ) {
        self.id = id
        self.timestamp = timestamp
        self.level = level
        self.message = message
    }
}

/// The level filter applied to the visible host log.
public enum HostLogFilter: String, CaseIterable, Identifiable, Equatable, Hashable, Sendable {
    case all
    case debug
    case info
    case warn
    case error

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .all: "All"
        case .debug: "Debug"
        case .info: "Info"
        case .warn: "Warn"
        case .error: "Error"
        }
    }

    public var level: HostLogLevel? {
        switch self {
        case .all: nil
        case .debug: .debug
        case .info: .info
        case .warn: .warn
        case .error: .error
        }
    }

    public func includes(_ line: HostLogLine) -> Bool {
        guard let level else { return true }
        return line.level == level
    }
}

// MARK: - Actions and confirmation

public enum HostActionKind: String, Equatable, Hashable, Sendable {
    case runDoctor
    case rebuild

    public var title: String {
        switch self {
        case .runDoctor: "Run Doctor"
        case .rebuild: "Rebuild"
        }
    }
}

public enum HostActionState: Equatable, Sendable {
    case idle
    case running(HostActionKind)
    case succeeded(HostActionKind)
    case failed(HostActionKind, String)

    public var isRunning: Bool {
        if case .running = self { return true }
        return false
    }

    public var kind: HostActionKind? {
        switch self {
        case .idle:
            return nil
        case .running(let kind):
            return kind
        case .succeeded(let kind):
            return kind
        case .failed(let kind, _):
            return kind
        }
    }

    public var failureMessage: String? {
        switch self {
        case .failed(_, let message):
            return message
        case .idle, .running, .succeeded:
            return nil
        }
    }
}

/// A pending typed confirmation for a destructive host action.
public struct HostActionConfirmation: Identifiable, Equatable, Sendable {
    public let id: String
    public let action: HostActionKind
    public let hostID: String
    public let hostName: String
    public let requiredText: String

    public init(
        action: HostActionKind,
        hostID: String,
        hostName: String,
        requiredText: String
    ) {
        self.id = "\(action.rawValue)-\(hostID)"
        self.action = action
        self.hostID = hostID
        self.hostName = hostName
        self.requiredText = requiredText
    }
}

// MARK: - Model

/// Observable state for the native Host Hub.
///
/// The model owns the host selection mirror, loaded detail, doctor checks,
/// logs, log filtering and follow pause state, and the confirmation-gated
/// rebuild action. All I/O goes through an injected `HostHubServicing`
/// implementation so tests and debug runs use deterministic fixtures.
@MainActor
@Observable
public final class HostHubModel {
    public private(set) var hosts: [HostSummary]
    public private(set) var selectedHostID: HostSummary.ID?
    public private(set) var detail: HostDetail?
    public private(set) var checks: [HostDoctorCheck] = []
    public private(set) var logs: [HostLogLine] = []
    public var logFilter: HostLogFilter = .all
    public private(set) var isLogFollowPaused = false
    public private(set) var loadState: LoadState = .idle
    public private(set) var errorMessage: String?
    public private(set) var actionState: HostActionState = .idle
    public private(set) var pendingConfirmation: HostActionConfirmation?
    public var confirmationText: String = ""

    private let service: any HostHubServicing
    private var bufferedLogs: [HostLogLine] = []

    public init(
        service: any HostHubServicing,
        hosts: [HostSummary] = [],
        selectedHostID: HostSummary.ID? = nil
    ) {
        self.service = service
        self.hosts = hosts
        if let selectedHostID, hosts.contains(where: { $0.id == selectedHostID }) {
            self.selectedHostID = selectedHostID
        } else {
            self.selectedHostID = nil
        }
    }

    // MARK: Derived state

    public var selectedHost: HostSummary? {
        guard let selectedHostID else { return nil }
        return hosts.first { $0.id == selectedHostID }
    }

    public var isLoading: Bool {
        loadState.isLoading
    }

    public var filteredLogs: [HostLogLine] {
        logs.filter { logFilter.includes($0) }
    }

    public var bufferedLogCount: Int {
        bufferedLogs.count
    }

    public var doctorStatusSummary: String {
        guard !checks.isEmpty else { return "No checks" }
        let failures = checks.filter { $0.status == .fail }.count
        let warnings = checks.filter { $0.status == .warn }.count
        let failureText = failures == 1 ? "1 failed" : "\(failures) failed"
        let warningText = warnings == 1 ? "1 warning" : "\(warnings) warnings"
        if failures > 0 && warnings > 0 {
            return "\(failureText), \(warningText)"
        }
        if failures > 0 {
            return failureText
        }
        if warnings > 0 {
            return warningText
        }
        return "All checks passed"
    }

    public var canRunDoctor: Bool {
        selectedHost != nil && !actionState.isRunning && pendingConfirmation == nil
    }

    /// The reason rebuild cannot be requested, or nil when the button is active.
    public var rebuildDisabledReason: String? {
        guard let host = selectedHost else { return "Select a host first." }
        if actionState.isRunning {
            return "An action is already running on this host."
        }
        if pendingConfirmation != nil {
            return "Confirm or cancel the pending rebuild."
        }
        switch host.status {
        case .online:
            return nil
        case .offline:
            return "Host is offline. Rebuild is disabled until it reconnects."
        case .unknown:
            return "Host status is unknown. Refresh the inventory before rebuilding."
        }
    }

    public var canRequestRebuild: Bool {
        rebuildDisabledReason == nil
    }

    public var isConfirmationTextValid: Bool {
        guard let pendingConfirmation else { return false }
        return confirmationText.trimmingCharacters(in: .whitespacesAndNewlines)
            == pendingConfirmation.requiredText
    }

    public var canConfirmRebuild: Bool {
        guard let pendingConfirmation, !actionState.isRunning else { return false }
        guard selectedHostID == pendingConfirmation.hostID else { return false }
        guard let host = hosts.first(where: { $0.id == pendingConfirmation.hostID }) else {
            return false
        }
        return host.status == .online && isConfirmationTextValid
    }

    // MARK: Host list and selection

    /// Syncs the inventory list and resolves the selected host.
    public func updateHosts(
        _ updated: [HostSummary],
        selectedHostID preferred: HostSummary.ID? = nil
    ) async {
        hosts = updated
        if let preferred, updated.contains(where: { $0.id == preferred }) {
            if selectedHostID != preferred || detail == nil {
                await selectHost(preferred)
            } else {
                syncSelectedSummary()
            }
            return
        }
        if let current = selectedHostID, updated.contains(where: { $0.id == current }) {
            syncSelectedSummary()
            return
        }
        if let first = updated.first {
            await selectHost(first.id)
        } else {
            resetSelection()
        }
    }

    public func selectHost(_ id: HostSummary.ID) async {
        guard let host = hosts.first(where: { $0.id == id }) else { return }
        if selectedHostID == host.id, detail != nil {
            syncSelectedSummary()
            return
        }
        if selectedHostID == host.id, loadState.isLoading {
            return
        }

        selectedHostID = host.id
        pendingConfirmation = nil
        confirmationText = ""
        actionState = .idle
        errorMessage = nil
        detail = nil
        checks = []
        logs = []
        bufferedLogs = []
        isLogFollowPaused = false
        await loadSelectedHost()
    }

    public func loadSelectedHost() async {
        guard let id = selectedHostID,
              hosts.contains(where: { $0.id == id })
        else {
            return
        }

        loadState = .loading
        errorMessage = nil
        do {
            let loadedDetail = try await service.loadDetail(for: id)
            guard selectedHostID == id else { return }
            let loadedChecks = try await service.loadDoctorChecks(for: id)
            guard selectedHostID == id else { return }
            let loadedLogs = try await service.loadLogs(for: id)
            guard selectedHostID == id else { return }

            detail = loadedDetail
            checks = loadedChecks
            logs = loadedLogs
            bufferedLogs = []
            loadState = .loaded
            syncSelectedSummary()
        } catch {
            guard selectedHostID == id else { return }
            let message = error.localizedDescription
            detail = nil
            checks = []
            logs = []
            bufferedLogs = []
            loadState = .failed(message)
            errorMessage = message
        }
    }

    public func reloadSelectedHost() async {
        await loadSelectedHost()
    }

    public func dismissError() {
        errorMessage = nil
    }

    private func syncSelectedSummary() {
        guard let id = selectedHostID,
              let host = hosts.first(where: { $0.id == id }),
              var current = detail
        else {
            return
        }
        if current.summary != host {
            current.summary = host
            detail = current
        }
    }

    private func resetSelection() {
        selectedHostID = nil
        detail = nil
        checks = []
        logs = []
        bufferedLogs = []
        isLogFollowPaused = false
        pendingConfirmation = nil
        confirmationText = ""
        actionState = .idle
        errorMessage = nil
        loadState = .idle
    }

    // MARK: Logs

    public func setLogFollowPaused(_ paused: Bool) {
        guard isLogFollowPaused != paused else { return }
        isLogFollowPaused = paused
        if !paused {
            logs.append(contentsOf: bufferedLogs)
            bufferedLogs = []
        }
    }

    public func toggleLogFollow() {
        setLogFollowPaused(!isLogFollowPaused)
    }

    public func clearLogs() {
        logs = []
        bufferedLogs = []
    }

    private func receiveLiveLog(_ line: HostLogLine, for hostID: HostSummary.ID) {
        guard selectedHostID == hostID else { return }
        if isLogFollowPaused {
            bufferedLogs.append(line)
        } else {
            logs.append(line)
        }
    }

    // MARK: Actions

    @discardableResult
    public func runDoctor() async -> Bool {
        guard let hostID = selectedHostID, canRunDoctor else { return false }
        errorMessage = nil
        actionState = .running(.runDoctor)
        do {
            let updatedChecks = try await service.runDoctor(for: hostID) { [weak self] line in
                await self?.receiveLiveLog(line, for: hostID)
            }
            guard selectedHostID == hostID else {
                actionState = .idle
                return false
            }
            checks = updatedChecks
            actionState = .succeeded(.runDoctor)
            return true
        } catch {
            guard selectedHostID == hostID else {
                actionState = .idle
                return false
            }
            let message = error.localizedDescription
            actionState = .failed(.runDoctor, message)
            errorMessage = message
            return false
        }
    }

    /// Opens the typed confirmation for rebuilding the selected online host.
    @discardableResult
    public func requestRebuild() -> Bool {
        guard let host = selectedHost, canRequestRebuild else { return false }
        pendingConfirmation = HostActionConfirmation(
            action: .rebuild,
            hostID: host.id,
            hostName: host.name,
            requiredText: host.name
        )
        confirmationText = ""
        errorMessage = nil
        return true
    }

    public func cancelConfirmation() {
        pendingConfirmation = nil
        confirmationText = ""
    }

    /// Runs the confirmed rebuild. Rejects a mismatch, offline host, or busy state.
    @discardableResult
    public func confirmRebuild() async -> Bool {
        guard let confirmation = pendingConfirmation,
              confirmation.action == .rebuild,
              canConfirmRebuild
        else {
            return false
        }
        let hostID = confirmation.hostID
        pendingConfirmation = nil
        confirmationText = ""
        return await performRebuild(for: hostID)
    }

    private func performRebuild(for hostID: HostSummary.ID) async -> Bool {
        errorMessage = nil
        actionState = .running(.rebuild)
        do {
            try await service.rebuild(for: hostID) { [weak self] line in
                await self?.receiveLiveLog(line, for: hostID)
            }
            guard selectedHostID == hostID else {
                actionState = .idle
                return false
            }
            actionState = .succeeded(.rebuild)
            return true
        } catch {
            guard selectedHostID == hostID else {
                actionState = .idle
                return false
            }
            let message = error.localizedDescription
            actionState = .failed(.rebuild, message)
            errorMessage = message
            return false
        }
    }
}
