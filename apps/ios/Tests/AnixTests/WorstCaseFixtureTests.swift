#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Worst-case fixtures")
struct WorstCaseFixtureTests {
    @Test func launchOptionsParseWorstCase() {
        let options = LaunchOptions(arguments: ["anix", "-anixWorstCase"])
        #expect(options.worstCase)
        #expect(options.useFixtures)

        let defaultOptions = LaunchOptions(arguments: ["anix"])
        #expect(!defaultOptions.worstCase)
        #expect(!defaultOptions.useFixtures)
    }

    @Test func defaultFixturesRemainUnchanged() async throws {
        let fixtures = FixtureContainer(arguments: [
            "-anixFixture",
            "-anixSkipBootstrap",
            "-anixFixtureInventory",
        ])
        let model = fixtures.makeModel()
        await model.handleAppear()

        #expect(!fixtures.options.worstCase)
        #expect(model.hosts.count == 3)
        #expect(model.activeRepository?.displayName == "Fixture Config")
        #expect(model.activeRepository?.location == "fixture://config")
        #expect(model.workspaces.map(\.name) == ["Main"])
        #expect(model.workspaces.count == 1)
        #expect(model.workspaces.first?.windows.count == 1)

        let mounts = try await fixtures.driveBookmarks.mounts()
        #expect(mounts.count == 2)

        let clipboardText = fixtures.clipboard.clipboardText()
        #expect(clipboardText == "anix fixture clipboard")

        let nowPlaying = try #require(model.nowPlaying)
        #expect(nowPlaying.title == "Northwind Systems Theme")
        #expect(nowPlaying.artist == "Aleksandra Wiśniewska-Kowalczyk")
        #expect(nowPlaying.album == "Guest Sessions")
        #expect(nowPlaying.duration == 245)
        #expect(nowPlaying.elapsedTime == 73)
        #expect(nowPlaying.playbackState == .playing)
        #expect(fixtures.mediaSession.currentNowPlaying() == nowPlaying)

        let documents = try await fixtures.fileBrowser.listDirectory("/home/guest/Documents")
        #expect(
            !documents.contains {
                $0.name == "2026-Q4-northwind-industries-holdings-acquisition-agreement-final-v12-signed.pdf"
            }
        )
        #expect(!documents.contains { $0.name == "研究と開発" })
    }

    @Test func worstCaseFixturesStressLayout() async throws {
        let fixtures = FixtureContainer(arguments: [
            "-anixFixture",
            "-anixSkipBootstrap",
            "-anixFixtureInventory",
            "-anixWorstCase",
        ])
        let model = fixtures.makeModel()
        await model.handleAppear()

        #expect(fixtures.options.worstCase)
        #expect(model.hosts.count >= 6)
        #expect(model.hosts.allSatisfy { HostName.isValid($0.name) })
        #expect(model.hosts.contains { $0.name.count == HostName.maximumLength })
        #expect(model.hosts.contains { $0.name == "aphone" })
        #expect(model.hosts.contains { $0.name == "awsl" })
        #expect(model.hosts.contains { $0.name == "amac" })
        let statuses = Set(model.hosts.map(\.status))
        #expect(statuses == Set<HostStatus>([.online, .offline, .unknown]))

        let repository = try #require(model.activeRepository)
        #expect(repository.displayName.count > 40)
        #expect(repository.displayName.contains("Northwind"))
        #expect(repository.location.count > 40)
        #expect(repository.location.contains("anix-configurations"))

        #expect(model.workspaces.count == 4)
        let windowCountsByName = Dictionary(
            uniqueKeysWithValues: model.workspaces.map { ($0.name, $0.windows.count) }
        )
        #expect(windowCountsByName["Aleksandra’s Workspace — 研究と開発 🚀"] == 1)
        #expect(windowCountsByName["A"] == 1)
        #expect(
            windowCountsByName["northwind-industries-holdings-platform-migration-2026-q4"]
                == 1_284
        )
        #expect(windowCountsByName["مساحة العمل الرئيسية"] == 0)
        #expect(model.activeWorkspace?.name == "Aleksandra’s Workspace — 研究と開発 🚀")
        #expect(model.activeWorkspace?.windows.count == 1)
        let windowCounts = model.workspaces.map(\.windows.count)
        #expect(windowCounts.contains(0))
        #expect(windowCounts.contains(1))
        #expect(windowCounts.contains(1_284))

        let mounts = try await fixtures.driveBookmarks.mounts()
        #expect(mounts.contains { $0.displayName == "Drive Documents" })
        #expect(mounts.contains { $0.displayName == "Shared Review" })
        #expect(
            mounts.contains {
                $0.displayName.count == DriveBookmarkValidator.maxNameLength && $0.isStale
            }
        )
        #expect(mounts.allSatisfy { $0.displayName.count <= DriveBookmarkValidator.maxNameLength })

        let clipboardText = fixtures.clipboard.clipboardText()
        #expect((clipboardText?.count ?? 0) > 100)
        #expect(clipboardText?.contains("研究と開発") == true)

        let nowPlaying = try #require(model.nowPlaying)
        #expect(nowPlaying.title.count == MediaSessionPolicy.maxTitleLength)
        #expect(nowPlaying.artist.count == MediaSessionPolicy.maxArtistLength)
        #expect(nowPlaying.album?.count == MediaSessionPolicy.maxAlbumLength)
        #expect(nowPlaying.id.count == MediaSessionPolicy.maxIDLength)
        #expect(nowPlaying.duration == 2 * 3600 + 45)
        #expect(nowPlaying.elapsedTime == 95)
        #expect(nowPlaying.playbackState == .paused)
        #expect(fixtures.mediaSession.currentNowPlaying() == nowPlaying)

        let documents = try await fixtures.fileBrowser.listDirectory("/home/guest/Documents")
        let documentNames = Set(documents.map(\.name))
        #expect(
            documentNames.contains(
                "2026-Q4-northwind-industries-holdings-acquisition-agreement-final-v12-signed.pdf"
            )
        )
        #expect(documentNames.contains("研究と開発"))
        #expect(documentNames.contains("🚀 launch checklist ✅.md"))
        #expect(documentNames.contains("a.txt"))
        #expect(documentNames.contains("production-workstation-configuration-and-policy-review"))

        let researchEntries = try await fixtures.fileBrowser.listDirectory(
            "/home/guest/Documents/研究と開発"
        )
        #expect(researchEntries.map(\.name) == ["設計書.md"])
    }
}
#endif
