import Foundation
import Observation

// MARK: - Locations

/// The top-level locations shown in the Files sidebar.
///
/// iCloud Drive and Remote Hosts are placeholders until the document-picker
/// bookmarks and SFTP bridge ship; they still appear in the sidebar so the
/// browser layout stays final.
public enum FileBrowserLocation: String, CaseIterable, Identifiable, Hashable, Sendable {
    case guestHome = "guest-home"
    case iCloudDrive = "icloud-drive"
    case appContainer = "app-container"
    case remoteHosts = "remote-hosts"

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .guestHome: "Guest Home"
        case .iCloudDrive: "iCloud Drive"
        case .appContainer: "App Container"
        case .remoteHosts: "Remote Hosts"
        }
    }

    public var subtitle: String {
        switch self {
        case .guestHome: "Guest filesystem"
        case .iCloudDrive: "Not connected"
        case .appContainer: "App data"
        case .remoteHosts: "No hosts"
        }
    }

    public var systemImage: String {
        switch self {
        case .guestHome: "house"
        case .iCloudDrive: "icloud"
        case .appContainer: "shippingbox"
        case .remoteHosts: "network"
        }
    }

    /// Whether this location is a placeholder in the first slice.
    public var isPlaceholder: Bool {
        self == .iCloudDrive || self == .remoteHosts
    }
}

// MARK: - Entries

/// Coarse file kind used for icons and kind sorting.
public enum FileKind: String, CaseIterable, Codable, Hashable, Sendable {
    case directory
    case document
    case image
    case archive
    case other

    public var displayName: String {
        switch self {
        case .directory: "Folder"
        case .document: "Document"
        case .image: "Image"
        case .archive: "Archive"
        case .other: "File"
        }
    }

    public var systemImage: String {
        switch self {
        case .directory: "folder.fill"
        case .document: "doc.text.fill"
        case .image: "photo.fill"
        case .archive: "archivebox.fill"
        case .other: "doc.fill"
        }
    }

    var sortRank: Int {
        switch self {
        case .directory: 0
        case .document: 1
        case .image: 2
        case .archive: 3
        case .other: 4
        }
    }
}

/// One file or folder returned by a file browser service.
public struct FileEntry: Identifiable, Hashable, Sendable {
    public let path: String
    public var name: String
    public var kind: FileKind
    public var sizeBytes: Int64
    public var modifiedAt: Date

    public var id: String { path }
    public var isDirectory: Bool { kind == .directory }

    public init(
        path: String,
        name: String,
        kind: FileKind,
        sizeBytes: Int64 = 0,
        modifiedAt: Date
    ) {
        self.path = path
        self.name = name
        self.kind = kind
        self.sizeBytes = sizeBytes
        self.modifiedAt = modifiedAt
    }
}

/// One tappable segment in the breadcrumb path.
public struct FileBrowserBreadcrumb: Identifiable, Hashable, Sendable {
    public let title: String
    public let path: String

    public var id: String { path }

    public init(title: String, path: String) {
        self.title = title
        self.path = path
    }
}

// MARK: - Path helpers

/// POSIX-style path helpers shared by the model, fixtures, and destination
/// picker.
public enum FileBrowserPath {
    public static func join(_ directory: String, _ name: String) -> String {
        if directory.hasSuffix("/") {
            return directory + name
        }
        return directory + "/" + name
    }

    public static func parent(of path: String) -> String? {
        guard path != "/" else { return nil }
        var trimmed = path
        while trimmed.count > 1 && trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        guard let index = trimmed.lastIndex(of: "/") else { return nil }
        if index == trimmed.startIndex { return "/" }
        return String(trimmed[..<index])
    }

    public static func name(of path: String) -> String {
        if path == "/" { return "/" }
        var trimmed = path
        while trimmed.count > 1 && trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        guard let index = trimmed.lastIndex(of: "/") else { return trimmed }
        let name = trimmed[trimmed.index(after: index)...]
        return name.isEmpty ? "/" : String(name)
    }
}

