import Dispatch
import Foundation

/// A failure from the native guest files bridge.
public enum AnixGuestFilesError: Error, Equatable, Sendable, LocalizedError {
    /// The native `anix-ios` files bridge is not linked in this build.
    case unavailable

    /// The linked library ABI version does not match the committed C header.
    case abiMismatch(expected: UInt32, found: UInt32)

    /// The guest file request had an empty or invalid path or query.
    case invalidInput

    /// The guest root or path does not exist.
    case notFound

    /// The guest path exists but is not a directory.
    case notDirectory

    /// The guest path is a directory where a file was required.
    case isDirectory

    /// The guest file exceeds the maximum read size.
    case tooLarge

    /// The guest path escapes the guest root or cannot be accessed.
    case accessDenied

    /// The guest filesystem could not be read or the response is too large.
    case ioFailure

    /// The bridge returned an unknown status code.
    case unexpectedStatus(Int32)

    public var errorDescription: String? {
        switch self {
        case .unavailable:
            "The guest files bridge is not linked in this build."
        case .abiMismatch(let expected, let found):
            "The guest files bridge ABI does not match (expected \(expected), found \(found))."
        case .invalidInput:
            "The guest file request is invalid."
        case .notFound:
            "The guest path was not found."
        case .notDirectory:
            "The guest path is not a directory."
        case .isDirectory:
            "The guest path is a directory."
        case .tooLarge:
            "The guest file exceeds the 16 MiB read limit."
        case .accessDenied:
            "The guest path is outside the guest root or cannot be accessed."
        case .ioFailure:
            "The guest filesystem could not be read."
        case .unexpectedStatus(let status):
            "The guest files bridge returned status \(status)."
        }
    }

