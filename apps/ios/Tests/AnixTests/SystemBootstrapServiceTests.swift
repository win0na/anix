#if DEBUG
import AnixCore
import Foundation
import Testing
@testable import AnixShell

private let fixtureArchiveBase64 =
    "H4sIAAAAAAAC/+3IMQqDQBRF0b+U2YHCKK5nhBQ2FjpClp8xVUifgHhOcx9vXtaurMszfqhvpnF8t/luM3zs859yHiL18QfHXsuWUtxUfew1AAAAAAAAAAAAuJwXisb1PgAoAAA="
private let fixtureArchiveSHA256 =
    "e2f1da4fc52b484114faf4dfb468c5b37e2bedface2c7bcbc8a32e07321ea0f7"
private let fixtureVersion = "0.1.0+emu.test"

private func fixtureArchive() throws -> Data {
    try #require(Data(base64Encoded: fixtureArchiveBase64))
}

private func fixtureManifestData(hash: String? = nil) -> Data {
    let digest = hash ?? fixtureArchiveSHA256
    let json = """
        {"version":"\(fixtureVersion)","schema_version":1,"archive_sha256":"\(digest)","files":[{"path":"bin/anix","size":4}]}
        """
    return Data(json.utf8)
}

private actor ProgressRecorder {
    private(set) var updates: [BootstrapProgress] = []

    func record(_ progress: BootstrapProgress) {
        updates.append(progress)
    }

    func snapshot() -> [BootstrapProgress] {
        updates
    }
}

/// A temporary bundle with the given root-level files, or none.
private func makeTemporaryBundle(files: [String: Data] = [:]) throws -> URL {
    let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("SystemBootstrapService-\(UUID().uuidString).bundle")
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    let info = """
        <?xml version="1.0" encoding="UTF-8"?>
        <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" \
        "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
        <plist version="1.0"><dict>
        <key>CFBundleIdentifier</key><string>moe.winona.anix.tests.bootstrap</string>
        <key>CFBundlePackageType</key><string>BNDL</string>
        </dict></plist>
        """
    try Data(info.utf8).write(to: directory.appendingPathComponent("Info.plist"))
    for (name, data) in files {
        try data.write(to: directory.appendingPathComponent(name))
    }
    return directory
}

private func makeTemporaryRoot() throws -> URL {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent(
            "SystemBootstrapService-root-\(UUID().uuidString)",
            isDirectory: true
        )
    try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
    return root
}

private let ignoreProgress: @Sendable (BootstrapProgress) async -> Void = { _ in }

@Suite("System bootstrap service")
struct SystemBootstrapServiceTests {
    @Test func missingBundleResourcesThrowServiceError() async throws {
        let bundleURL = try makeTemporaryBundle()
        let root = try makeTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: bundleURL)
            try? FileManager.default.removeItem(at: root)
        }
        let bundle = try #require(Bundle(url: bundleURL))
        let service = SystemBootstrapService(rootURL: root, bundle: bundle)

        do {
            try await service.run(progress: ignoreProgress)
            Issue.record("Expected the missing resources to fail")
        } catch let error as AnixServiceError {
            #expect(
                error.message
                    == (BootstrapResourceError.missingResource(name: "manifest.json")
                        .errorDescription ?? "")
            )
            #expect(!error.message.isEmpty)
        } catch {
            Issue.record("Expected AnixServiceError, got \(error)")
        }
    }

