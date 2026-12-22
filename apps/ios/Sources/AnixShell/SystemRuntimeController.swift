import AnixCore
import Foundation

/// Owns the real `anix-ios` guest session and its guest audio transport.
///
/// The guest root is the active bootstrap installed at
/// `Application Support/anix/bootstrap/current`; the default executable is
/// `/bin/anix` inside that root. The controller owns the session lifecycle:
/// it creates the native handle, attaches its audio transport to the router,
/// runs instruction slices on the shared serial background queue, and
/// destroys the handle when the run ends or the runtime stops. It awaits the
/// run task before destroying the handle, so destruction stays on the main
/// actor and never races a live slice. The handle's `deinit` never destroys
/// the native session, so that ownership stays on the main actor.
@MainActor
public final class SystemRuntimeController: RuntimeControlling, RuntimeStateReporting {
    public let router: SessionAudioTransportRouter
    public let rootURL: URL
    public let elfPath: String
    public private(set) var state: RuntimeState = .stopped
    public var onStateChange: (@MainActor @Sendable (RuntimeState) async -> Void)?

    private var session: AnixSessionRuntimeHandle?
    private var runTask: Task<Void, Never>?
    private var isStopping = false
    private static let runSliceBudget: UInt64 = 20_000

    public init(
        router: SessionAudioTransportRouter,
        rootURL: URL = AnixRuntimePaths.bootstrapCurrentRoot(),
        elfPath: String = "/bin/anix"
    ) {
        self.router = router
        self.rootURL = rootURL
        self.elfPath = elfPath
    }

    public func start() async throws {
        while isStopping {
            do {
                try await Task.sleep(for: .milliseconds(1))
            } catch {
                throw AnixServiceError("The runtime could not start while stopping.")
            }
        }

        if session != nil {
            updateState(.running)
            if runTask == nil {
                startRunTask()
            }
            return
        }

        var isDirectory: ObjCBool = false
        let rootExists = FileManager.default.fileExists(
            atPath: rootURL.path,
            isDirectory: &isDirectory
        )
        guard rootExists, isDirectory.boolValue else {
            updateState(.stopped)
            throw AnixServiceError(
                "The guest userland is not installed. Finish bootstrap before starting the runtime."
            )
        }

        let handle: AnixSessionRuntimeHandle
        do {
            handle = try AnixSessionRuntimeHandle.create(
                rootURL: rootURL,
                elfPath: elfPath
            )
        } catch {
            router.detach()
            updateState(.stopped)
            throw Self.serviceError(from: error)
        }

        do {
            let transport = try handle.makeAudioTransport()
            router.attach(transport)
            session = handle
            updateState(.running)
            startRunTask()
        } catch {
            handle.destroy()
            router.detach()
            updateState(.stopped)
            throw Self.serviceError(from: error)
        }
    }

    public func stop() async throws {
        if isStopping {
            while isStopping {
                try? await Task.sleep(for: .milliseconds(1))
            }
            return
        }
        if session == nil, runTask == nil, state == .stopped {
            return
        }

        isStopping = true
        defer { isStopping = false }

        updateState(.stopping)
        let task = runTask
        runTask = nil
        task?.cancel()
        router.detach()
        if let task {
            await task.value
        }
        session?.destroy()
        session = nil
        updateState(.stopped)
    }

    public func reset() async throws {
        try await stop()
    }

    public func status() async -> RuntimeState {
        state
    }

    public func prepareForBackground() async {
        guard session != nil else { return }
        try? router.setSessionState(.suspended)
    }

    public func resumeAfterBackground() async {
        guard session != nil else { return }
        try? router.setSessionState(.active)
    }

    private func updateState(_ newState: RuntimeState) {
        guard state != newState else { return }
        state = newState
        if let handler = onStateChange {
            Task { @MainActor in
                await handler(newState)
            }
        }
    }

    private func startRunTask() {
        guard runTask == nil else { return }
        runTask = Task { @MainActor [weak self] in
            guard let self else { return }
            await self.runLoop()
        }
    }

    /// Runs guest slices on the shared serial background queue until exit or
    /// cancellation. Cancellation exits only after the awaited slice returns,
    /// so `stop()` never destroys a session with a call in flight.
    private func runLoop() async {
        while !Task.isCancelled {
            guard let session else { return }
            let outcome: AnixSessionRunOutcome
            do {
                outcome = try await session.run(budget: Self.runSliceBudget)
            } catch {
                guard !Task.isCancelled else { return }
                finishRun(error: error)
                return
            }
            switch outcome {
            case .running:
                do {
                    try await Task.sleep(for: .milliseconds(2))
                } catch {
                    return
                }
            case .budgetExhausted:
                await Task.yield()
            case .exited:
                guard !Task.isCancelled else { return }
                finishRun(error: nil)
                return
            }
        }
    }

    private func finishRun(error: (any Error)?) {
        runTask = nil
        router.detach()
        session?.destroy()
        session = nil
        if let error {
            updateState(.failed(Self.serviceError(from: error).message))
        } else {
            updateState(.stopped)
        }
    }

    private static func serviceError(from error: any Error) -> AnixServiceError {
        if let serviceError = error as? AnixServiceError {
            return serviceError
        }
        if let runtimeError = error as? AnixSessionRuntimeError {
            return AnixServiceError(
                runtimeError.errorDescription ?? "The runtime session failed."
            )
        }
        return AnixServiceError(error.localizedDescription)
    }
}