    /// Maps an `AnixStatus` raw value to a guest files error. Returns `nil` for 0.
    ///
    /// Status 20 (BufferTooSmall) is internal to `fetch`'s required-size
    /// buffer protocol; it maps to `.ioFailure` if it surfaces here.
    public static func from(status: Int32) -> AnixGuestFilesError? {
        switch status {
        case 0:
            nil
        case 3:
            .invalidInput
        case 5, 20:
            .ioFailure
        case 19:
            .notFound
        case 21:
            .accessDenied
        case 22:
            .notDirectory
        case 23:
            .isDirectory
        case 24:
            .tooLarge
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

#if ANIX_IOS_FFI
/// Runs guest files calls on a private serial background queue.
private final class AnixGuestFilesExecutor: @unchecked Sendable {
    static let shared = AnixGuestFilesExecutor()

    private static let maximumResponseBytes = 8 * 1024 * 1024

    private let queue = DispatchQueue(
        label: "moe.winona.anix.guest-files",
        qos: .userInitiated
    )

    func read(root: String, path: String) async throws -> Data {
        try await withCheckedThrowingContinuation {
            (continuation: CheckedContinuation<Data, any Error>) in
            queue.async {
                let result = Self.readSync(root: root, path: path)
                switch result {
                case .success(let data):
                    continuation.resume(returning: data)
                case .failure(let error):
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    func list(root: String, path: String) async throws -> Data {
        try await withCheckedThrowingContinuation {
            (continuation: CheckedContinuation<Data, any Error>) in
            queue.async {
                let result = Self.listSync(root: root, path: path)
                switch result {
                case .success(let data):
                    continuation.resume(returning: data)
                case .failure(let error):
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    func search(
        root: String,
        directory: String,
        query: String
    ) async throws -> Data {
        try await withCheckedThrowingContinuation {
            (continuation: CheckedContinuation<Data, any Error>) in
            queue.async {
                let result = Self.searchSync(
                    root: root,
                    directory: directory,
                    query: query
                )
                switch result {
                case .success(let data):
                    continuation.resume(returning: data)
                case .failure(let error):
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    private static func readSync(
        root: String,
        path: String
    ) -> Result<Data, AnixGuestFilesError> {
        root.withCString { rootPointer in
            path.withCString { pathPointer in
                fetch(limit: AnixGuestFiles.maximumFileBytes) { out, capacity, outLen in
                    anix_shim_files_read(
                        rootPointer,
                        pathPointer,
                        out,
                        capacity,
                        outLen
                    )
                }
            }
        }
    }

    private static func listSync(
        root: String,
        path: String
    ) -> Result<Data, AnixGuestFilesError> {
        root.withCString { rootPointer in
            path.withCString { pathPointer in
                fetch { out, capacity, outLen in
                    anix_shim_files_list(
                        rootPointer,
                        pathPointer,
                        out,
                        capacity,
                        outLen
                    )
                }
            }
        }
    }

    private static func searchSync(
        root: String,
        directory: String,
        query: String
    ) -> Result<Data, AnixGuestFilesError> {
        root.withCString { rootPointer in
            directory.withCString { directoryPointer in
                query.withCString { queryPointer in
                    fetch { out, capacity, outLen in
                        anix_shim_files_search(
                            rootPointer,
                            directoryPointer,
                            queryPointer,
                            out,
                            capacity,
                            outLen
                        )
                    }
                }
            }
        }
    }

    private static func fetch(
        limit: Int? = nil,
        _ call: (
            _ out: UnsafeMutablePointer<UInt8>?,
            _ capacity: Int,
            _ outLen: UnsafeMutablePointer<Int>
        ) -> Int32
    ) -> Result<Data, AnixGuestFilesError> {
        let maximumBytes = limit ?? Self.maximumResponseBytes
        var required = 0
        let initialStatus = call(nil, 0, &required)
        if initialStatus == 0 {
            return required == 0
                ? .success(Data())
                : .failure(.ioFailure)
        }
        guard initialStatus == 20 else {
            return .failure(error(for: initialStatus))
        }
        guard required > 0, required <= maximumBytes else {
            return .failure(.ioFailure)
        }

        for _ in 0..<3 {
            var buffer = [UInt8](repeating: 0, count: required)
            var actual = 0
            let status = buffer.withUnsafeMutableBufferPointer { pointer in
                call(pointer.baseAddress, pointer.count, &actual)
            }
            if status == 20 {
                guard actual > 0, actual <= maximumBytes else {
                    return .failure(.ioFailure)
                }
                required = actual
                continue
            }
            if status == 0 {
                guard actual <= buffer.count else {
                    return .failure(.ioFailure)
                }
                return .success(Data(buffer[0..<actual]))
            }
            return .failure(error(for: status))
        }
        return .failure(.ioFailure)
    }

    private static func error(for status: Int32) -> AnixGuestFilesError {
        AnixGuestFilesError.from(status: status)
            ?? .unexpectedStatus(status)
    }
}
#endif

/// Reads guest directory listings, search results, and files through the native
/// bridge.
public enum AnixGuestFiles {
    /// Maximum number of bytes returned by a single file read.
    public static let maximumFileBytes = 16 * 1024 * 1024

    /// Reads the contents of the guest file at `path` under the guest `root`.
    public static func read(root: String, path: String) async throws -> Data {
#if ANIX_IOS_FFI
        try checkABI()
        guard !root.isEmpty, !path.isEmpty else {
            throw AnixGuestFilesError.invalidInput
        }
        return try await AnixGuestFilesExecutor.shared.read(
            root: root,
            path: path
        )
#else
        throw AnixGuestFilesError.unavailable
#endif
    }

    /// Lists the entries of `path` under the guest `root`.
    public static func list(root: String, path: String) async throws -> Data {
#if ANIX_IOS_FFI
        try checkABI()
        guard !root.isEmpty, !path.isEmpty else {
            throw AnixGuestFilesError.invalidInput
        }
        return try await AnixGuestFilesExecutor.shared.list(
            root: root,
            path: path
        )
#else
        throw AnixGuestFilesError.unavailable
#endif
    }

    /// Searches for `query` under `directory` in the guest `root`.
    public static func search(
        root: String,
        directory: String,
        query: String
    ) async throws -> Data {
#if ANIX_IOS_FFI
        try checkABI()
        guard !root.isEmpty, !directory.isEmpty, !query.isEmpty else {
            throw AnixGuestFilesError.invalidInput
        }
        return try await AnixGuestFilesExecutor.shared.search(
            root: root,
            directory: directory,
            query: query
        )
#else
        throw AnixGuestFilesError.unavailable
#endif
    }

#if ANIX_IOS_FFI
    private static func checkABI() throws {
        let expected = anix_shim_expected_abi_version()
        let found = anix_shim_abi_version()
        guard found == expected else {
            throw AnixGuestFilesError.abiMismatch(
                expected: expected,
                found: found
            )
        }
    }
#endif
}
