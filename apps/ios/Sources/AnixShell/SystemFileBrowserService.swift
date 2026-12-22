import AnixCore
import Foundation

/// A read-only guest file browser backed by the `anix-ios` files bridge.
///
/// List, search, and read operations read the guest filesystem rooted at
/// `rootURL`. Guest paths are absolute paths inside the guest, where the guest
/// home is `/`. Selected files and folders can be exported into a temporary
/// directory for sharing. Mutations (rename, move, copy, delete) stay
/// unavailable in this read-only bridge. iCloud Drive, Remote Hosts, and App
/// Container locations stay deferred until their bridges ship.
public struct SystemFileBrowserService: FileBrowserServicing {
    private static let readOnlyMessage =
        "Editing guest files is unavailable in the read-only guest files bridge."
    private static let maximumShareBytes = 64 * 1024 * 1024
    private static let maximumShareEntries = 16_384
    private static let maximumShareDepth = 8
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
        var seenPaths = Set<String>()
        let items = paths.filter { !$0.isEmpty && seenPaths.insert($0).inserted }
        guard !items.isEmpty else {
            throw AnixServiceError("Select at least one file or folder to share.")
        }

        var selections: [(path: String, name: String)] = []
        var seenNames = Set<String>()
        for path in items {
            try Self.validateAbsolute(path)
            let name = try Self.shareName(for: path)
            guard seenNames.insert(name.lowercased()).inserted else {
                throw AnixServiceError("Selected items have duplicate names.")
            }
            selections.append((path: path, name: name))
        }

        do {
            try FileManager.default.createDirectory(
                at: directory,
                withIntermediateDirectories: true
            )
        } catch {
            throw AnixServiceError("The share folder could not be created.")
        }

        let budget = ShareBudget(
            maximumBytes: Self.maximumShareBytes,
            maximumEntries: Self.maximumShareEntries
        )
        var urls: [URL] = []
        for selection in selections {
            let destination = directory.appendingPathComponent(selection.name)
            try await export(
                path: selection.path,
                to: destination,
                depth: 0,
                budget: budget
            )
            urls.append(destination)
        }
        return urls
    }

    private func export(
        path: String,
        to destination: URL,
        depth: Int,
        budget: ShareBudget
    ) async throws {
        do {
            let data = try await AnixGuestFiles.read(root: rootURL.path, path: path)
            try await budget.consumeEntry()
            try await budget.consumeFile(bytes: data.count)
            do {
                try data.write(to: destination, options: .atomic)
            } catch {
                throw AnixServiceError(
                    "Could not prepare \(destination.lastPathComponent) for sharing."
                )
            }
        } catch let error as AnixGuestFilesError where error == .isDirectory {
            try await exportDirectory(
                path: path,
                to: destination,
                depth: depth,
                budget: budget
            )
        } catch let error as CancellationError {
            throw error
        } catch let error as AnixGuestFilesError {
            throw AnixServiceError(
                error.errorDescription
                    ?? "The guest filesystem could not be read."
            )
        }
    }

    private func exportDirectory(
        path: String,
        to destination: URL,
        depth: Int,
        budget: ShareBudget
    ) async throws {
        let data = try await load {
            try await AnixGuestFiles.list(root: rootURL.path, path: path)
        }
        let records = try Self.records(from: data)
        if !records.isEmpty, depth >= Self.maximumShareDepth {
            throw AnixServiceError("The selection is too deep to share.")
        }
        try await budget.consumeEntry()
        do {
            try FileManager.default.createDirectory(
                at: destination,
                withIntermediateDirectories: true
            )
        } catch {
            throw AnixServiceError(
                "Could not prepare \(destination.lastPathComponent) for sharing."
            )
        }
        for record in records {
            let name = record.name
            guard Self.isSafeComponent(name) else {
                throw AnixServiceError(
                    "The selection contains a name that cannot be shared."
                )
            }
            try await export(
                path: Self.join(path, name),
                to: destination.appendingPathComponent(name),
                depth: depth + 1,
                budget: budget
            )
        }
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

    private static func shareName(for path: String) throws -> String {
        guard let last = path.split(separator: "/").last else {
            throw AnixServiceError(
                "Select a file or folder inside the guest home to share."
            )
        }
        let name = String(last)
        guard isSafeComponent(name) else {
            throw AnixServiceError(
                "Select a file or folder inside the guest home to share."
            )
        }
        return name
    }

    private static func isSafeComponent(_ name: String) -> Bool {
        guard !name.isEmpty, name != ".", name != ".." else { return false }
        return !name.contains("/") && !name.contains("\0")
    }

    private static func join(_ directory: String, _ name: String) -> String {
        directory.hasSuffix("/") ? directory + name : directory + "/" + name
    }

    private static func records(from data: Data) throws -> [GuestFileRecord] {
        do {
            return try JSONDecoder().decode([GuestFileRecord].self, from: data)
        } catch {
            throw AnixServiceError("The guest filesystem could not be read.")
        }
    }

    private static func entries(from data: Data) throws -> [FileEntry] {
        try records(from: data)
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

private actor ShareBudget {
    private let maximumBytes: Int
    private let maximumEntries: Int
    private var totalBytes = 0
    private var totalEntries = 0

    init(maximumBytes: Int, maximumEntries: Int) {
        self.maximumBytes = maximumBytes
        self.maximumEntries = maximumEntries
    }

    func consumeEntry() throws {
        guard totalEntries < maximumEntries else {
            throw AnixServiceError("The selection is too large to share.")
        }
        totalEntries += 1
    }

    func consumeFile(bytes: Int) throws {
        guard bytes >= 0, bytes <= maximumBytes,
              totalBytes <= maximumBytes - bytes else {
            throw AnixServiceError("The selection is too large to share.")
        }
        totalBytes += bytes
    }
}