// MARK: - Sorting and display

/// The fields the Files browser can sort by.
public enum FileSortField: String, CaseIterable, Identifiable, Hashable, Sendable {
    case name
    case date
    case size
    case kind

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .name: "Name"
        case .date: "Date"
        case .size: "Size"
        case .kind: "Kind"
        }
    }
}

/// Grid or list presentation.
public enum FileBrowserDisplayMode: String, CaseIterable, Identifiable, Hashable, Sendable {
    case grid
    case list

    public var id: String { rawValue }
}

// MARK: - Sharing

/// Temporary files prepared for the system share sheet.
public struct FileSharePayload: Identifiable, Sendable {
    public let id: UUID
    public let urls: [URL]
    public let directory: URL

    public init(id: UUID = UUID(), urls: [URL], directory: URL) {
        self.id = id
        self.urls = urls
        self.directory = directory
    }

    /// Removes the temporary share folder. Safe to call more than once.
    public func cleanup() {
        try? FileManager.default.removeItem(at: directory)
    }
}

// MARK: - Model

/// Observable state for the unified native file browser.
///
/// All filesystem work goes through an injected `FileBrowserServicing`
/// implementation so tests and debug runs can use deterministic fixtures. The
/// model owns navigation, breadcrumbs, sorting, search, multi-selection, and
/// mutation error reporting; views stay thin.
@MainActor
@Observable
public final class FilesBrowserModel {
    public let locations: [FileBrowserLocation] = FileBrowserLocation.allCases

    public private(set) var activeLocation: FileBrowserLocation
    public private(set) var rootPath: String = ""
    public private(set) var currentPath: String = ""
    public private(set) var entries: [FileEntry] = []
    public private(set) var loadState: LoadState = .idle
    public private(set) var errorMessage: String?
    public private(set) var selection: Set<FileEntry.ID> = []
    public private(set) var isSelecting = false
    public private(set) var searchResults: [FileEntry] = []
    public private(set) var isSearching = false
    public private(set) var isPreparingShare = false
    public private(set) var shareErrorMessage: String?

    public var searchQuery: String = ""
    public var sortField: FileSortField = .name
    public var sortAscending = true
    public var displayMode: FileBrowserDisplayMode = .grid

    private let service: any FileBrowserServicing
    private var history: [Position] = []
    private var searchToken = 0

    private struct Position: Equatable, Sendable {
        var location: FileBrowserLocation
        var rootPath: String
        var path: String
    }

    public init(
        service: any FileBrowserServicing,
        initialLocation: FileBrowserLocation = .guestHome
    ) {
        self.service = service
        self.activeLocation = initialLocation
    }

    // MARK: Derived state

