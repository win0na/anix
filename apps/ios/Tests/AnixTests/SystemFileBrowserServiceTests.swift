import AnixCore
import AnixShell
import Foundation
import Testing

private struct TestGuestFileRecord: Decodable, Sendable {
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

private func makeTemporaryRoot() throws -> URL {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent(
            "anix-file-browser-\(UUID().uuidString)",
            isDirectory: true
        )
    try FileManager.default.createDirectory(
        at: root,
        withIntermediateDirectories: true
    )
    return root
}

private func makeGuestFilesFixtureRoot() throws -> URL {
    let fileManager = FileManager.default
    let root = try makeTemporaryRoot()
    do {
        let files: [(String, Data)] = [
            ("bin/anix", Data("tool".utf8)),
            ("bin/hello.txt", Data("hello\n".utf8)),
            ("etc/config", Data("config".utf8)),
            ("nix/store/item", Data("item".utf8)),
            ("notes/研究.txt", Data("研究".utf8)),
        ]
        for (relativePath, contents) in files {
            let url = root.appendingPathComponent(relativePath)
            try fileManager.createDirectory(
                at: url.deletingLastPathComponent(),
                withIntermediateDirectories: true
            )
            try contents.write(to: url)
        }
        try? fileManager.createSymbolicLink(
            atPath: root.appendingPathComponent("bin/latest.txt").path,
            withDestinationPath: "hello.txt"
        )
        return root
    } catch {
        try? fileManager.removeItem(at: root)
        throw error
    }
}

@Suite("System file browser service")
struct SystemFileBrowserServiceTests {
    @Test func guestFilesErrorsMapStatuses() {
        #expect(AnixGuestFilesError.from(status: 0) == nil)
        #expect(AnixGuestFilesError.from(status: 3) == .invalidInput)
        #expect(AnixGuestFilesError.from(status: 5) == .ioFailure)
        #expect(AnixGuestFilesError.from(status: 7) == .unexpectedStatus(7))
        #expect(AnixGuestFilesError.from(status: 19) == .notFound)
        // Status 20 is internal to fetch's required-size protocol but maps
        // to ioFailure if it surfaces.
        #expect(AnixGuestFilesError.from(status: 20) == .ioFailure)
        #expect(AnixGuestFilesError.from(status: 21) == .accessDenied)
        #expect(AnixGuestFilesError.from(status: 22) == .notDirectory)
        #expect(AnixGuestFilesError.from(status: 23) == .isDirectory)
        #expect(AnixGuestFilesError.from(status: 24) == .tooLarge)
        #expect(AnixGuestFilesError.from(status: 42) == .unexpectedStatus(42))
    }

    @Test func guestFilesErrorsUseDocumentedMessages() {
        #expect(
            AnixGuestFilesError.unavailable.errorDescription
                == "The guest files bridge is not linked in this build."
        )
        #expect(
            AnixGuestFilesError.abiMismatch(expected: 5, found: 4).errorDescription
                == "The guest files bridge ABI does not match (expected 5, found 4)."
        )
        #expect(
            AnixGuestFilesError.invalidInput.errorDescription
                == "The guest file request is invalid."
        )
        #expect(
            AnixGuestFilesError.notFound.errorDescription
                == "The guest path was not found."
        )
        #expect(
            AnixGuestFilesError.notDirectory.errorDescription
                == "The guest path is not a directory."
        )
        #expect(
            AnixGuestFilesError.isDirectory.errorDescription
                == "The guest path is a directory."
        )
        #expect(
            AnixGuestFilesError.tooLarge.errorDescription
                == "The guest file exceeds the 16 MiB read limit."
        )
        #expect(
            AnixGuestFilesError.accessDenied.errorDescription
                == "The guest path is outside the guest root or cannot be accessed."
        )
        #expect(
            AnixGuestFilesError.ioFailure.errorDescription
                == "The guest filesystem could not be read."
        )
        #expect(
            AnixGuestFilesError.unexpectedStatus(42).errorDescription
                == "The guest files bridge returned status 42."
        )
    }

    @Test func guestFilesCheckThrowsMappedErrors() throws {
        try AnixGuestFilesError.check(0)
        #expect(throws: AnixGuestFilesError.notFound) {
            try AnixGuestFilesError.check(19)
        }
        #expect(throws: AnixGuestFilesError.unexpectedStatus(42)) {
            try AnixGuestFilesError.check(42)
        }
    }

    @Test func guestHomeRootPathIsSlash() async throws {
        let root = try makeTemporaryRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let service = SystemFileBrowserService(rootURL: root)

        let path = try await service.rootPath(for: .guestHome)

        #expect(path == "/")
    }

    @Test func deferredRootPathsThrowReadableErrors() async throws {
        let root = try makeTemporaryRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let service = SystemFileBrowserService(rootURL: root)

        await #expect(
            throws: AnixServiceError(
                "Open an iCloud Drive folder with the document picker first."
            )
        ) {
            _ = try await service.rootPath(for: .iCloudDrive)
        }
        await #expect(
            throws: AnixServiceError(
                "Connect a remote host to browse its files over SFTP."
            )
        ) {
            _ = try await service.rootPath(for: .remoteHosts)
        }
        await #expect(
            throws: AnixServiceError(
                "App Container browsing is unavailable until the app container is mapped into the guest filesystem."
            )
        ) {
            _ = try await service.rootPath(for: .appContainer)
        }
    }

    @Test func blankSearchStillValidatesAbsoluteDirectory() async throws {
        let root = try makeTemporaryRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let service = SystemFileBrowserService(rootURL: root)

        await #expect(throws: AnixServiceError("Guest paths must be absolute.")) {
            _ = try await service.search("  ", in: "relative")
        }
    }

