import CryptoKit
import Foundation

/// The sealed bootstrap archive and manifest embedded in the app bundle.
///
/// Both files are build outputs of `packages.<system>.anix-bootstrap`; they are
/// not committed. Create a value with ``load(bundle:)`` or ``verify(archive:manifestData:)``
/// and nothing installs the archive until the manifest has been parsed and the
/// archive SHA-256 checked.
public struct BootstrapResources: Equatable, Sendable {
    /// The manifest schema this build reads.
    public static let supportedSchemaVersion: UInt32 = 1

    /// The parsed manifest that describes ``archive``.
    public let manifest: BootstrapManifest

    /// The sealed `bootstrap.tar.gz` bytes.
    public let archive: Data

    public init(manifest: BootstrapManifest, archive: Data) {
        self.manifest = manifest
        self.archive = archive
    }

    /// Load `manifest.json` and `bootstrap.tar.gz` from `bundle` and verify them.
    ///
    /// - Parameter bundle: The bundle holding both resources, normally the app.
    /// - Throws: ``BootstrapResourceError`` when a resource is missing,
    ///   unreadable, malformed, or does not match the archive.
    public static func load(bundle: Bundle = .main) throws -> BootstrapResources {
        let manifestData = try data(named: "manifest.json", bundle: bundle)
        let archive = try data(named: "bootstrap.tar.gz", bundle: bundle)
        return try verify(archive: archive, manifestData: manifestData)
    }

    /// Parse `manifestData`, verify `archive` against it, and return the pair.
    ///
    /// The manifest must use the supported schema, name a safe version and file
    /// list, and pin the archive SHA-256. The hash check uses CryptoKit's
    /// SHA-256.
    ///
    /// - Throws: ``BootstrapResourceError`` when the manifest is malformed or
    ///   the archive does not match it.
    public static func verify(archive: Data, manifestData: Data) throws -> BootstrapResources {
        let manifest: BootstrapManifest
        do {
            manifest = try JSONDecoder().decode(BootstrapManifest.self, from: manifestData)
        } catch {
            throw BootstrapResourceError.malformedManifest(reason: error.localizedDescription)
        }
        guard manifest.schemaVersion == supportedSchemaVersion else {
            throw BootstrapResourceError.unsupportedSchema(
                found: manifest.schemaVersion,
                supported: supportedSchemaVersion
            )
        }
        try validate(version: manifest.version)
        try validate(files: manifest.files)

        let expected = try bytes(fromHex: manifest.archiveSha256)
        let found = Array(SHA256.hash(data: archive))
        guard expected == found else {
            throw BootstrapResourceError.archiveHashMismatch(
                expected: hex(expected),
                found: hex(found)
            )
        }
        return BootstrapResources(manifest: manifest, archive: archive)
    }

    /// Read one resource by its full file name, including compound extensions.
    private static func data(named name: String, bundle: Bundle) throws -> Data {
        guard let directory = bundle.resourceURL else {
            throw BootstrapResourceError.missingResource(name: name)
        }
        let url = directory.appendingPathComponent(name)
        guard FileManager.default.fileExists(atPath: url.path) else {
            throw BootstrapResourceError.missingResource(name: name)
        }
        do {
            return try Data(contentsOf: url)
        } catch {
            throw BootstrapResourceError.unreadableResource(
                name: name,
                reason: error.localizedDescription
            )
        }
    }

    /// Reject a version the installer could not use as a directory name.
    private static func validate(version: String) throws {
        let allowed = Set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-_+")
        let valid =
            !version.isEmpty
            && version.utf8.count <= 64
            && version != "current"
            && version != "previous"
            && !version.hasPrefix(".")
            && version.allSatisfy { allowed.contains($0) }
        guard valid else {
            throw BootstrapResourceError.invalidVersion(version: version)
        }
    }