    public var isSearchActive: Bool {
        !searchQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// The entries to render: search matches while a query is active, otherwise
    /// the current folder, always sorted with folders first.
    public var displayedEntries: [FileEntry] {
        let base = isSearchActive ? searchResults : entries
        return sortedEntries(base)
    }

    public var breadcrumbs: [FileBrowserBreadcrumb] {
        guard !rootPath.isEmpty, !currentPath.isEmpty else { return [] }
        var result = [FileBrowserBreadcrumb(title: activeLocation.title, path: rootPath)]
        var path = rootPath
        for component in relativeComponents(path: currentPath, under: rootPath) {
            path = FileBrowserPath.join(path, component)
            result.append(FileBrowserBreadcrumb(title: component, path: path))
        }
        return result
    }

    public var canGoBack: Bool {
        !history.isEmpty
    }

    public var canGoUp: Bool {
        guard !currentPath.isEmpty, !rootPath.isEmpty, currentPath != rootPath else { return false }
        if rootPath == "/" { return true }
        let prefix = rootPath.hasSuffix("/") ? rootPath : rootPath + "/"
        return currentPath.hasPrefix(prefix)
    }

    public var selectedEntries: [FileEntry] {
        displayedEntries.filter { selection.contains($0.path) }
    }

    public var hasSelection: Bool {
        !selectedEntries.isEmpty
    }

    // MARK: Lifecycle

    /// Loads the initial location once when the browser appears.
    public func start() async {
        guard loadState == .idle else { return }
        await openLocation(activeLocation)
    }

    public func reload() async {
        guard let position = currentPosition else {
            await openLocation(activeLocation)
            return
        }
        errorMessage = nil
        loadState = .loading
        do {
            entries = try await service.listDirectory(position.path)
            loadState = .loaded
            let visible = Set(entries.map(\.path))
            selection.formIntersection(visible)
            if isSearchActive {
                await performSearch()
            }
        } catch {
            entries = []
            loadState = .failed(error.localizedDescription)
            errorMessage = error.localizedDescription
        }
    }

    public func dismissError() {
        errorMessage = nil
    }

    // MARK: Navigation

    public func openLocation(_ location: FileBrowserLocation) async {
        let previous = currentPosition
        errorMessage = nil
        loadState = .loading
        do {
            let root = try await service.rootPath(for: location)
            let children = try await service.listDirectory(root)
            if let previous, previous.location != location || previous.path != root {
                history.append(previous)
            }
            activeLocation = location
            rootPath = root
            currentPath = root
            entries = children
            loadState = .loaded
            selection.removeAll()
            isSelecting = false
            clearSearchState()
        } catch {
            if let previous {
                history.append(previous)
            }
            activeLocation = location
            rootPath = ""
            currentPath = ""
            entries = []
            selection.removeAll()
            isSelecting = false
            clearSearchState()
            loadState = .failed(error.localizedDescription)
            errorMessage = error.localizedDescription
        }
    }

    public func openDirectory(_ path: String) async {
        guard !path.isEmpty, path != currentPath, let previous = currentPosition else { return }
        errorMessage = nil
        loadState = .loading
        do {
            let children = try await service.listDirectory(path)
            history.append(previous)
            currentPath = path
            entries = children
            loadState = .loaded
            selection.removeAll()
            isSelecting = false
            clearSearchState()
        } catch {
            loadState = .loaded
            errorMessage = error.localizedDescription
        }
    }

    /// Opens a directory entry; files are selected by the view instead.
    public func open(_ entry: FileEntry) async {
        guard entry.isDirectory else { return }
        await openDirectory(entry.path)
    }

    public func goBack() async {
        guard let previous = history.popLast() else { return }
        errorMessage = nil
        loadState = .loading
        do {
            let children = try await service.listDirectory(previous.path)
            activeLocation = previous.location
            rootPath = previous.rootPath
            currentPath = previous.path
            entries = children
            loadState = .loaded
            selection.removeAll()
            isSelecting = false
            clearSearchState()
        } catch {
            activeLocation = previous.location
            rootPath = previous.rootPath
            currentPath = previous.path
            entries = []
            selection.removeAll()
            isSelecting = false
            clearSearchState()
            loadState = .failed(error.localizedDescription)
            errorMessage = error.localizedDescription
        }
    }

    public func goUp() async {
        guard canGoUp, let parent = FileBrowserPath.parent(of: currentPath) else { return }
        if rootPath != "/" {
            let prefix = rootPath.hasSuffix("/") ? rootPath : rootPath + "/"
            guard parent == rootPath || parent.hasPrefix(prefix) else { return }
        }
        await openDirectory(parent)
    }

    // MARK: Search

    public func search(_ query: String) async {
        searchQuery = query
        await performSearch()
    }

    public func performSearch() async {
        let trimmed = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !currentPath.isEmpty else {
            searchToken += 1
            searchResults = []
            isSearching = false
            return
        }
        searchToken += 1
        let token = searchToken
        let directory = currentPath
        isSearching = true
        searchResults = []
        errorMessage = nil
        do {
            let results = try await service.search(trimmed, in: directory)
            guard token == searchToken else { return }
            searchResults = results
            isSearching = false
        } catch {
            guard token == searchToken else { return }
            searchResults = []
            isSearching = false
            errorMessage = error.localizedDescription
        }
    }

    public func clearSearch() {
        clearSearchState()
    }

    private func clearSearchState() {
        searchToken += 1
        searchQuery = ""
        searchResults = []
        isSearching = false
    }

    // MARK: Selection

    public func isSelected(_ entry: FileEntry) -> Bool {
        selection.contains(entry.path)
    }

    public func select(_ entry: FileEntry) {
        selection.insert(entry.path)
    }

    public func deselect(_ entry: FileEntry) {
        selection.remove(entry.path)
    }

    public func toggleSelection(_ entry: FileEntry) {
        if selection.contains(entry.path) {
            selection.remove(entry.path)
        } else {
            selection.insert(entry.path)
        }
    }

    public func clearSelection() {
        selection.removeAll()
    }

    public func selectAll() {
        selection = Set(displayedEntries.map(\.path))
    }

    public func beginSelecting() {
        isSelecting = true
    }

    public func endSelecting() {
        isSelecting = false
        selection.removeAll()
    }

    // MARK: Mutation

    @discardableResult
    public func rename(_ path: String, to newName: String) async -> Bool {
        let trimmed = newName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            errorMessage = "Enter a name."
            return false
        }
        guard !trimmed.contains("/") else {
            errorMessage = "A name cannot contain “/”."
            return false
        }
        guard let entry = knownEntry(path: path) else {
            errorMessage = "The item is no longer in this folder."
            return false
        }
        if entry.name == trimmed {
            errorMessage = nil
            return true
        }
        errorMessage = nil
        do {
            try await service.rename(path, to: trimmed)
            await refreshAfterMutation()
            return true
        } catch {
            errorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func renameSelected(to newName: String) async -> Bool {
        let selected = selectedEntries
        guard selected.count == 1, let entry = selected.first else {
            errorMessage = selected.isEmpty
                ? "Select an item to rename."
                : "Select one item to rename."
            return false
        }
        return await rename(entry.path, to: newName)
    }

    @discardableResult
    public func move(_ paths: [String], to directory: String) async -> Bool {
        let items = uniquePaths(paths)
        guard !items.isEmpty else {
            errorMessage = "Select at least one item."
            return false
        }
        guard !directory.isEmpty else {
            errorMessage = "Choose a destination folder."
            return false
        }
        errorMessage = nil
        do {
            try await service.move(items, to: directory)
            await refreshAfterMutation()
            return true
        } catch {
            errorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func moveSelection(to directory: String) async -> Bool {
        await move(selectedEntries.map(\.path), to: directory)
    }

    @discardableResult
    public func copy(_ paths: [String], to directory: String) async -> Bool {
        let items = uniquePaths(paths)
        guard !items.isEmpty else {
            errorMessage = "Select at least one item."
            return false
        }
        guard !directory.isEmpty else {
            errorMessage = "Choose a destination folder."
            return false
        }
        errorMessage = nil
        do {
            try await service.copy(items, to: directory)
            await refreshAfterMutation()
            return true
        } catch {
            errorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func copySelection(to directory: String) async -> Bool {
        await copy(selectedEntries.map(\.path), to: directory)
    }

    @discardableResult
    public func delete(_ paths: [String]) async -> Bool {
        let items = uniquePaths(paths)
        guard !items.isEmpty else {
            errorMessage = "Select at least one item."
            return false
        }
        errorMessage = nil
        do {
            try await service.delete(items)
            await refreshAfterMutation()
            return true
        } catch {
            errorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func deleteSelection() async -> Bool {
        await delete(selectedEntries.map(\.path))
    }

    // MARK: Sharing

    public func dismissShareError() {
        shareErrorMessage = nil
    }

    /// Copies the selected items into a temporary directory for sharing.
    public func prepareShare(paths: [String]) async -> FileSharePayload? {
        let items = uniquePaths(paths)
        guard !items.isEmpty else {
            shareErrorMessage = "Select at least one item."
            return nil
        }
        guard !isPreparingShare else { return nil }
        isPreparingShare = true
        shareErrorMessage = nil
        defer { isPreparingShare = false }

        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("anix-share-\(UUID().uuidString)", isDirectory: true)
        do {
            try FileManager.default.createDirectory(
                at: directory,
                withIntermediateDirectories: true
            )
            let urls = try await service.prepareShareItems(for: items, in: directory)
            guard !urls.isEmpty else {
                throw AnixServiceError("The file browser prepared no share items.")
            }
            return FileSharePayload(id: UUID(), urls: urls, directory: directory)
        } catch {
            try? FileManager.default.removeItem(at: directory)
            shareErrorMessage = error.localizedDescription
            return nil
        }
    }

    /// Lists the folders inside a path for the move/copy destination picker.
    public func directories(in path: String) async throws -> [FileEntry] {
        try await service.listDirectory(path)
            .filter(\.isDirectory)
            .sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    private func refreshAfterMutation() async {
        guard !currentPath.isEmpty else { return }
        do {
            entries = try await service.listDirectory(currentPath)
            loadState = .loaded
        } catch {
            errorMessage = error.localizedDescription
        }
        selection.removeAll()
        isSelecting = false
        if isSearchActive {
            await performSearch()
        } else {
            searchResults = []
        }
    }

    private func knownEntry(path: String) -> FileEntry? {
        if let entry = entries.first(where: { $0.path == path }) {
            return entry
        }
        return searchResults.first(where: { $0.path == path })
    }

    private func uniquePaths(_ paths: [String]) -> [String] {
        var seen = Set<String>()
        return paths.filter { !$0.isEmpty && seen.insert($0).inserted }
    }

    // MARK: Helpers

    private var currentPosition: Position? {
        guard !rootPath.isEmpty, !currentPath.isEmpty else { return nil }
        return Position(location: activeLocation, rootPath: rootPath, path: currentPath)
    }

    private func relativeComponents(path: String, under root: String) -> [String] {
        if path == root { return [] }
        let prefix = root.hasSuffix("/") ? root : root + "/"
        guard path.hasPrefix(prefix) else { return [] }
        return path.dropFirst(prefix.count).split(separator: "/").map(String.init)
    }

    private func sortedEntries(_ entries: [FileEntry]) -> [FileEntry] {
        entries.sorted { lhs, rhs in
            if lhs.isDirectory != rhs.isDirectory {
                return lhs.isDirectory
            }
            let comparison = compare(lhs, rhs)
            if comparison != .orderedSame {
                return sortAscending
                    ? comparison == .orderedAscending
                    : comparison == .orderedDescending
            }
            let nameComparison = lhs.name.localizedCaseInsensitiveCompare(rhs.name)
            if nameComparison != .orderedSame {
                return sortAscending
                    ? nameComparison == .orderedAscending
                    : nameComparison == .orderedDescending
            }
            return sortAscending ? lhs.path < rhs.path : lhs.path > rhs.path
        }
    }

    private func compare(_ lhs: FileEntry, _ rhs: FileEntry) -> ComparisonResult {
        switch sortField {
        case .name:
            return lhs.name.localizedCaseInsensitiveCompare(rhs.name)
        case .date:
            if lhs.modifiedAt == rhs.modifiedAt { return .orderedSame }
            return lhs.modifiedAt < rhs.modifiedAt ? .orderedAscending : .orderedDescending
        case .size:
            if lhs.sizeBytes == rhs.sizeBytes { return .orderedSame }
            return lhs.sizeBytes < rhs.sizeBytes ? .orderedAscending : .orderedDescending
        case .kind:
            if lhs.kind.sortRank == rhs.kind.sortRank { return .orderedSame }
            return lhs.kind.sortRank < rhs.kind.sortRank ? .orderedAscending : .orderedDescending
        }
    }
}
