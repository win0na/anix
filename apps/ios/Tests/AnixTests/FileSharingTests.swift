#if DEBUG
import Foundation
import Testing
@testable import AnixShell

private actor FailingPrepareShareService: FileBrowserServicing {
    private let message: String
    private var directories: [URL] = []

    init(message: String) {
        self.message = message
    }

    func lastDirectory() -> URL? {
        directories.last
    }

    func rootPath(for location: FileBrowserLocation) async throws -> String {
        "/"
    }

    func listDirectory(_ path: String) async throws -> [FileEntry] {
        []
    }

    func search(_ query: String, in directory: String) async throws -> [FileEntry] {
        []
    }

    func rename(_ path: String, to newName: String) async throws {}

    func move(_ paths: [String], to directory: String) async throws {}

    func copy(_ paths: [String], to directory: String) async throws {}

    func delete(_ paths: [String]) async throws {}

    func prepareShareItems(for paths: [String], in directory: URL) async throws -> [URL] {
        directories.append(directory)
        throw AnixServiceError(message)
    }
}

@MainActor
@Suite("File sharing")
struct FileSharingTests {
    private func makeScratchDirectory() throws -> URL {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("anix-share-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(
            at: directory,
            withIntermediateDirectories: true
        )
        return directory
    }

    private func shareText(at url: URL) throws -> String {
        String(decoding: try Data(contentsOf: url), as: UTF8.self)
    }

    private func assertIsContained(_ url: URL, in directory: URL) {
        let rootPath = directory.standardizedFileURL.path
        let prefix = rootPath.hasSuffix("/") ? rootPath : rootPath + "/"
        #expect(url.standardizedFileURL.path.hasPrefix(prefix))
    }

    // MARK: Fixture service

