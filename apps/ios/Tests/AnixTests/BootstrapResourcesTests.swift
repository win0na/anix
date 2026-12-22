import Foundation
import Testing
@testable import AnixShell

// Swift preflight is structural only: the archive hash covers the decompressed
// tar and is verified by the native installer, so the fixture is a
// deterministic few-byte gzip header instead of a real userland.
private let fixtureHash = String(repeating: "a", count: 64)

private func fixtureArchive() -> Data {
    Data([0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x03, 0x61, 0x6e, 0x69, 0x78])
}

private func fixtureManifest(
    hash: String? = nil,
    schema: UInt32 = 1,
    version: String = "0.1.0+emu.0.0.1",
    files: [(path: String, size: UInt64)] = [(path: "bin/anix", size: 4)]
) -> Data {
    let digest = hash ?? fixtureHash
    let fileList = files
        .map { #"{"path":"\#($0.path)","size":\#($0.size)}"# }
        .joined(separator: ",")
    let json =
        #"{"version":"\#(version)","schema_version":\#(schema),"archive_sha256":"\#(digest)","files":[\#(fileList)]}"#
    return Data(json.utf8)
}

/// A temporary bundle with the given root-level files, or none.
private func makeBundle(files: [String: Data] = [:]) throws -> Bundle {
    let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("BootstrapResources-\(UUID().uuidString).bundle")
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
    return try #require(Bundle(url: directory))
}

@Suite("Bootstrap resources")
struct BootstrapResourcesTests {
    @Test func loadsResourcesWithoutHashingTheArchive() throws {
        let archive = fixtureArchive()
        let manifestData = fixtureManifest()
        let resources = try BootstrapResources.load(
            archive: archive,
            manifestData: manifestData
        )

        #expect(resources.archive == archive)
        #expect(resources.manifestData == manifestData)
        #expect(resources.manifest.version == "0.1.0+emu.0.0.1")
        #expect(resources.manifest.schemaVersion == 1)
        #expect(resources.manifest.archiveSha256 == fixtureHash)
        #expect(resources.manifest.files.map(\.path) == ["bin/anix"])
        #expect(resources.manifest.files.map(\.size) == [4])
    }

    @Test func defersArchiveHashVerificationToTheInstaller() throws {
        var tampered = fixtureArchive()
        tampered[tampered.startIndex] ^= 0xff

        let resources = try BootstrapResources.load(
            archive: tampered,
            manifestData: fixtureManifest()
        )

        #expect(resources.archive == tampered)
    }

    @Test func rejectsAnUnsupportedSchema() throws {
        do {
            _ = try BootstrapResources.load(
                archive: fixtureArchive(),
                manifestData: fixtureManifest(schema: 2)
            )
            Issue.record("Expected schema 2 to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .unsupportedSchema(found: 2, supported: 1))
        }
    }

    @Test func rejectsAMalformedManifest() throws {
        do {
            _ = try BootstrapResources.load(
                archive: fixtureArchive(),
                manifestData: Data("not json".utf8)
            )
            Issue.record("Expected malformed JSON to be rejected")
        } catch let error as BootstrapResourceError {
            guard case .malformedManifest = error else {
                Issue.record("Expected a malformed manifest, got \(error)")
                return
            }
        }
    }

    @Test func rejectsAMalformedHash() throws {
        do {
            _ = try BootstrapResources.load(
                archive: fixtureArchive(),
                manifestData: fixtureManifest(hash: "abc")
            )
            Issue.record("Expected the short hash to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .malformedArchiveHash(value: "abc"))
        }

        let nonHex = String(repeating: "g", count: 64)
        do {
            _ = try BootstrapResources.load(
                archive: fixtureArchive(),
                manifestData: fixtureManifest(hash: nonHex)
            )
            Issue.record("Expected the non-hex hash to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .malformedArchiveHash(value: nonHex))
        }
    }

    @Test func rejectsAnUnsafeFilePath() throws {
        do {
            _ = try BootstrapResources.load(
                archive: fixtureArchive(),
                manifestData: fixtureManifest(files: [(path: "../escape", size: 4)])
            )
            Issue.record("Expected the parent path to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .invalidFilePath(path: "../escape"))
        }
    }

    @Test func rejectsAReservedVersion() throws {
        do {
            _ = try BootstrapResources.load(
                archive: fixtureArchive(),
                manifestData: fixtureManifest(version: "current")
            )
            Issue.record("Expected the reserved version to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .invalidVersion(version: "current"))
        }
    }

    @Test func loadsFromABundle() throws {
        let manifestData = fixtureManifest()
        let bundle = try makeBundle(files: [
            "manifest.json": manifestData,
            "bootstrap.tar.gz": fixtureArchive(),
        ])
        defer { try? FileManager.default.removeItem(at: bundle.bundleURL) }

        let resources = try BootstrapResources.load(bundle: bundle)
        #expect(resources.archive == fixtureArchive())
        #expect(resources.manifestData == manifestData)
    }

    @Test func reportsMissingResources() throws {
        let emptyBundle = try makeBundle()
        defer { try? FileManager.default.removeItem(at: emptyBundle.bundleURL) }

        do {
            _ = try BootstrapResources.load(bundle: emptyBundle)
            Issue.record("Expected the empty bundle to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .missingResource(name: "manifest.json"))
        }

        let partialBundle = try makeBundle(files: [
            "manifest.json": fixtureManifest(),
        ])
        defer { try? FileManager.default.removeItem(at: partialBundle.bundleURL) }

        do {
            _ = try BootstrapResources.load(bundle: partialBundle)
            Issue.record("Expected the missing archive to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .missingResource(name: "bootstrap.tar.gz"))
        }
    }
}
