import Foundation
import Observation

public enum ClipboardSource: String, Codable, Equatable, Sendable {
    case host
    case guest

    public var displayName: String {
        switch self {
        case .host: "Host"
        case .guest: "Guest"
        }
    }
}

public struct ClipboardEntry: Identifiable, Equatable, Sendable {
    public let id: UUID
    public let text: String
    public let source: ClipboardSource
    public let createdAt: Date

    public init(
        id: UUID = UUID(),
        text: String,
        source: ClipboardSource,
        createdAt: Date
    ) {
        self.id = id
        self.text = text
        self.source = source
        self.createdAt = createdAt
    }
}

public enum ClipboardError: LocalizedError, Equatable, Sendable {
    case emptyText
    case textTooLarge(Int)

    public var errorDescription: String? {
        switch self {
        case .emptyText:
            return "Enter text before copying to the clipboard."
        case .textTooLarge(let limit):
            return "Clipboard text exceeds the \(limit)-byte limit."
        }
    }
}

public enum ClipboardPolicy {
    public static let maxTextBytes = 1_048_576
    public static let maxHistoryEntries = 20

    public static func validate(_ text: String) throws -> String {
        guard !text.isEmpty else {
            throw ClipboardError.emptyText
        }
        guard text.utf8.count <= maxTextBytes else {
            throw ClipboardError.textTooLarge(maxTextBytes)
        }
        return text
    }
}

/// Bounded clipboard history with repeated text moved to the front.
public struct ClipboardHistory: Equatable, Sendable {
    public private(set) var entries: [ClipboardEntry]

    public init(entries: [ClipboardEntry] = []) {
        self.entries = Array(entries.prefix(ClipboardPolicy.maxHistoryEntries))
    }

    @discardableResult
    public mutating func record(
        _ text: String,
        source: ClipboardSource,
        at date: Date,
        id: UUID = UUID()
    ) -> ClipboardEntry {
        entries.removeAll { $0.text == text }
        let entry = ClipboardEntry(
            id: id,
            text: text,
            source: source,
            createdAt: date
        )
        entries.insert(entry, at: 0)
        if entries.count > ClipboardPolicy.maxHistoryEntries {
            entries.removeLast(entries.count - ClipboardPolicy.maxHistoryEntries)
        }
        return entry
    }

    public mutating func remove(id: UUID) {
        entries.removeAll { $0.id == id }
    }

    public mutating func removeAll() {
        entries.removeAll()
    }
}

/// Bridges the host and guest clipboards only on explicit user action.
@MainActor
public protocol ClipboardServicing: Sendable {
    func entries() -> [ClipboardEntry]
    func clipboardText() -> String?
    @discardableResult
    func writeText(
        _ text: String,
        source: ClipboardSource,
        at date: Date
    ) throws -> ClipboardEntry
    func clearClipboard()
    func removeEntry(id: UUID)
    func clearHistory()
}

@MainActor
public final class UnavailableClipboardService: ClipboardServicing {
    public init() {}

    private func unavailable() -> AnixServiceError {
        AnixServiceError("The clipboard service is not linked in this build.")
    }

    public func entries() -> [ClipboardEntry] {
        []
    }

    public func clipboardText() -> String? {
        nil
    }

    public func writeText(
        _ text: String,
        source: ClipboardSource,
        at date: Date
    ) throws -> ClipboardEntry {
        throw unavailable()
    }

    public func clearClipboard() {}

    public func removeEntry(id: UUID) {}

    public func clearHistory() {}
}

@MainActor
@Observable
public final class ClipboardModel {
    public var draftText: String
    public private(set) var entries: [ClipboardEntry] = []
    public private(set) var clipboardText: String?
    public private(set) var errorMessage: String?

    private let service: any ClipboardServicing

    public init(service: any ClipboardServicing = UnavailableClipboardService()) {
        let initialText = service.clipboardText()
        self.service = service
        self.clipboardText = initialText
        self.draftText = initialText ?? ""
        refresh()
    }

    public var hasClipboardText: Bool {
        guard let clipboardText else { return false }
        return !clipboardText.isEmpty
    }

    public func refresh() {
        entries = service.entries()
        clipboardText = service.clipboardText()
    }

    @discardableResult
    public func copyDraft(at date: Date = Date()) -> Bool {
        do {
            _ = try service.writeText(draftText, source: .host, at: date)
            errorMessage = nil
            refresh()
            return true
        } catch {
            errorMessage = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func copyEntry(_ entry: ClipboardEntry, at date: Date = Date()) -> Bool {
        do {
            _ = try service.writeText(entry.text, source: entry.source, at: date)
            errorMessage = nil
            refresh()
            return true
        } catch {
            errorMessage = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func pasteLatest() -> Bool {
        guard let text = service.clipboardText(), !text.isEmpty else {
            errorMessage = "The shared clipboard is empty."
            return false
        }
        draftText = text
        errorMessage = nil
        refresh()
        return true
    }

    public func clearClipboard() {
        service.clearClipboard()
        refresh()
    }

    public func removeEntry(id: UUID) {
        service.removeEntry(id: id)
        refresh()
    }

    public func clearHistory() {
        service.clearHistory()
        refresh()
    }

    public func dismissError() {
        errorMessage = nil
    }
}
