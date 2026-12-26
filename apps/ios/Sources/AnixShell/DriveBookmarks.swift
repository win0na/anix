import Foundation
import Observation

/// One document-picker security-scoped bookmark saved for iCloud Drive
/// folders that the guest may access.
public struct DriveBookmarkMount: Identifiable, Equatable, Sendable {
    public let id: String
    public var displayName: String
    public var bookmarkData: Data
    public var isStale: Bool

    public init(
        id: String,
        displayName: String,
        bookmarkData: Data,
        isStale: Bool = false
    ) {
        self.id = id
        self.displayName = displayName
        self.bookmarkData = bookmarkData
        self.isStale = isStale
    }
}

public enum DriveBookmarkError: LocalizedError, Equatable, Sendable {
    case emptyName
    case nameTooLong(Int)
    case invalidName(String)
    case duplicateName(String)
    case emptyBookmarkData
    case bookmarkTooLarge(Int)
    case notFound(String)

    public var errorDescription: String? {
        switch self {
        case .emptyName:
            return "Enter a name for the folder bookmark."
        case .nameTooLong(let limit):
            return "Folder bookmark names can be at most \(limit) characters."
        case .invalidName(let name):
            return "“\(name)” is not a valid folder bookmark name."
        case .duplicateName(let name):
            return "A folder bookmark named “\(name)” already exists."
        case .emptyBookmarkData:
            return "The document picker did not return a security-scoped bookmark."
        case .bookmarkTooLarge(let limit):
            return "The folder bookmark exceeds the \(limit)-byte limit."
        case .notFound(let id):
            return "The folder bookmark “\(id)” no longer exists."
        }
    }
}

public enum DriveBookmarkValidator {
    public static let maxNameLength = 64
    public static let maxBookmarkBytes = 1_048_576

    public static func name(_ raw: String) throws -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { throw DriveBookmarkError.emptyName }
        guard trimmed.count <= maxNameLength else {
            throw DriveBookmarkError.nameTooLong(maxNameLength)
        }
        guard trimmed != ".", trimmed != "..",
              !trimmed.contains("/"), !trimmed.contains("\\") else {
            throw DriveBookmarkError.invalidName(trimmed)
        }
        return trimmed
    }

    public static func bookmarkData(_ data: Data) throws -> Data {
        guard !data.isEmpty else {
            throw DriveBookmarkError.emptyBookmarkData
        }
        guard data.count <= maxBookmarkBytes else {
            throw DriveBookmarkError.bookmarkTooLarge(maxBookmarkBytes)
        }
        return data
    }
}

/// Stores, refreshes, and removes security-scoped folder bookmarks.
public protocol DriveBookmarkServicing: Sendable {
    func mounts() async throws -> [DriveBookmarkMount]
    func add(displayName: String, bookmarkData: Data) async throws -> DriveBookmarkMount
    func remove(id: String) async throws
    func refresh(id: String) async throws -> DriveBookmarkMount
}

public struct UnavailableDriveBookmarkService: DriveBookmarkServicing {
    private static let unavailableMessage =
        "The iCloud Drive bookmark service is not linked in this build."

    public init() {}

    public func mounts() async throws -> [DriveBookmarkMount] {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func add(displayName: String, bookmarkData: Data) async throws -> DriveBookmarkMount {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func remove(id: String) async throws {
        throw AnixServiceError(Self.unavailableMessage)
    }

    public func refresh(id: String) async throws -> DriveBookmarkMount {
        throw AnixServiceError(Self.unavailableMessage)
    }
}

@MainActor
@Observable
public final class DriveBookmarkModel {
    public private(set) var mounts: [DriveBookmarkMount] = []
    public private(set) var loadState: LoadState = .idle
    public private(set) var errorMessage: String?
    public private(set) var isWorking = false

    private let service: any DriveBookmarkServicing

    public init(service: any DriveBookmarkServicing = UnavailableDriveBookmarkService()) {
        self.service = service
    }

    public var isLoaded: Bool {
        loadState == .loaded
    }

    public var staleCount: Int {
        mounts.filter(\.isStale).count
    }

    public func load() async {
        loadState = .loading
        errorMessage = nil
        do {
            mounts = try await service.mounts()
            loadState = .loaded
        } catch {
            loadState = .failed(error.localizedDescription)
            errorMessage = error.localizedDescription
        }
    }

    @discardableResult
    public func add(displayName: String, bookmarkData: Data) async -> Bool {
        guard !isWorking else { return false }
        isWorking = true
        errorMessage = nil
        defer { isWorking = false }
        do {
            let mount = try await service.add(
                displayName: displayName,
                bookmarkData: bookmarkData
            )
            mounts.append(mount)
            mounts.sort {
                $0.displayName.localizedCaseInsensitiveCompare($1.displayName) == .orderedAscending
            }
            return true
        } catch {
            errorMessage = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func refresh(id: String) async -> Bool {
        guard !isWorking else { return false }
        isWorking = true
        errorMessage = nil
        defer { isWorking = false }
        do {
            let updated = try await service.refresh(id: id)
            if let index = mounts.firstIndex(where: { $0.id == id }) {
                mounts[index] = updated
            }
            return true
        } catch {
            errorMessage = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func remove(id: String) async -> Bool {
        guard !isWorking else { return false }
        isWorking = true
        errorMessage = nil
        defer { isWorking = false }
        do {
            try await service.remove(id: id)
            mounts.removeAll { $0.id == id }
            return true
        } catch {
            errorMessage = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    public func reportPickerError(_ error: Error) {
        let nsError = error as NSError
        guard !(nsError.domain == NSCocoaErrorDomain && nsError.code == NSUserCancelledError) else {
            return
        }
        errorMessage = error.localizedDescription
    }

    public func clearError() {
        errorMessage = nil
    }
}
