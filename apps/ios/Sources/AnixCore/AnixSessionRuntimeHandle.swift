import Dispatch
import Foundation

/// A failure from the native guest session handle.
public enum AnixSessionRuntimeError: Error, Equatable, Sendable, LocalizedError {
    /// The native `anix-ios` bridge is not linked in this build.
    case unavailable

    /// The linked runtime ABI version does not match the committed C header.
    case abiMismatch(expected: UInt32, found: UInt32)

    /// The `anix-ios` session API rejected creation with a raw status code.
    case createFailed(Int32)

    /// The `anix-ios` run API rejected a run slice with a raw status code.
    case runFailed(Int32)

    /// The session was created but no usable handle remains.
    case closed

    public var errorDescription: String? {
        switch self {
        case .unavailable:
            "The anix runtime is not linked in this build."
        case .abiMismatch(let expected, let found):
            "The runtime ABI version \(found) does not match the app's \(expected)."
        case .createFailed(let status):
            switch status {
            case 3:
                "The runtime rejected the guest root or executable path (status 3)."
            case 5:
                "The runtime could not read the guest root or executable (status 5)."
            case 6:
                "The runtime could not load the guest executable (status 6)."
            case 7:
                "The runtime panicked while creating the session (status 7)."
            default:
                "The runtime could not create a session (status \(status))."
            }
        case .runFailed(let status):
            "The guest runtime failed while running (status \(status))."
        case .closed:
            "The runtime session is closed."
        }
    }
}

/// Result of one `anix_session_run` instruction slice.
///
/// Values match `AnixRunOutcome` in `anix_ios.h`.
public enum AnixSessionRunOutcome: Int32, Sendable, Equatable {
    /// The guest is still running, possibly waiting for host input or audio.
    case running = 0
    /// The guest process exited.
    case exited = 1
    /// The slice used its instruction budget before the guest exited.
    case budgetExhausted = 2
}

/// A raw session pointer that crosses onto the slice execution queue.
private struct SessionPointer: @unchecked Sendable {
    let raw: UnsafeMutableRawPointer
}

/// Runs guest instruction slices on the process-wide serial background queue.
///
/// The Rust `AnixSession` mutex synchronizes concurrent audio FFI, while the
/// controller destroys the session only after every awaited slice returns.
private final class SessionSliceExecutor: @unchecked Sendable {
    static let shared = SessionSliceExecutor()

    private let queue = DispatchQueue(
        label: "moe.winona.anix.runtime-slices",
        qos: .userInitiated
    )

    func run(
        _ pointer: SessionPointer,
        budget: UInt64
    ) async throws -> AnixSessionRunOutcome {
        try await withCheckedThrowingContinuation {
            (continuation: CheckedContinuation<AnixSessionRunOutcome, any Error>) in
            queue.async {
                let result = Self.runSlice(pointer, budget: budget)
                switch result {
                case .success(let outcome):
                    continuation.resume(returning: outcome)
                case .failure(let error):
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    private static func runSlice(
        _ pointer: SessionPointer,
        budget: UInt64
    ) -> Result<AnixSessionRunOutcome, AnixSessionRuntimeError> {
#if ANIX_IOS_FFI
        var rawOutcome: Int32 = 0
        let status = anix_shim_session_run(pointer.raw, budget, &rawOutcome)
        guard status == 0 else {
            return .failure(.runFailed(status))
        }
        guard let outcome = AnixSessionRunOutcome(rawValue: rawOutcome) else {
            return .failure(.runFailed(rawOutcome))
        }
        return .success(outcome)
#else
        return .failure(.unavailable)
#endif
    }
}

/// Owns one native `AnixSession` handle for a guest runtime session.
///
/// Create the handle with ``create(rootURL:elfPath:)`` and release it with
/// ``destroy()``. Guest instruction slices passed to ``run(budget:)`` execute
/// on the shared serial background queue; the Rust `AnixSession` mutex
/// synchronizes them with concurrent audio FFI calls. The runtime controller
/// owns this lifecycle and calls `destroy()` only after awaited runs return.
/// The handle never frees the raw session from `deinit`, so destruction stays
/// on the main actor.
@MainActor
public final class AnixSessionRuntimeHandle {
    private var session: UnsafeMutableRawPointer?

    private init(session: UnsafeMutableRawPointer) {
        self.session = session
    }

    /// Creates a native session rooted at `rootURL` that runs `elfPath`.
    public static func create(
        rootURL: URL,
        elfPath: String
    ) throws -> AnixSessionRuntimeHandle {
#if ANIX_IOS_FFI
        let expectedABI = anix_shim_expected_abi_version()
        let foundABI = anix_shim_abi_version()
        guard foundABI == expectedABI else {
            throw AnixSessionRuntimeError.abiMismatch(
                expected: expectedABI,
                found: foundABI
            )
        }
        let rootPath = rootURL.path
        guard !rootPath.isEmpty, !elfPath.isEmpty else {
            throw AnixSessionRuntimeError.createFailed(3)
        }
        var status: Int32 = 0
        let session = rootPath.withCString { root in
            elfPath.withCString { elf in
                anix_shim_session_create(root, elf, &status)
            }
        }
        guard status == 0, let session else {
            if status != 0 {
                throw AnixSessionRuntimeError.createFailed(status)
            }
            throw AnixSessionRuntimeError.closed
        }
        return AnixSessionRuntimeHandle(session: session)
#else
        throw AnixSessionRuntimeError.unavailable
#endif
    }

    /// Builds the audio transport bound to this live session.
    public func makeAudioTransport() throws -> any AnixSessionAudioTransporting {
#if ANIX_IOS_FFI
        guard let session else {
            throw AnixSessionRuntimeError.closed
        }
        return AnixSessionAudioBridge(session: session)
#else
        throw AnixSessionRuntimeError.unavailable
#endif
    }

    /// Runs at most `budget` guest instructions off the main actor and reports
    /// what happened.
    ///
    /// The slice runs on the shared serial background queue. The Rust session
    /// mutex synchronizes concurrent audio FFI, so call ``destroy()`` only
    /// after this async call returns.
    public func run(budget: UInt64) async throws -> AnixSessionRunOutcome {
        guard let session else {
            throw AnixSessionRuntimeError.closed
        }
        let pointer = SessionPointer(raw: session)
        return try await SessionSliceExecutor.shared.run(pointer, budget: budget)
    }

    /// Destroys the native session exactly once. Repeated calls are no-ops.
    public func destroy() {
#if ANIX_IOS_FFI
        guard let session else { return }
        self.session = nil
        _ = anix_shim_session_destroy(session)
#else
        session = nil
#endif
    }
}
