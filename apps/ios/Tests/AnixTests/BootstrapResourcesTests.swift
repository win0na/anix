import CryptoKit
import Foundation
import Testing
@testable import AnixShell

// The archive is opaque to verification: only its SHA-256 is checked, so the
// fixture is a deterministic few-byte gzip header instead of a real userland.
private func fixtureArchive() -> Data {
    Data([0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x03, 0x61, 0x6e, 0x69, 0x78])
}

private func hexDigest(of data: Data) -> String {
    SHA256.hash(data: data).map { String(format: "%02x", Int($0)) }.joined()
}

private func fixtureManifest(
    hash: String? = nil,
    schema: UInt32 = 1,
    version: String = "0.1.0+emu.0.0.1",
    files: [(path: String, size: UInt64)] = [(path: "bin/anix", size: 4)]
) -> Data {
    let digest = hash ?? hexDigest(of: fixtureArchive())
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
    @Test func verifiesAMatchingArchive() throws {
        let archive = fixtureArchive()
        let resources = try BootstrapResources.verify(
            archive: archive,
            manifestData: fixtureManifest()
        )

        #expect(resources.archive == archive)
        #expect(resources.manifest.version == "0.1.0+emu.0.0.1")
        #expect(resources.manifest.schemaVersion == 1)
        #expect(resources.manifest.archiveSha256 == hexDigest(of: archive))
        #expect(resources.manifest.files.map(\.path) == ["bin/anix"])
        #expect(resources.manifest.files.map(\.size) == [4])
    }

    @Test func rejectsATamperedArchive() throws {
        var tampered = fixtureArchive()
        tampered[tampered.startIndex] ^= 0xff

        do {
            _ = try BootstrapResources.verify(
                archive: tampered,
                manifestData: fixtureManifest()
            )
            Issue.record("Expected the tampered archive to be rejected")
        } catch let error as BootstrapResourceError {
            guard case .archiveHashMismatch = error else {
                Issue.record("Expected a hash mismatch, got \(error)")
                return
            }
        }
    }

    @Test func rejectsAnUnsupportedSchema() throws {
        do {
            _ = try BootstrapResources.verify(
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
            _ = try BootstrapResources.verify(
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
            _ = try BootstrapResources.verify(
                archive: fixtureArchive(),
                manifestData: fixtureManifest(hash: "abc")
            )
            Issue.record("Expected the short hash to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .malformedArchiveHash(value: "abc"))
        }
    }

    @Test func rejectsAnUnsafeFilePath() throws {
        do {
            _ = try BootstrapResources.verify(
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
            _ = try BootstrapResources.verify(
                archive: fixtureArchive(),
                manifestData: fixtureManifest(version: "current")
            )
            Issue.record("Expected the reserved version to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .invalidVersion(version: "current"))
        }
    }

    @Test func loadsFromABundle() throws {
        let bundle = try makeBundle(files: [
            "manifest.json": fixtureManifest(),
            "bootstrap.tar.gz": fixtureArchive(),
        ])
        defer { try? FileManager.default.removeItem(at: bundle.bundleURL) }

        let resources = try BootstrapResources.load(bundle: bundle)
        #expect(resources.archive == fixtureArchive())
    }

    @Test func reportsMissingResources() throws {
        let bundle = try makeBundle()
        defer { try? FileManager.default.removeItem(at: bundle.bundleURL) }

        do {
            _ = try BootstrapResources.load(bundle: bundle)
            Issue.record("Expected the empty bundle to be rejected")
        } catch let error as BootstrapResourceError {
            #expect(error == .missingResource(name: "manifest.json"))
        }
    }
}