    @Test func fixtureServiceMaterializesFileAndDirectorySubtree() async throws {
        let scratch = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: scratch) }
        let shareDirectory = scratch.appendingPathComponent("share", isDirectory: true)
        let service = FixtureFileBrowserService()

        let urls = try await service.prepareShareItems(
            for: ["/home/guest/README.md", "/home/guest/Documents/Projects"],
            in: shareDirectory
        )

        #expect(urls.map(\.lastPathComponent) == ["README.md", "Projects"])
        for url in urls {
            assertIsContained(url, in: shareDirectory)
        }

        let fileURL = urls[0]
        #expect(FileManager.default.fileExists(atPath: fileURL.path))
        #expect(
            try shareText(at: fileURL)
                == "Fixture share item: /home/guest/README.md\n"
        )

        let projectsURL = urls[1]
        var isDirectory: ObjCBool = false
        let projectsExists = FileManager.default.fileExists(
            atPath: projectsURL.path,
            isDirectory: &isDirectory
        )
        #expect(projectsExists)
        #expect(isDirectory.boolValue)

        let demoURL = projectsURL.appendingPathComponent("demo.sh")
        #expect(FileManager.default.fileExists(atPath: demoURL.path))
        #expect(
            try shareText(at: demoURL)
                == "Fixture share item: /home/guest/Documents/Projects/demo.sh\n"
        )

        let configURL = projectsURL.appendingPathComponent("anix-config", isDirectory: true)
        let flakeURL = configURL.appendingPathComponent("flake.nix")
        #expect(FileManager.default.fileExists(atPath: flakeURL.path))
        #expect(
            try shareText(at: flakeURL)
                == "Fixture share item: /home/guest/Documents/Projects/anix-config/flake.nix\n"
        )

        let readmeURL = configURL.appendingPathComponent("README.md")
        #expect(FileManager.default.fileExists(atPath: readmeURL.path))
        #expect(
            try shareText(at: readmeURL)
                == "Fixture share item: /home/guest/Documents/Projects/anix-config/README.md\n"
        )
        assertIsContained(flakeURL, in: shareDirectory)
        assertIsContained(readmeURL, in: shareDirectory)
    }

    @Test func fixtureServiceRejectsEmptyAndInvalidPathsWithoutWriting() async throws {
        let scratch = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: scratch) }
        let shareDirectory = scratch.appendingPathComponent("share", isDirectory: true)
        let service = FixtureFileBrowserService()

        await #expect(throws: AnixServiceError("Select at least one item.")) {
            _ = try await service.prepareShareItems(for: [], in: shareDirectory)
        }
        await #expect(throws: AnixServiceError("Select at least one item.")) {
            _ = try await service.prepareShareItems(for: [""], in: shareDirectory)
        }
        await #expect(throws: AnixServiceError("No item at /home/guest/missing.txt.")) {
            _ = try await service.prepareShareItems(
                for: ["/home/guest/README.md", "/home/guest/missing.txt"],
                in: shareDirectory
            )
        }
        #expect(!FileManager.default.fileExists(atPath: shareDirectory.path))
    }

    @Test func fixtureServiceDeduplicatesTopLevelNamesAndAvoidsExistingFiles() async throws {
        let scratch = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: scratch) }
        let shareDirectory = scratch.appendingPathComponent("share", isDirectory: true)
        try FileManager.default.createDirectory(
            at: shareDirectory,
            withIntermediateDirectories: true
        )
        let existing = shareDirectory.appendingPathComponent("README.md")
        try Data("existing\n".utf8).write(to: existing)

        let service = FixtureFileBrowserService()
        let urls = try await service.prepareShareItems(
            for: [
                "/home/guest/README.md",
                "/home/guest/Documents/Projects/anix-config/README.md",
            ],
            in: shareDirectory
        )

        #expect(urls.map(\.lastPathComponent) == ["README-2.md", "README-3.md"])
        #expect(try shareText(at: existing) == "existing\n")
        #expect(
            try shareText(at: urls[0])
                == "Fixture share item: /home/guest/README.md\n"
        )
        #expect(
            try shareText(at: urls[1])
                == "Fixture share item: /home/guest/Documents/Projects/anix-config/README.md\n"
        )
        for url in urls {
            assertIsContained(url, in: shareDirectory)
        }
    }

    // MARK: Model

    @Test func modelPreparesSharePayloadAndCleansUp() async throws {
        let service = FixtureFileBrowserService()
        let model = FilesBrowserModel(service: service)
        await model.start()
        #expect(model.displayedEntries.contains { $0.path == "/home/guest/README.md" })

        let prepared = await model.prepareShare(
            paths: [
                "/home/guest/README.md",
                "",
                "/home/guest/README.md",
                "/home/guest/Documents/notes.txt",
            ]
        )
        let payload = try #require(prepared)
        defer { payload.cleanup() }

        #expect(!model.isPreparingShare)
        #expect(model.shareErrorMessage == nil)
        #expect(payload.urls.map(\.lastPathComponent) == ["README.md", "notes.txt"])
        for url in payload.urls {
            assertIsContained(url, in: payload.directory)
            #expect(FileManager.default.fileExists(atPath: url.path))
        }
        #expect(
            try shareText(at: payload.urls[0])
                == "Fixture share item: /home/guest/README.md\n"
        )
        #expect(
            try shareText(at: payload.urls[1])
                == "Fixture share item: /home/guest/Documents/notes.txt\n"
        )

        payload.cleanup()
        #expect(!FileManager.default.fileExists(atPath: payload.directory.path))
        payload.cleanup()
        #expect(!FileManager.default.fileExists(atPath: payload.directory.path))
    }

    @Test func modelReportsEmptySelectionAndDismissesIt() async {
        let model = FilesBrowserModel(service: FixtureFileBrowserService())

        let emptyResult = await model.prepareShare(paths: [])
        #expect(emptyResult == nil)
        #expect(model.shareErrorMessage == "Select at least one item.")
        #expect(!model.isPreparingShare)

        model.dismissShareError()
        #expect(model.shareErrorMessage == nil)

        let blankResult = await model.prepareShare(paths: ["", ""])
        #expect(blankResult == nil)
        #expect(model.shareErrorMessage == "Select at least one item.")
    }

    @Test func modelReportsServiceFailureAndCleansTemporaryDirectory() async throws {
        let service = FailingPrepareShareService(message: "The fixture share failed.")
        let model = FilesBrowserModel(service: service)

        let result = await model.prepareShare(paths: ["/home/guest/README.md"])

        #expect(result == nil)
        #expect(!model.isPreparingShare)
        #expect(model.shareErrorMessage == "The fixture share failed.")
        let lastDirectory = await service.lastDirectory()
        let directory = try #require(lastDirectory)
        #expect(directory.lastPathComponent.hasPrefix("anix-share-"))
        #expect(!FileManager.default.fileExists(atPath: directory.path))

        model.dismissShareError()
        #expect(model.shareErrorMessage == nil)
    }

    @Test func unavailableServiceReportsSharingIsUnavailable() async throws {
        let scratch = try makeScratchDirectory()
        defer { try? FileManager.default.removeItem(at: scratch) }
        let service = UnavailableFileBrowserService()

        await #expect(
            throws: AnixServiceError(
                "Sharing is unavailable until the file browser service is linked."
            )
        ) {
            _ = try await service.prepareShareItems(
                for: ["/home/guest/README.md"],
                in: scratch
            )
        }
        #expect((try FileManager.default.contentsOfDirectory(atPath: scratch.path)).isEmpty)

        let model = FilesBrowserModel(service: service)
        let result = await model.prepareShare(paths: ["/home/guest/README.md"])
        #expect(result == nil)
        #expect(!model.isPreparingShare)
        #expect(
            model.shareErrorMessage
                == "Sharing is unavailable until the file browser service is linked."
        )
    }
}
#endif
