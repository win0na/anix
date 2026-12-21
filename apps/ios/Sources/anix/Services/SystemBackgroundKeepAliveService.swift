#if os(iOS)
@preconcurrency import BackgroundTasks
import AnixShell
import Foundation

/// Wraps a non-Sendable background task so it can cross the launch handler's
/// concurrency boundary into the main actor.
private nonisolated final class BackgroundContinuedTaskBox: @unchecked Sendable {
    let task: BGContinuedProcessingTask

    init(_ task: BGContinuedProcessingTask) {
        self.task = task
    }
}

/// Runs a BGContinuedProcessingTask while the guest runtime is allowed to keep
/// running in the background.
@MainActor
final class SystemBackgroundKeepAliveService: BackgroundKeepAliveServicing {
    static let shared = SystemBackgroundKeepAliveService()
    static let identifier = "moe.winona.anix.continuedProcessing.runtime"

    private var handler: (@MainActor @Sendable (BackgroundKeepAliveEvent) async -> Void)?
    private var registrationAttempted = false
    private var isRegistered = false
    private var activeTask: BGContinuedProcessingTask?
    private var hasStarted = false
    private var pendingStopSuccess: Bool?

    private init() {}

    func setEventHandler(
        _ handler: (@MainActor @Sendable (BackgroundKeepAliveEvent) async -> Void)?
    ) {
        self.handler = handler
    }

    /// Registers the continued-processing task identifier once, before the app
    /// finishes launching.
    func register() {
        guard !registrationAttempted else { return }
        registrationAttempted = true
        isRegistered = BGTaskScheduler.shared.register(
            forTaskWithIdentifier: Self.identifier,
            using: nil,
            launchHandler: makeLaunchHandler()
        )
    }

    func start(title: String, subtitle: String) async throws {
        register()
        guard isRegistered else {
            throw AnixServiceError(
                "Background keepalive is unavailable because task registration failed."
            )
        }
        guard !hasStarted, activeTask == nil else { return }

        let request = BGContinuedProcessingTaskRequest(
            identifier: Self.identifier,
            title: title,
            subtitle: subtitle
        )
        request.strategy = .fail
        hasStarted = true
        pendingStopSuccess = nil
        do {
            try await BGTaskScheduler.shared.submitTaskRequest(request)
        } catch {
            hasStarted = false
            pendingStopSuccess = nil
            throw error
        }
    }

    func stop(success: Bool) async {
        if let task = activeTask {
            activeTask = nil
            hasStarted = false
            pendingStopSuccess = nil
            task.setTaskCompleted(success: success)
            return
        }
        if hasStarted {
            hasStarted = false
            pendingStopSuccess = success
        }
    }

    private func makeLaunchHandler() -> @Sendable (BGTask) -> Void {
        { [weak self] task in
            guard let continued = task as? BGContinuedProcessingTask else {
                task.setTaskCompleted(success: false)
                return
            }
            let box = BackgroundContinuedTaskBox(continued)
            Task { @MainActor in
                await self?.handleLaunch(box)
            }
        }
    }

    private func makeExpirationHandler(
        for box: BackgroundContinuedTaskBox
    ) -> @Sendable () -> Void {
        { [weak self] in
            Task { @MainActor in
                await self?.handleExpiration(box)
            }
        }
    }

    private func handleLaunch(_ box: BackgroundContinuedTaskBox) async {
        let task = box.task
        if let stopSuccess = pendingStopSuccess {
            pendingStopSuccess = nil
            hasStarted = false
            task.setTaskCompleted(success: stopSuccess)
            return
        }
        guard hasStarted else {
            task.setTaskCompleted(success: false)
            return
        }
        activeTask = task
        task.expirationHandler = makeExpirationHandler(for: box)
    }

    private func handleExpiration(_ box: BackgroundContinuedTaskBox) async {
        let task = box.task
        activeTask = nil
        hasStarted = false
        pendingStopSuccess = nil
        if let handler {
            await handler(.expired)
        }
        task.setTaskCompleted(success: false)
    }
}
#endif
