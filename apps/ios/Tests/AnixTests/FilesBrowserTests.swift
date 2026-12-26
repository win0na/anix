#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Files browser")
struct FilesBrowserTests {
    private func makeModel(
        location: FileBrowserLocation = .guestHome
    ) async -> FilesBrowserModel {
        let model = FilesBrowserModel(
            service: FixtureFileBrowserService(),
            initialLocation: location
        )
        await model.start()
        return model
    }

    // MARK: Navigation

    @Test func startsOnGuestHomeWithLocationsAndBreadcrumbs() async {
        let model = await makeModel()

        #expect(model.activeLocation == .guestHome)
        #expect(model.rootPath == "/home/guest")
        #expect(model.currentPath == "/home/guest")
        #expect(model.loadState == .loaded)
        #expect(model.breadcrumbs.map(\.title) == ["Guest Home"])
        #expect(model.displayedEntries.map(\.name) == [
            "Documents",
            "Downloads",
            "Empty",
            "Pictures",
            "archive.tar.gz",
            "config.nix",
            "README.md",
            "snapshot.png",
        ])
        #expect(model.locations.map(\.title) == [
            "Guest Home",
            "iCloud Drive",
            "App Container",
            "Remote Hosts",
        ])
        #expect(model.locations.filter(\.isPlaceholder).map(\.title) == [
            "iCloud Drive",
            "Remote Hosts",
        ])
    }

    @Test func navigationBuildsBreadcrumbsAndSupportsBackAndUp() async throws {
        let model = await makeModel()
        #expect(model.breadcrumbs.map(\.title) == ["Guest Home"])

        let documents = try #require(model.displayedEntries.first { $0.name == "Documents" })
        await model.open(documents)
        #expect(model.currentPath == "/home/guest/Documents")
        #expect(model.breadcrumbs.map(\.title) == ["Guest Home", "Documents"])
        #expect(model.breadcrumbs.map(\.path) == ["/home/guest", "/home/guest/Documents"])
        #expect(model.displayedEntries.map(\.name) == ["Projects", "journal.md", "notes.txt"])

        let projects = try #require(model.displayedEntries.first { $0.name == "Projects" })
        await model.openDirectory(projects.path)
        #expect(model.currentPath == "/home/guest/Documents/Projects")
        #expect(model.breadcrumbs.map(\.title) == ["Guest Home", "Documents", "Projects"])
        #expect(model.canGoUp)

        await model.goBack()
        #expect(model.currentPath == "/home/guest/Documents")
        await model.goBack()
        #expect(model.currentPath == "/home/guest")
        #expect(!model.canGoBack)
        #expect(!model.canGoUp)

        await model.goUp()
        #expect(model.currentPath == "/home/guest")
    }

    @Test func goingUpStopsAtTheLocationRootAndBreadcrumbsNavigate() async {
        let model = await makeModel()
        await model.openDirectory("/home/guest/Documents")
        await model.openDirectory("/home/guest/Documents/Projects")

        await model.goUp()
        #expect(model.currentPath == "/home/guest/Documents")
        await model.goUp()
        #expect(model.currentPath == "/home/guest")
        await model.goUp()
        #expect(model.currentPath == "/home/guest")

        await model.openDirectory("/home/guest/Documents/Projects")
        await model.openDirectory(model.breadcrumbs[1].path)
        #expect(model.currentPath == "/home/guest/Documents")
    }

    @Test func switchingLocationsLoadsRootsAndBackRestoresPreviousLocation() async {
        let model = await makeModel()
        await model.openLocation(.appContainer)

        #expect(model.activeLocation == .appContainer)
        #expect(model.rootPath == "/app/container")
        #expect(model.currentPath == "/app/container")
        #expect(model.breadcrumbs.map(\.title) == ["App Container"])
        #expect(model.displayedEntries.map(\.name) == ["cache", "config", "logs"])
        #expect(model.canGoBack)

        await model.goBack()
        #expect(model.activeLocation == .guestHome)
        #expect(model.currentPath == "/home/guest")
        #expect(model.loadState == .loaded)
    }

    @Test func anEmptyFolderHasNoEntries() async {
        let model = await makeModel()
        await model.openDirectory("/home/guest/Empty")

        #expect(model.loadState == .loaded)
        #expect(model.displayedEntries.isEmpty)
        #expect(model.errorMessage == nil)
        #expect(model.breadcrumbs.map(\.title) == ["Guest Home", "Empty"])
    }

    // MARK: Sorting and search

    @Test func sortingOrdersFoldersFirstAndHonorsDirection() async {
        let model = await makeModel()

        model.sortField = .size
        #expect(model.displayedEntries.map(\.name) == [
            "Documents",
            "Downloads",
            "Empty",
            "Pictures",
            "README.md",
            "config.nix",
            "snapshot.png",
            "archive.tar.gz",
        ])

        model.sortField = .date
        #expect(model.displayedEntries.map(\.name) == [
            "Empty",
            "Pictures",
            "Downloads",
            "Documents",
            "snapshot.png",
            "archive.tar.gz",
            "README.md",
            "config.nix",
        ])

        model.sortAscending = false
        #expect(model.displayedEntries.map(\.name) == [
            "Documents",
            "Downloads",
            "Pictures",
            "Empty",
            "config.nix",
            "README.md",
            "archive.tar.gz",
            "snapshot.png",
        ])

        model.sortAscending = true
        model.sortField = .kind
        #expect(model.displayedEntries.map(\.name) == [
            "Documents",
            "Downloads",
            "Empty",
            "Pictures",
            "config.nix",
            "README.md",
            "snapshot.png",
            "archive.tar.gz",
        ])
    }

    @Test func searchFindsNestedEntriesAndCanBeCleared() async {
        let model = await makeModel()
        await model.search("nix")

        #expect(model.isSearchActive)
        #expect(!model.isSearching)
        #expect(model.displayedEntries.map(\.name) == [
            "anix-config",
            "anix.iso",
            "config.nix",
            "flake.nix",
        ])
        #expect(model.displayedEntries.map(\.path) == [
            "/home/guest/Documents/Projects/anix-config",
            "/home/guest/Downloads/anix.iso",
            "/home/guest/config.nix",
            "/home/guest/Documents/Projects/anix-config/flake.nix",
        ])

        await model.search("notes")
        #expect(model.displayedEntries.map(\.path) == ["/home/guest/Documents/notes.txt"])

        await model.search("missing-term")
        #expect(model.displayedEntries.isEmpty)
        #expect(model.isSearchActive)

        model.clearSearch()
        #expect(!model.isSearchActive)
        #expect(model.displayedEntries.count == 8)
    }

    @Test func navigatingDuringSearchClearsTheQuery() async {
        let model = await makeModel()
        await model.search("notes")
        #expect(model.isSearchActive)

        await model.openDirectory("/home/guest/Documents")

        #expect(!model.isSearchActive)
        #expect(model.searchQuery.isEmpty)
        #expect(model.displayedEntries.map(\.name) == ["Projects", "journal.md", "notes.txt"])
    }

    // MARK: Selection

    @Test func selectionSupportsMultiSelectAndSelectAll() async throws {
        let model = await makeModel()
        let readme = try #require(model.displayedEntries.first { $0.name == "README.md" })
        let config = try #require(model.displayedEntries.first { $0.name == "config.nix" })

        model.beginSelecting()
        #expect(model.isSelecting)
        model.toggleSelection(readme)
        model.select(config)
        #expect(model.selection == Set([readme.path, config.path]))
        #expect(model.selectedEntries.map(\.name) == ["config.nix", "README.md"])
        #expect(model.hasSelection)

        model.selectAll()
        #expect(model.selection.count == 8)

        model.endSelecting()
        #expect(!model.isSelecting)
        #expect(model.selection.isEmpty)
        #expect(!model.hasSelection)
    }

    // MARK: Rename

    @Test func renameUpdatesEntriesAndValidatesNames() async throws {
        let model = await makeModel()
        let readme = try #require(model.displayedEntries.first { $0.name == "README.md" })

        let renamed = await model.rename(readme.path, to: "  Guide.md  ")
        #expect(renamed)
        #expect(model.errorMessage == nil)
        #expect(model.displayedEntries.contains { $0.name == "Guide.md" })
        #expect(!model.displayedEntries.contains { $0.name == "README.md" })

        let empty = await model.rename("/home/guest/Guide.md", to: "   ")
        #expect(!empty)
        #expect(model.errorMessage == "Enter a name.")

        let duplicate = await model.rename("/home/guest/Guide.md", to: "config.nix")
        #expect(!duplicate)
        #expect(model.errorMessage != nil)
        #expect(model.displayedEntries.contains { $0.name == "Guide.md" })

        let noSelection = await model.renameSelected(to: "Other.md")
        #expect(!noSelection)
        #expect(model.errorMessage == "Select an item to rename.")
    }

    @Test func renamingAFolderKeepsItsChildrenReachable() async throws {
        let model = await makeModel()
        let documents = try #require(model.displayedEntries.first { $0.name == "Documents" })

        let renamed = await model.rename(documents.path, to: "Docs")
        #expect(renamed)
        #expect(model.displayedEntries.contains { $0.path == "/home/guest/Docs" })

        await model.openDirectory("/home/guest/Docs/Projects")
        #expect(model.loadState == .loaded)
        #expect(model.currentPath == "/home/guest/Docs/Projects")
        #expect(model.displayedEntries.map(\.name) == ["anix-config", "demo.sh"])
    }

    // MARK: Move and copy

    @Test func moveAndCopyUpdateTheDestination() async throws {
        let model = await makeModel()
        let readme = try #require(model.displayedEntries.first { $0.name == "README.md" })

        model.beginSelecting()
        model.toggleSelection(readme)
        let moved = await model.moveSelection(to: "/home/guest/Documents")
        #expect(moved)
        #expect(model.errorMessage == nil)
        #expect(!model.displayedEntries.contains { $0.name == "README.md" })
        #expect(model.selection.isEmpty)
        #expect(!model.isSelecting)

        await model.openDirectory("/home/guest/Documents")
        #expect(model.displayedEntries.map(\.name) == [
            "Projects",
            "journal.md",
            "notes.txt",
            "README.md",
        ])

        await model.goBack()
        let config = try #require(model.displayedEntries.first { $0.name == "config.nix" })
        let copied = await model.copy([config.path], to: "/home/guest/Documents")
        #expect(copied)
        #expect(model.errorMessage == nil)
        #expect(model.displayedEntries.contains { $0.name == "config.nix" })

        await model.openDirectory("/home/guest/Documents")
        #expect(model.displayedEntries.map(\.name) == [
            "Projects",
            "config.nix",
            "journal.md",
            "notes.txt",
            "README.md",
        ])
    }

    @Test func copyingAFolderCopiesItsContents() async throws {
        let model = await makeModel()
        let documents = try #require(model.displayedEntries.first { $0.name == "Documents" })

        let copied = await model.copy([documents.path], to: "/home/guest/Downloads")
        #expect(copied)
        #expect(model.errorMessage == nil)

        await model.openDirectory("/home/guest/Downloads/Documents/Projects/anix-config")
        #expect(model.loadState == .loaded)
        #expect(model.displayedEntries.map(\.name) == ["flake.nix", "README.md"])
    }

    @Test func moveAndCopyErrorsAreReported() async throws {
        let model = await makeModel()
        let config = try #require(model.displayedEntries.first { $0.name == "config.nix" })
        let documents = try #require(model.displayedEntries.first { $0.name == "Documents" })

        let missing = await model.move([config.path], to: "/home/guest/Missing")
        #expect(!missing)
        #expect(model.errorMessage != nil)
        #expect(model.displayedEntries.contains { $0.name == "config.nix" })

        let intoSelf = await model.move([documents.path], to: "/home/guest/Documents/Projects")
        #expect(!intoSelf)
        #expect(model.errorMessage != nil)

        let collision = await model.copy([config.path], to: "/home/guest")
        #expect(!collision)
        #expect(model.errorMessage != nil)

        let empty = await model.delete([])
        #expect(!empty)
        #expect(model.errorMessage == "Select at least one item.")
    }

    // MARK: Delete

    @Test func deleteRemovesMultiSelectionAndReportsErrors() async throws {
        let model = await makeModel()
        let snapshot = try #require(model.displayedEntries.first { $0.name == "snapshot.png" })
        let archive = try #require(model.displayedEntries.first { $0.name == "archive.tar.gz" })

        model.beginSelecting()
        model.toggleSelection(snapshot)
        model.toggleSelection(archive)
        let deleted = await model.deleteSelection()
        #expect(deleted)
        #expect(model.errorMessage == nil)
        #expect(!model.displayedEntries.contains { $0.name == "snapshot.png" })
        #expect(!model.displayedEntries.contains { $0.name == "archive.tar.gz" })
        #expect(model.displayedEntries.count == 6)
        #expect(model.selection.isEmpty)
        #expect(!model.isSelecting)

        let rootDelete = await model.delete(["/home/guest"])
        #expect(!rootDelete)
        #expect(model.errorMessage != nil)
        #expect(model.displayedEntries.contains { $0.name == "Documents" })
    }

    // MARK: Errors

    @Test func missingDirectoriesAndPlaceholderLocationsReportErrors() async throws {
        let model = await makeModel()

        await model.openDirectory("/home/guest/Missing")
        #expect(model.loadState == .loaded)
        #expect(model.errorMessage != nil)
        #expect(model.currentPath == "/home/guest")
        model.dismissError()
        #expect(model.errorMessage == nil)

        await model.openLocation(.iCloudDrive)
        #expect(model.activeLocation == .iCloudDrive)
        #expect(model.errorMessage != nil)
        #expect(model.breadcrumbs.isEmpty)
        #expect(model.canGoBack)
        if case .failed(let message) = model.loadState {
            #expect(!message.isEmpty)
        } else {
            Issue.record("Expected the placeholder location to fail to load")
        }

        await model.goBack()
        #expect(model.activeLocation == .guestHome)
        #expect(model.loadState == .loaded)
        #expect(model.currentPath == "/home/guest")

        await model.openLocation(.remoteHosts)
        #expect(model.activeLocation == .remoteHosts)
        #expect(model.errorMessage != nil)
    }
}
#endif
