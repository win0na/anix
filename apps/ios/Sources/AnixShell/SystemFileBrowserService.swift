import AnixCore
import Foundation

/// A read-only guest file browser backed by the `anix-ios` files bridge.
///
/// List and search operations read the guest filesystem rooted at `rootURL`.
/// Guest paths are absolute paths inside the guest, where the guest home is
/// `/`. Mutations (rename, move, copy, delete) and sharing are unavailable in
/// this read-only bridge. iCloud Drive, Remote Hosts, and App Container
/// locations stay deferred until their bridges ship.
public struct SystemFileBrowserService: FileBrowserServicing {
    private static let readOnlyMessage =
        "Editing guest files is unavailable in the read-only guest files bridge."
    private static let sharingMessage =
        "Sharing guest files is unavailable until export is implemented."
    private static let imageExtensions: Set<String> = [
        "png", "jpg", "jpeg", "gif", "heic", "webp", "bmp", "tif", "tiff", "svg",
    ]
    private static let archiveExtensions: Set<String> = [
        "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar", "iso", "dmg", "deb",
        "rpm",
    ]
    private static let documentExtensions: Set<String> = [
        "txt", "md", "markdown", "pdf", "nix", "json", "yaml", "yml", "toml",
        "xml", "csv", "html", "css", "js", "ts", "swift", "rs",
    ]

    private let rootURL: URL

    public init(rootURL: URL = AnixRuntimePaths.bootstrapCurrentRoot()) {
        self.rootURL = rootURL
    }

    public func rootPath(for location: FileBrowserLocation) async throws -> String {
        switch location {
        case .guestHome:
            return "/"
        case .iCloudDrive:
            throw AnixServiceError(
                "Open an iCloud Drive folder with the document picker first."
            )
        case .remoteHosts:
            throw AnixServiceError(
                "Connect a remote host to browse its files over SFTP."
            )
        case .appContainer:
            throw AnixServiceError(
                "App Container browsing is unavailable until the app container is mapped into the guest filesystem."
            )
        }
    }

    public func listDirectory(_ path: String) async throws -> [FileEntry] {
        try Self.validateAbsolute(path)
        let data = try await load {
            try await AnixGuestFiles.list(root: rootURL.path, path: path)
        }
        return try Self.entries(from: data)
    }

    public func search(_ query: String, in directory: String) async throws -> [FileEntry] {
        try Self.validateAbsolute(directory)
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return [] }
        let data = try await load {
            try await AnixGuestFiles.search(
                root: rootURL.path,
                directory: directory,
                query: trimmed
            )
        }
        return try Self.entries(from: data)
    }

    public func rename(_ path: String, to newName: String) async throws {
        throw AnixServiceError(Self.readOnlyMessage)
    }

    public func move(_ paths: [String], to directory: String) async throws {
        throw AnixServiceError(Self.readOnlyMessage)
    }

    public func copy(_ paths: [String], to directory: String) async throws {
        throw AnixServiceError(Self.readOnlyMessage)
    }

    public func delete(_ paths: [String]) async throws {
        throw AnixServiceError(Self.readOnlyMessage)
    }

    public func prepareShareItems(
        for paths: [String],
        in directory: URL
    ) async throws -> [URL] {
        throw AnixServiceError(Self.sharingMessage)
    }

    private func load(_ operation: () async throws -> Data) async throws -> Data {
        do {
            return try await operation()
        } catch let error as CancellationError {
            throw error
        } catch let error as AnixGuestFilesError {
            throw AnixServiceError(
                error.errorDescription
                    ?? "The guest filesystem could not be read."
            )
        }
    }

    private static func validateAbsolute(_ path: String) throws {
        guard path.hasPrefix("/") else {
            throw AnixServiceError("Guest paths must be absolute.")
        }
    }

    private static func entries(from data: Data) throws -> [FileEntry] {
        let records: [GuestFileRecord]
        do {
            records = try JSONDecoder().decode([GuestFileRecord].self, from: data)
        } catch {
            throw AnixServiceError("The guest filesystem could not be read.")
        }
        return records
            .map(makeEntry)
            .sorted { $0.path < $1.path }
    }

    private static func makeEntry(_ record: GuestFileRecord) -> FileEntry {
        let seconds = Double(record.modifiedSeconds)
            + Double(record.modifiedNanos) / 1_000_000_000
        return FileEntry(
            path: record.path,
            name: record.name,
            kind: kind(for: record),
            sizeBytes: record.isDirectory ? 0 : Int64(clamping: record.size),
            modifiedAt: Date(timeIntervalSince1970: seconds)
        )
    }

    private static func kind(for record: GuestFileRecord) -> FileKind {
        if record.isDirectory {
            return .directory
        }
        let pathExtension = (record.path as NSString).pathExtension.lowercased()
        if imageExtensions.contains(pathExtension) {
            return .image
        }
        if archiveExtensions.contains(pathExtension) {
            return .archive
        }
        if documentExtensions.contains(pathExtension) {
            return .document
        }
        return .other
    }

    private struct GuestFileRecord: Decodable, Sendable {
        let path: String
        let name: String
        let isDirectory: Bool
        let size: UInt64
        let modifiedSeconds: Int64
        let modifiedNanos: UInt32

        private enum CodingKeys: String, CodingKey {
            case path
            case name
            case isDirectory = "is_directory"
            case size
            case modifiedSeconds = "modified_seconds"
            case modifiedNanos = "modified_nanos"
        }
    }
}