#if ANIX_IOS_FFI || os(iOS)
    @Test func installsEmbeddedBootstrapAndReportsProgress() async throws {
        let bundleURL = try makeTemporaryBundle(files: [
            "manifest.json": fixtureManifestData(),
            "bootstrap.tar.gz": try fixtureArchive(),
        ])
        let root = try makeTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: bundleURL)
            try? FileManager.default.removeItem(at: root)
        }
        let bundle = try #require(Bundle(url: bundleURL))
        let service = SystemBootstrapService(rootURL: root, bundle: bundle)
        let recorder = ProgressRecorder()

        try await service.run { progress in
            await recorder.record(progress)
        }

        let updates = await recorder.snapshot()
        #expect(updates.last?.fraction == 1.0)
        #expect(updates.last?.message == "Ready")
        let messages = updates.map(\.message)
        #expect(messages.contains("Verifying embedded bootstrap"))
        #expect(messages.contains("Unpacking guest userland"))
        #expect(messages.contains("Activating guest runtime"))
        #expect(messages.contains("Ready"))

        let currentBinary = root
            .appendingPathComponent("bootstrap", isDirectory: true)
            .appendingPathComponent("current", isDirectory: true)
            .appendingPathComponent("bin", isDirectory: true)
            .appendingPathComponent("anix", isDirectory: false)
        let installed = try Data(contentsOf: currentBinary)
        #expect(installed == Data("test".utf8))

        let versionDirectory = root
            .appendingPathComponent("bootstrap", isDirectory: true)
            .appendingPathComponent(fixtureVersion, isDirectory: true)
        var isDirectory: ObjCBool = false
        let versionExists = FileManager.default.fileExists(
            atPath: versionDirectory.path,
            isDirectory: &isDirectory
        )
        #expect(versionExists)
        #expect(isDirectory.boolValue)

        let rerunRecorder = ProgressRecorder()
        try await service.run { progress in
            await rerunRecorder.record(progress)
        }
        let rerunUpdates = await rerunRecorder.snapshot()
        #expect(rerunUpdates.last?.fraction == 1.0)
        #expect(rerunUpdates.last?.message == "Ready")
        let reinstalled = try Data(contentsOf: currentBinary)
        #expect(reinstalled == Data("test".utf8))
    }

    @Test func tamperedManifestHashThrowsArchiveInvalid() async throws {
        let bundleURL = try makeTemporaryBundle(files: [
            "manifest.json": fixtureManifestData(hash: String(repeating: "0", count: 64)),
            "bootstrap.tar.gz": try fixtureArchive(),
        ])
        let root = try makeTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: bundleURL)
            try? FileManager.default.removeItem(at: root)
        }
        let bundle = try #require(Bundle(url: bundleURL))
        let service = SystemBootstrapService(rootURL: root, bundle: bundle)

        do {
            try await service.run(progress: ignoreProgress)
            Issue.record("Expected the tampered manifest hash to fail")
        } catch let error as AnixServiceError {
            #expect(
                error.message
                    == (AnixBootstrapInstallError.archiveInvalid.errorDescription ?? "")
            )
        } catch {
            Issue.record("Expected AnixServiceError, got \(error)")
        }
    }

    @Test func corruptArchiveThrowsArchiveInvalid() async throws {
        let bundleURL = try makeTemporaryBundle(files: [
            "manifest.json": fixtureManifestData(),
            "bootstrap.tar.gz": Data([0x00, 0x01, 0x02, 0x03]),
        ])
        let root = try makeTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: bundleURL)
            try? FileManager.default.removeItem(at: root)
        }
        let bundle = try #require(Bundle(url: bundleURL))
        let service = SystemBootstrapService(rootURL: root, bundle: bundle)

        do {
            try await service.run(progress: ignoreProgress)
            Issue.record("Expected the corrupt archive to fail")
        } catch let error as AnixServiceError {
            #expect(
                error.message
                    == (AnixBootstrapInstallError.archiveInvalid.errorDescription ?? "")
            )
        } catch {
            Issue.record("Expected AnixServiceError, got \(error)")
        }
    }
#else
    @Test func installWithoutFFIThrowsUnavailable() async throws {
        let bundleURL = try makeTemporaryBundle(files: [
            "manifest.json": fixtureManifestData(),
            "bootstrap.tar.gz": try fixtureArchive(),
        ])
        let root = try makeTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: bundleURL)
            try? FileManager.default.removeItem(at: root)
        }
        let bundle = try #require(Bundle(url: bundleURL))
        let service = SystemBootstrapService(rootURL: root, bundle: bundle)

        do {
            try await service.run(progress: ignoreProgress)
            Issue.record("Expected the install to fail without the FFI")
        } catch let error as AnixServiceError {
            #expect(
                error.message
                    == (AnixBootstrapInstallError.unavailable.errorDescription ?? "")
            )
        } catch {
            Issue.record("Expected AnixServiceError, got \(error)")
        }
    }
#endif
}
#endif