#if ANIX_IOS_FFI || os(iOS)
    @Test func bridgeListsGuestDirectoryWithEntries() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let data = try await AnixGuestFiles.list(root: root.path, path: "/")
        let records = try JSONDecoder().decode(
            [TestGuestFileRecord].self,
            from: data
        )

        let bin = try #require(records.first { $0.path == "/bin" })
        #expect(bin.name == "bin")
        #expect(bin.isDirectory)

        let notesData = try await AnixGuestFiles.list(
            root: root.path,
            path: "/notes"
        )
        let notes = try JSONDecoder().decode(
            [TestGuestFileRecord].self,
            from: notesData
        )
        #expect(notes.contains { $0.path == "/notes/研究.txt" && !$0.isDirectory })
    }

    @Test func bridgeSearchesCaseInsensitively() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let data = try await AnixGuestFiles.search(
            root: root.path,
            directory: "/",
            query: "HELLO"
        )
        let records = try JSONDecoder().decode(
            [TestGuestFileRecord].self,
            from: data
        )

        #expect(records.contains { $0.path == "/bin/hello.txt" && !$0.isDirectory })

        await #expect(throws: AnixGuestFilesError.invalidInput) {
            _ = try await AnixGuestFiles.search(
                root: root.path,
                directory: "/",
                query: ""
            )
        }
    }

    @Test func bridgeRejectsMissingRootWithoutCreatingIt() async {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent(
                "anix-missing-root-\(UUID().uuidString)",
                isDirectory: true
            )
        defer { try? FileManager.default.removeItem(at: root) }
        #expect(!FileManager.default.fileExists(atPath: root.path))

        await #expect(throws: AnixGuestFilesError.notFound) {
            _ = try await AnixGuestFiles.list(root: root.path, path: "/")
        }
        await #expect(throws: AnixGuestFilesError.notFound) {
            _ = try await AnixGuestFiles.read(root: root.path, path: "/")
        }

        #expect(!FileManager.default.fileExists(atPath: root.path))
    }

    @Test func bridgeRejectsMissingPathAndNonDirectory() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        await #expect(throws: AnixGuestFilesError.notFound) {
            _ = try await AnixGuestFiles.list(root: root.path, path: "/missing")
        }
        await #expect(throws: AnixGuestFilesError.notDirectory) {
            _ = try await AnixGuestFiles.list(
                root: root.path,
                path: "/bin/hello.txt"
            )
        }
    }

    @Test func bridgeRejectsRelativeAndEscapingPaths() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        await #expect(throws: AnixGuestFilesError.invalidInput) {
            _ = try await AnixGuestFiles.list(root: root.path, path: "bin")
        }
        await #expect(throws: AnixGuestFilesError.accessDenied) {
            _ = try await AnixGuestFiles.list(root: root.path, path: "/../../etc")
        }
    }

    @Test func bridgeReadsGuestFileBytes() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        let hello = try await AnixGuestFiles.read(
            root: root.path,
            path: "/bin/hello.txt"
        )
        #expect(hello == Data("hello\n".utf8))

        let emptyURL = root.appendingPathComponent("empty.txt")
        try Data().write(to: emptyURL)
        let empty = try await AnixGuestFiles.read(
            root: root.path,
            path: "/empty.txt"
        )
        #expect(empty.isEmpty)
    }

    @Test func bridgeReadRejectsDirectoryAndInvalidInput() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }

        await #expect(throws: AnixGuestFilesError.isDirectory) {
            _ = try await AnixGuestFiles.read(root: root.path, path: "/bin")
        }
        await #expect(throws: AnixGuestFilesError.invalidInput) {
            _ = try await AnixGuestFiles.read(root: root.path, path: "")
        }
        await #expect(throws: AnixGuestFilesError.invalidInput) {
            _ = try await AnixGuestFiles.read(root: root.path, path: "bin/hello.txt")
        }
        await #expect(throws: AnixGuestFilesError.notFound) {
            _ = try await AnixGuestFiles.read(
                root: root.path,
                path: "/missing.txt"
            )
        }
        await #expect(throws: AnixGuestFilesError.accessDenied) {
            _ = try await AnixGuestFiles.read(
                root: root.path,
                path: "/../../etc/passwd"
            )
        }
    }

    @Test func bridgeReadRejectsEscapingSymlink() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        try FileManager.default.createSymbolicLink(
            atPath: root.appendingPathComponent("escape.txt").path,
            withDestinationPath: "../outside"
        )

        await #expect(throws: AnixGuestFilesError.accessDenied) {
            _ = try await AnixGuestFiles.read(
                root: root.path,
                path: "/escape.txt"
            )
        }
    }

    @Test func bridgeReadRejectsOversizedFile() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let largeURL = root.appendingPathComponent("large.bin")
        try Data(count: AnixGuestFiles.maximumFileBytes + 1).write(to: largeURL)

        await #expect(throws: AnixGuestFilesError.tooLarge) {
            _ = try await AnixGuestFiles.read(root: root.path, path: "/large.bin")
        }
    }

    @Test func serviceListsRootAndBinMetadata() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let service = SystemFileBrowserService(rootURL: root)

        let rootEntries = try await service.listDirectory("/")
        #expect(
            rootEntries.contains {
                $0.path == "/bin" && $0.name == "bin" && $0.kind == .directory
            }
        )
        #expect(rootEntries.map(\.path) == rootEntries.map(\.path).sorted())

        let binEntries = try await service.listDirectory("/bin")
        let hello = try #require(
            binEntries.first { $0.path == "/bin/hello.txt" }
        )
        #expect(hello.name == "hello.txt")
        #expect(hello.kind == .document)
        #expect(hello.sizeBytes == 6)

        let anix = try #require(binEntries.first { $0.path == "/bin/anix" })
        #expect(anix.kind == .other)
        #expect(anix.sizeBytes == 4)
        #expect(anix.modifiedAt > Date(timeIntervalSince1970: 0))
        #expect(binEntries.map(\.path) == binEntries.map(\.path).sorted())
    }

    @Test func serviceSearchesGuestFiles() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let service = SystemFileBrowserService(rootURL: root)

        let results = try await service.search("hello", in: "/")
        #expect(
            results.contains {
                $0.path == "/bin/hello.txt" && $0.kind == .document
            }
        )

        let trimmed = try await service.search("  hello  ", in: "/")
        #expect(trimmed.contains { $0.path == "/bin/hello.txt" })

        let blank = try await service.search("  ", in: "/")
        #expect(blank.isEmpty)
    }

    @Test func backupHarvestsGuestRootFiles() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let service = SystemFileBrowserService(rootURL: root)

        let entries = try await BackupHarvester.collectGuestHomeFiles(
            using: service,
            guestHomeRoot: "/"
        )
        #expect(entries.contains { $0.path == "/bin/hello.txt" })

        let manifest = try BackupPlanner.plan(
            entries: entries,
            guestHomeRoot: "/",
            configRepositoryLocation: nil,
            runtimeSettings: .defaults,
            createdAt: Date(timeIntervalSince1970: 0)
        )
        let paths = manifest.files.map(\.path)
        #expect(paths.contains("/bin/hello.txt"))
        #expect(!paths.contains("/nix/store/item"))
        #expect(!paths.contains { $0.hasPrefix("/nix/store/") })
    }

    @Test func serviceReportsMissingAndRelativePathErrors() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let service = SystemFileBrowserService(rootURL: root)

        await #expect(throws: AnixServiceError("The guest path was not found.")) {
            _ = try await service.listDirectory("/missing")
        }
        await #expect(throws: AnixServiceError("Guest paths must be absolute.")) {
            _ = try await service.listDirectory("bin")
        }
    }

    @Test func serviceMutationsThrowReadOnlyError() async throws {
        let root = try makeTemporaryRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let service = SystemFileBrowserService(rootURL: root)
        let expected = AnixServiceError(
            "Editing guest files is unavailable in the read-only guest files bridge."
        )

        await #expect(throws: expected) {
            try await service.rename("/bin/anix", to: "tool")
        }
        await #expect(throws: expected) {
            try await service.move(["/bin/anix"], to: "/etc")
        }
        await #expect(throws: expected) {
            try await service.copy(["/bin/anix"], to: "/etc")
        }
        await #expect(throws: expected) {
            try await service.delete(["/bin/anix"])
        }
    }

    @Test func serviceExportsSelectedGuestFilesForSharing() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let shareRoot = try makeTemporaryRoot()
        defer { try? FileManager.default.removeItem(at: shareRoot) }
        let shareDirectory = shareRoot.appendingPathComponent(
            "share",
            isDirectory: true
        )
        let service = SystemFileBrowserService(rootURL: root)

        let urls = try await service.prepareShareItems(
            for: ["/bin/hello.txt", "/bin/hello.txt", "/etc/config"],
            in: shareDirectory
        )

        #expect(urls.map(\.lastPathComponent) == ["hello.txt", "config"])
        #expect(try Data(contentsOf: urls[0]) == Data("hello\n".utf8))
        #expect(try Data(contentsOf: urls[1]) == Data("config".utf8))
        for url in urls {
            let path = url.standardizedFileURL.path
            let prefix = shareDirectory.standardizedFileURL.path + "/"
            #expect(path.hasPrefix(prefix))
        }
    }

    @Test func serviceExportsSelectedGuestDirectories() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let shareRoot = try makeTemporaryRoot()
        defer { try? FileManager.default.removeItem(at: shareRoot) }
        let shareDirectory = shareRoot.appendingPathComponent(
            "share",
            isDirectory: true
        )
        let service = SystemFileBrowserService(rootURL: root)

        let urls = try await service.prepareShareItems(
            for: ["/notes", "/bin"],
            in: shareDirectory
        )

        #expect(urls.map(\.lastPathComponent) == ["notes", "bin"])
        var isDirectory: ObjCBool = false
        let notesExists = FileManager.default.fileExists(
            atPath: urls[0].path,
            isDirectory: &isDirectory
        )
        #expect(notesExists)
        #expect(isDirectory.boolValue)
        #expect(
            try Data(contentsOf: urls[0].appendingPathComponent("研究.txt"))
                == Data("研究".utf8)
        )
        #expect(
            try Data(contentsOf: urls[1].appendingPathComponent("hello.txt"))
                == Data("hello\n".utf8)
        )
        #expect(
            try Data(contentsOf: urls[1].appendingPathComponent("anix"))
                == Data("tool".utf8)
        )
    }

    @Test func serviceSharingValidatesSelection() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let shareRoot = try makeTemporaryRoot()
        defer { try? FileManager.default.removeItem(at: shareRoot) }
        let shareDirectory = shareRoot.appendingPathComponent(
            "share",
            isDirectory: true
        )
        let service = SystemFileBrowserService(rootURL: root)

        await #expect(
            throws: AnixServiceError("Select at least one file or folder to share.")
        ) {
            _ = try await service.prepareShareItems(for: [], in: shareDirectory)
        }
        await #expect(
            throws: AnixServiceError("Select at least one file or folder to share.")
        ) {
            _ = try await service.prepareShareItems(for: [""], in: shareDirectory)
        }
        await #expect(
            throws: AnixServiceError(
                "Select a file or folder inside the guest home to share."
            )
        ) {
            _ = try await service.prepareShareItems(for: ["/"], in: shareDirectory)
        }
        await #expect(throws: AnixServiceError("Guest paths must be absolute.")) {
            _ = try await service.prepareShareItems(
                for: ["bin/hello.txt"],
                in: shareDirectory
            )
        }
        await #expect(throws: AnixServiceError("The guest path was not found.")) {
            _ = try await service.prepareShareItems(
                for: ["/missing.txt"],
                in: shareDirectory
            )
        }

        let firstDirectory = root.appendingPathComponent("a", isDirectory: true)
        let secondDirectory = root.appendingPathComponent("b", isDirectory: true)
        try FileManager.default.createDirectory(
            at: firstDirectory,
            withIntermediateDirectories: true
        )
        try FileManager.default.createDirectory(
            at: secondDirectory,
            withIntermediateDirectories: true
        )
        try Data("a".utf8).write(
            to: firstDirectory.appendingPathComponent("Same.txt")
        )
        try Data("b".utf8).write(
            to: secondDirectory.appendingPathComponent("same.txt")
        )
        await #expect(
            throws: AnixServiceError("Selected items have duplicate names.")
        ) {
            _ = try await service.prepareShareItems(
                for: ["/a/Same.txt", "/b/same.txt"],
                in: shareDirectory
            )
        }

        let missingRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent(
                "anix-missing-share-root-\(UUID().uuidString)",
                isDirectory: true
            )
        defer { try? FileManager.default.removeItem(at: missingRoot) }
        let missingService = SystemFileBrowserService(rootURL: missingRoot)
        await #expect(throws: AnixServiceError("The guest path was not found.")) {
            _ = try await missingService.prepareShareItems(
                for: ["/bin/hello.txt"],
                in: shareDirectory
            )
        }
        #expect(!FileManager.default.fileExists(atPath: missingRoot.path))

        let blocker = shareRoot.appendingPathComponent("blocker")
        try Data("not a folder".utf8).write(to: blocker)
        await #expect(
            throws: AnixServiceError("The share folder could not be created.")
        ) {
            _ = try await service.prepareShareItems(
                for: ["/bin/hello.txt"],
                in: blocker
            )
        }
    }

    @Test func serviceSharingRejectsDeepSelections() async throws {
        let root = try makeGuestFilesFixtureRoot()
        defer { try? FileManager.default.removeItem(at: root) }
        let shareRoot = try makeTemporaryRoot()
        defer { try? FileManager.default.removeItem(at: shareRoot) }
        let shareDirectory = shareRoot.appendingPathComponent(
            "share",
            isDirectory: true
        )
        let service = SystemFileBrowserService(rootURL: root)

        var deepest = root.appendingPathComponent("deep", isDirectory: true)
        try FileManager.default.createDirectory(
            at: deepest,
            withIntermediateDirectories: true
        )
        for level in 1...8 {
            deepest = deepest.appendingPathComponent(
                "level\(level)",
                isDirectory: true
            )
            try FileManager.default.createDirectory(
                at: deepest,
                withIntermediateDirectories: true
            )
        }
        try Data("leaf".utf8).write(
            to: deepest.appendingPathComponent("leaf.txt")
        )

        await #expect(
            throws: AnixServiceError("The selection is too deep to share.")
        ) {
            _ = try await service.prepareShareItems(
                for: ["/deep"],
                in: shareDirectory
            )
        }
    }
#else
    @Test func bridgeThrowsUnavailableWithoutFFI() async {
        await #expect(throws: AnixGuestFilesError.unavailable) {
            _ = try await AnixGuestFiles.list(root: "/guest", path: "/")
        }
        await #expect(throws: AnixGuestFilesError.unavailable) {
            _ = try await AnixGuestFiles.read(
                root: "/guest",
                path: "/hello.txt"
            )
        }
    }

    @Test func serviceThrowsNotLinkedWithoutFFI() async {
        let service = SystemFileBrowserService(
            rootURL: URL(fileURLWithPath: "/guest")
        )

        await #expect(
            throws: AnixServiceError(
                "The guest files bridge is not linked in this build."
            )
        ) {
            _ = try await service.listDirectory("/")
        }
    }
#endif
}
