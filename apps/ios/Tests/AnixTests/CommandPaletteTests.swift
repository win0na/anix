#if DEBUG
import Testing
@testable import AnixShell

@Suite("Command palette")
struct CommandPaletteTests {
    private let main = Workspace(name: "Main")
    private let work = Workspace(name: "Work")
    private let editor = AppDescriptor(id: "editor", name: "Editor", systemImage: "pencil", isPinned: true)
    private let browser = AppDescriptor(id: "browser", name: "Browser", systemImage: "safari")

    private var entries: [CommandPaletteEntry] {
        CommandPalette.entries(
            apps: [editor, browser],
            workspaces: [main, work],
            activeWorkspaceID: main.id
        )
    }

    @Test func includesFixedCommandsAndDynamicItems() {
        let entries = entries
        #expect(entries.contains { $0.action == .openFiles })
        #expect(entries.contains { $0.action == .openTerminal })
        #expect(entries.contains { $0.action == .openHostHub })
        #expect(entries.contains { $0.action == .openSecrets })
        #expect(entries.contains { $0.action == .switchWorkspace(work.id) })
        #expect(entries.contains { $0.action == .launchApp("editor") })
        #expect(entries.contains { $0.action == .togglePin("browser") })
    }

    @Test func marksTheActiveWorkspaceAndPinnedApps() throws {
        let workspaceEntry = try #require(entries.first { $0.action == .switchWorkspace(main.id) })
        #expect(workspaceEntry.subtitle == "Active workspace")

        let workEntry = try #require(entries.first { $0.action == .switchWorkspace(work.id) })
        #expect(workEntry.subtitle == "Workspace")

        let appEntry = try #require(entries.first { $0.action == .launchApp("editor") })
        #expect(appEntry.subtitle == "Pinned app")

        let unpinnedEntry = try #require(entries.first { $0.action == .launchApp("browser") })
        #expect(unpinnedEntry.subtitle == "App")
    }

    @Test func emptyQueryReturnsEveryEntryInOrder() {
        let entries = entries
        #expect(CommandPalette.filter("", entries: entries) == entries)
        #expect(CommandPalette.filter("  \n\t", entries: entries) == entries)
    }

    @Test func filtersByTitleSubtitleAndKeywordsCaseInsensitively() {
        let entries = entries
        #expect(CommandPalette.filter("TERM", entries: entries).map(\.action) == [.openTerminal])
        #expect(CommandPalette.filter("doctor", entries: entries).map(\.action) == [.openHostHub])
        #expect(CommandPalette.filter("desktop overview", entries: entries).map(\.action) == [.showLauncher])
        #expect(CommandPalette.filter("docked pin", entries: entries).isEmpty)
    }

    @Test func everyTokenMustMatchAndOrderIsStable() {
        let entries = entries
        let filtered = CommandPalette.filter("switch main", entries: entries)
        #expect(filtered.map(\.action) == [.switchWorkspace(main.id)])
        #expect(CommandPalette.filter("files terminal", entries: entries).isEmpty)
    }

    @Test func entryIdentifiersAreUnique() {
        let ids = entries.map(\.id)
        #expect(Set(ids).count == ids.count)
    }
}
#endif
