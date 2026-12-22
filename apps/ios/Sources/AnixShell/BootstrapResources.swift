import Foundation

/// The sealed bootstrap archive and manifest embedded in the app bundle.
///
/// Both files are build outputs of `packages.<system>.anix-bootstrap`; they are
/// not committed. Create a value with ``load(bundle:)`` or
/// ``load(archive:manifestData:)``. Swift preflight parses the manifest and
/// checks its structure; the compressed archive is decompressed and its
/// SHA-256 verified against the manifest by `AnixBootstrapInstaller` (or the
/// anix-host installer) during installation, not here.
public struct BootstrapResources: Equatable, Sendable {
    /// The manifest schema this build reads.
    public static let supportedSchemaVersion: UInt32 = 1

    /// The parsed manifest that describes ``archive``.
    public let manifest: BootstrapManifest

    /// The raw `manifest.json` bytes passed to the native installer.
    public let manifestData: Data

    /// The sealed `bootstrap.tar.gz` bytes.
    ///
    /// The manifest pins the SHA-256 of the decompressed tar, so the archive
    /// hash is verified by the native installer, not by Swift preflight.
    public let archive: Data

    public init(manifest: BootstrapManifest, manifestData: Data, archive: Data) {
        self.manifest = manifest
        self.manifestData = manifestData
        self.archive = archive
    }

    /// Load `manifest.json` and `bootstrap.tar.gz` from `bundle` and run the
    /// structural preflight.
    ///
    /// - Parameter bundle: The bundle holding both resources, normally the app.
    /// - Throws: ``BootstrapResourceError`` when a resource is missing,
    ///   unreadable, malformed, or fails manifest validation.
    public static func load(bundle: Bundle = .main) throws -> BootstrapResources {
        let manifestData = try data(named: "manifest.json", bundle: bundle)
        let archive = try data(named: "bootstrap.tar.gz", bundle: bundle)
        return try load(archive: archive, manifestData: manifestData)
    }

    /// Parse `manifestData`, validate its structure, and return the pair.
    ///
    /// The manifest must use the supported schema, name a safe version and file
    /// list, and pin a 64-character hex SHA-256. The hash covers the
    /// decompressed tar archive, so `archive` is not hashed here; the native
    /// installer decompresses the gzip bytes and verifies the hash and file
    /// list before activating the version.
    ///
    /// - Throws: ``BootstrapResourceError`` when the manifest is malformed or
    ///   fails validation.
    public static func load(archive: Data, manifestData: Data) throws -> BootstrapResources {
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
        try validate(archiveSha256: manifest.archiveSha256)
        return BootstrapResources(
            manifest: manifest,
            manifestData: manifestData,
            archive: archive
        )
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

    /// Check that the manifest pins a 64-character hex SHA-256.
    private static func validate(archiveSha256 value: String) throws {
        let hexDigits = Set("0123456789abcdefABCDEF")
        guard value.count == 64, value.allSatisfy({ hexDigits.contains($0) }) else {
            throw BootstrapResourceError.malformedArchiveHash(value: value)
        }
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

    /// The hex SHA-256 of the decompressed tar archive.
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
        case .invalidVersion(let version):
            "The bootstrap version \(version) is not a safe directory name."
        case .invalidFilePath(let path):
            "The bootstrap manifest lists the invalid path \(path)."
        }
    }
}