    /// Reject a file list with unsafe, reserved or duplicate paths.
    private static func validate(files: [BootstrapManifest.File]) throws {
        var seen = Set<String>()
        for file in files {
            let path = file.path
            let components = path.split(separator: "/", omittingEmptySubsequences: false)
            let normalized = components.allSatisfy { !$0.isEmpty && $0 != "." && $0 != ".." }
            let valid =
                !path.isEmpty
                && !path.hasPrefix("/")
                && !path.hasSuffix("/")
                && !path.contains("\\")
                && !path.contains("\0")
                && normalized
                && path != "manifest.json"
                && seen.insert(path).inserted
            guard valid else {
                throw BootstrapResourceError.invalidFilePath(path: path)
            }
        }
    }

    /// Decode a 64-character hex SHA-256.
    private static func bytes(fromHex value: String) throws -> [UInt8] {
        guard value.count == 64 else {
            throw BootstrapResourceError.malformedArchiveHash(value: value)
        }
        var bytes: [UInt8] = []
        bytes.reserveCapacity(32)
        var index = value.startIndex
        while index < value.endIndex {
            let next = value.index(index, offsetBy: 2)
            guard let byte = UInt8(value[index..<next], radix: 16) else {
                throw BootstrapResourceError.malformedArchiveHash(value: value)
            }
            bytes.append(byte)
            index = next
        }
        return bytes
    }

    private static func hex(_ bytes: [UInt8]) -> String {
        bytes.map { String(format: "%02x", Int($0)) }.joined()
    }
}

/// The bootstrap manifest written by `anix-bootstrap-pack`.
///
/// The JSON field names match `Manifest` in
/// `crates/anix-host/src/bootstrap/mod.rs`.
public struct BootstrapManifest: Decodable, Equatable, Sendable {
    /// One file the sealed archive must contain.
    public struct File: Decodable, Equatable, Sendable {
        /// The canonical relative path, with `/` separators.
        public let path: String

        /// The file size in bytes.
        public let size: UInt64

        public init(path: String, size: UInt64) {
            self.path = path
            self.size = size
        }
    }

    /// The userland version, also the installation directory name.
    public let version: String

    /// The manifest schema version.
    public let schemaVersion: UInt32

    /// The hex SHA-256 of the sealed archive.
    public let archiveSha256: String

    /// Every file the archive must contain.
    public let files: [File]

    public init(version: String, schemaVersion: UInt32, archiveSha256: String, files: [File]) {
        self.version = version
        self.schemaVersion = schemaVersion
        self.archiveSha256 = archiveSha256
        self.files = files
    }

    private enum CodingKeys: String, CodingKey {
        case version
        case schemaVersion = "schema_version"
        case archiveSha256 = "archive_sha256"
        case files
    }
}

/// A typed failure from ``BootstrapResources``.
public enum BootstrapResourceError: LocalizedError, Equatable, Sendable {
    /// The bundle does not contain the named resource.
    case missingResource(name: String)

    /// The resource exists but could not be read.
    case unreadableResource(name: String, reason: String)

    /// The manifest is not the expected JSON shape.
    case malformedManifest(reason: String)

    /// The manifest schema is not one this build reads.
    case unsupportedSchema(found: UInt32, supported: UInt32)

    /// The manifest hash is not 64 hex characters.
    case malformedArchiveHash(value: String)

    /// The archive does not hash to the manifest value.
    case archiveHashMismatch(expected: String, found: String)

    /// The version is not a safe installation directory name.
    case invalidVersion(version: String)

    /// A file path is unsafe, reserved, or duplicated.
    case invalidFilePath(path: String)

    public var errorDescription: String? {
        switch self {
        case .missingResource(let name):
            "The app bundle is missing \(name)."
        case .unreadableResource(let name, let reason):
            "Could not read \(name): \(reason)"
        case .malformedManifest(let reason):
            "The bootstrap manifest is malformed: \(reason)"
        case .unsupportedSchema(let found, let supported):
            "The bootstrap manifest schema \(found) is not supported; this build reads schema \(supported)."
        case .malformedArchiveHash(let value):
            "The archive SHA-256 \(value) is not 64 hex characters."
        case .archiveHashMismatch(let expected, let found):
            "The bootstrap archive does not match the manifest: expected \(expected), found \(found)."
        case .invalidVersion(let version):
            "The bootstrap version \(version) is not a safe directory name."
        case .invalidFilePath(let path):
            "The bootstrap manifest lists the invalid path \(path)."
        }
    }
}
