import Foundation

/// A failure from the native bootstrap installer.
public enum AnixBootstrapInstallError: Error, Equatable, Sendable, LocalizedError {
    /// The native `anix-ios` bootstrap installer is not linked in this build.
    case unavailable

    /// The linked library ABI version does not match the committed C header.
    case abiMismatch(expected: UInt32, found: UInt32)

    /// The root path or input data was empty.
    case invalidInput

    /// The manifest is not valid JSON or failed validation.
    case manifestInvalid

    /// The archive is corrupt, exceeds its bound, or does not match the manifest.
    case archiveInvalid

    /// There is not enough free space for the bootstrap and its reserve.
    case noSpace

    /// The version is already installed with a different manifest.
    case versionConflict

    /// A filesystem operation during bootstrap install failed.
    case ioFailure

    /// The installer returned an unknown status code.
    case unexpectedStatus(Int32)

    public var errorDescription: String? {
        switch self {
        case .unavailable:
            "The bootstrap installer is not linked in this build."
        case .abiMismatch(let expected, let found):
            "The bootstrap ABI version \(found) does not match the app's \(expected)."
        case .invalidInput:
            "The bootstrap installer rejected the install inputs."
        case .manifestInvalid:
            "The bootstrap manifest is invalid."
        case .archiveInvalid:
            "The bootstrap archive is invalid or does not match the manifest."
        case .noSpace:
            "There is not enough free space to install the bootstrap."
        case .versionConflict:
            "The bootstrap version conflicts with an existing installation."
        case .ioFailure:
            "The bootstrap installer could not read or write files."
        case .unexpectedStatus(let status):
            "The bootstrap installer failed with status \(status)."
        }
    }

    /// Maps an `AnixStatus` raw value to an installer error. Returns `nil` for 0.
    public static func from(status: Int32) -> AnixBootstrapInstallError? {
        switch status {
        case 0:
            nil
        case 3:
            .invalidInput
        case 14:
            .manifestInvalid
        case 15:
            .archiveInvalid
        case 16:
            .noSpace
        case 17:
            .versionConflict
        case 18:
            .ioFailure
        default:
            .unexpectedStatus(status)
        }
    }

    /// Throws the mapped error when status is not 0.
    public static func check(_ status: Int32) throws {
        if let error = from(status: status) {
            throw error
        }
    }
}

/// Installs the sealed bootstrap archive through the `anix-ios` FFI.
public enum AnixBootstrapInstaller {
    /// Free space the installer must leave after extracting the archive.
    public static let reserveBytes: UInt64 = 64 * 1024 * 1024

    /// Verifies and activates the bootstrap in `rootURL`.
    ///
    /// The manifest pins the SHA-256 of the decompressed tar archive. The
    /// native installer decompresses `archiveGzip`, checks the hash and file
    /// list, extracts into a versioned directory, and switches the active
    /// pointer atomically.
    public static func install(
        rootURL: URL,
        manifestJSON: Data,
        archiveGzip: Data
    ) throws {
#if ANIX_IOS_FFI
        let expectedABI = anix_shim_expected_abi_version()
        let foundABI = anix_shim_abi_version()
        guard foundABI == expectedABI else {
            throw AnixBootstrapInstallError.abiMismatch(
                expected: expectedABI,
                found: foundABI
            )
        }
        let rootPath = rootURL.path
        guard !rootPath.isEmpty, !manifestJSON.isEmpty, !archiveGzip.isEmpty else {
            throw AnixBootstrapInstallError.invalidInput
        }
        let status: Int32 = rootPath.withCString { root in
            manifestJSON.withUnsafeBytes { manifestBuffer in
                archiveGzip.withUnsafeBytes { archiveBuffer in
                    anix_shim_bootstrap_install(
                        root,
                        manifestBuffer.bindMemory(to: UInt8.self).baseAddress,
                        manifestBuffer.count,
                        archiveBuffer.bindMemory(to: UInt8.self).baseAddress,
                        archiveBuffer.count,
                        reserveBytes
                    )
                }
            }
        }
        try AnixBootstrapInstallError.check(status)
#else
        throw AnixBootstrapInstallError.unavailable
#endif
    }
}
