#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Drive bookmarks")
struct DriveBookmarkTests {
    private func mount(
        id: String,
        name: String,
        stale: Bool = false
    ) -> DriveBookmarkMount {
        DriveBookmarkMount(
            id: id,
            displayName: name,
            bookmarkData: Data("bookmark-\(id)".utf8),
            isStale: stale
        )
    }

    @Test func validatorTrimsNamesAndRejectsUnsafeValues() throws {
        let trimmed = try DriveBookmarkValidator.name("  Drive Docs \n")
        #expect(trimmed == "Drive Docs")
        let bookmark = try DriveBookmarkValidator.bookmarkData(Data([1, 2, 3]))
        #expect(bookmark == Data([1, 2, 3]))

        do {
            _ = try DriveBookmarkValidator.name("   ")
            Issue.record("an empty bookmark name should fail")
        } catch let error as DriveBookmarkError {
            #expect(error == .emptyName)
        }

        for invalid in ["a/b", "a\\b", ".", ".."] {
            do {
                _ = try DriveBookmarkValidator.name(invalid)
                Issue.record("\(invalid) should be rejected")
            } catch let error as DriveBookmarkError {
                #expect(error == .invalidName(invalid))
            } catch {
                Issue.record("unexpected error \(error)")
            }
        }

        do {
            _ = try DriveBookmarkValidator.name(
                String(repeating: "a", count: DriveBookmarkValidator.maxNameLength + 1)
            )
            Issue.record("a too-long bookmark name should fail")
        } catch let error as DriveBookmarkError {
            #expect(error == .nameTooLong(DriveBookmarkValidator.maxNameLength))
        }

        do {
            _ = try DriveBookmarkValidator.bookmarkData(Data())
            Issue.record("empty bookmark data should fail")
        } catch let error as DriveBookmarkError {
            #expect(error == .emptyBookmarkData)
        }

        do {
            _ = try DriveBookmarkValidator.bookmarkData(
                Data(repeating: 1, count: DriveBookmarkValidator.maxBookmarkBytes + 1)
            )
            Issue.record("oversized bookmark data should fail")
        } catch let error as DriveBookmarkError {
            #expect(error == .bookmarkTooLarge(DriveBookmarkValidator.maxBookmarkBytes))
        }
    }

    @Test func fixtureServiceAddsRefreshesAndRemovesMounts() async throws {
        let service = FixtureDriveBookmarkService(
            mounts: [mount(id: "shared", name: "Shared Review", stale: true)]
        )

        let added = try await service.add(
            displayName: "  Review  ",
            bookmarkData: Data([4, 5])
        )
        #expect(added.id == "drive-bookmark-1")
        #expect(added.displayName == "Review")
        #expect(!added.isStale)
        let mountsAfterAdd = try await service.mounts()
        #expect(mountsAfterAdd.count == 2)

        do {
            _ = try await service.add(
                displayName: "review",
                bookmarkData: Data([6])
            )
            Issue.record("a duplicate bookmark name should fail")
        } catch let error as DriveBookmarkError {
            #expect(error == .duplicateName("review"))
        }

        let refreshed = try await service.refresh(id: "shared")
        #expect(!refreshed.isStale)
        do {
            _ = try await service.refresh(id: "missing")
            Issue.record("refreshing a missing mount should fail")
        } catch let error as DriveBookmarkError {
            #expect(error == .notFound("missing"))
        }

        try await service.remove(id: added.id)
        do {
            try await service.remove(id: added.id)
            Issue.record("removing a missing mount should fail")
        } catch let error as DriveBookmarkError {
            #expect(error == .notFound(added.id))
        }
    }

    @Test func modelLoadsAddsRefreshesAndRemovesMounts() async throws {
        let service = FixtureDriveBookmarkService(
            mounts: [
                mount(id: "ready", name: "Drive Documents"),
                mount(id: "stale", name: "Shared Review", stale: true),
            ]
        )
        let model = DriveBookmarkModel(service: service)

        await model.load()
        #expect(model.isLoaded)
        #expect(model.mounts.count == 2)
        #expect(model.staleCount == 1)
        #expect(model.errorMessage == nil)

        let added = await model.add(displayName: "  Photos  ", bookmarkData: Data([8]))
        #expect(added)
        #expect(model.mounts.map(\.displayName) == [
            "Drive Documents",
            "Photos",
            "Shared Review",
        ])

        let duplicate = await model.add(displayName: "photos", bookmarkData: Data([9]))
        #expect(!duplicate)
        #expect(model.errorMessage == "A folder bookmark named “photos” already exists.")

        let refreshed = await model.refresh(id: "stale")
        #expect(refreshed)
        #expect(model.staleCount == 0)
        #expect(model.mounts.first { $0.id == "stale" }?.isStale == false)

        let removed = await model.remove(id: "ready")
        #expect(removed)
        #expect(!model.mounts.contains { $0.id == "ready" })

        let missing = await model.refresh(id: "gone")
        #expect(!missing)
        #expect(model.errorMessage == "The folder bookmark “gone” no longer exists.")
    }

    @Test func modelReportsUnavailableService() async {
        let model = DriveBookmarkModel(service: UnavailableDriveBookmarkService())

        await model.load()

        #expect(!model.isLoaded)
        #expect(
            model.errorMessage
                == "The iCloud Drive bookmark service is not linked in this build."
        )
    }

    @Test func fixtureContainerStartsWithSecurityScopedMounts() async throws {
        let container = FixtureContainer(
            arguments: ["-anixFixture", "-anixSkipBootstrap"]
        )

        let mounts = try await container.driveBookmarks.mounts()
        #expect(mounts.map(\.id) == ["drive-documents", "drive-shared"])
        #expect(mounts.filter(\.isStale).count == 1)
        #expect(mounts.allSatisfy { !$0.bookmarkData.isEmpty })
    }
}
#endif
