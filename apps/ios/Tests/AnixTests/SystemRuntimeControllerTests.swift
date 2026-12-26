#if DEBUG
import Foundation
import Testing
@testable import AnixShell

private func makeControllerTemporaryRoot() throws -> URL {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent(
            "anix-controller-tests-\(UUID().uuidString)",
            isDirectory: true
        )
    try FileManager.default.createDirectory(
        at: root,
        withIntermediateDirectories: true
    )
    return root
}

@MainActor
private final class RuntimeStateRecorder {
    private(set) var states: [RuntimeState] = []

    func record(_ state: RuntimeState) async {
        states.append(state)
    }
}

@MainActor
@Suite("System runtime controller")
struct SystemRuntimeControllerTests {
    @Test func missingRootThrowsUserlandNotInstalled() async {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent(
                "anix-missing-controller-root-\(UUID().uuidString)",
                isDirectory: true
            )
        let router = SessionAudioTransportRouter()
        let controller = SystemRuntimeController(router: router, rootURL: root)

        await #expect(
            throws: AnixServiceError(
                "The guest userland is not installed. Finish bootstrap before starting the runtime."
            )
        ) {
            try await controller.start()
        }

        let state = await controller.status()
        #expect(state == .stopped)
        #expect(controller.state == .stopped)
        #expect(!router.isAttached)
    }

    @Test func emptyRootStartThrowsServiceError() async throws {
        let root = try makeControllerTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: root)
        }
        let router = SessionAudioTransportRouter()
        let controller = SystemRuntimeController(router: router, rootURL: root)

        do {
            try await controller.start()
            Issue.record("Expected starting with an empty guest root to fail")
        } catch let error as AnixServiceError {
            #expect(!error.message.isEmpty)
        } catch {
            Issue.record("Expected AnixServiceError, got \(error)")
        }

        let state = await controller.status()
        #expect(state == .stopped)
        #expect(!router.isAttached)
    }

    @Test func stopResetAndBackgroundHooksAreSafeWithoutSession() async throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent(
                "anix-empty-controller-root-\(UUID().uuidString)",
                isDirectory: true
            )
        let router = SessionAudioTransportRouter()
        let controller = SystemRuntimeController(router: router, rootURL: root)

        try await controller.stop()
        try await controller.stop()
        try await controller.reset()
        await controller.prepareForBackground()
        await controller.resumeAfterBackground()

        let state = await controller.status()
        #expect(state == .stopped)
        #expect(controller.state == .stopped)
        #expect(!router.isAttached)
    }

#if ANIX_IOS_FFI || os(iOS)
    @Test func startRunsWriteExitGuestToStopped() async throws {
        let root = try makeControllerTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: root)
        }
        try RuntimeTestELF.install(root: root, image: RuntimeTestELF.writeExit())
        let router = SessionAudioTransportRouter()
        let controller = SystemRuntimeController(router: router, rootURL: root)
        let recorder = RuntimeStateRecorder()
        controller.onStateChange = { state in
            await recorder.record(state)
        }

        try await controller.start()
        #expect(controller.state == .running)
        #expect(router.isAttached)

        var reachedStopped = false
        for _ in 0..<200 {
            if controller.state == .stopped {
                reachedStopped = true
                break
            }
            try await Task.sleep(for: .milliseconds(5))
        }

        var recordedStopped = false
        for _ in 0..<200 {
            if recorder.states.contains(.stopped) {
                recordedStopped = true
                break
            }
            try await Task.sleep(for: .milliseconds(5))
        }

        #expect(reachedStopped)
        #expect(recordedStopped)
        let state = await controller.status()
        #expect(state == .stopped)
        #expect(!router.isAttached)
    }

    @Test func stopDestroysLoopingGuestAndDetachesRouter() async throws {
        let root = try makeControllerTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: root)
        }
        try RuntimeTestELF.install(root: root, image: RuntimeTestELF.loopForever())
        let router = SessionAudioTransportRouter()
        let controller = SystemRuntimeController(router: router, rootURL: root)
        let recorder = RuntimeStateRecorder()
        controller.onStateChange = { state in
            await recorder.record(state)
        }

        try await controller.start()
        #expect(controller.state == .running)
        #expect(router.isAttached)

        try await controller.stop()
        #expect(controller.state == .stopped)
        #expect(!router.isAttached)

        var recordedStopped = false
        for _ in 0..<200 {
            if recorder.states.contains(.stopped) {
                recordedStopped = true
                break
            }
            try await Task.sleep(for: .milliseconds(5))
        }
        #expect(recordedStopped)

        try await controller.stop()
        #expect(controller.state == .stopped)
        #expect(!router.isAttached)

        await controller.prepareForBackground()
        await controller.resumeAfterBackground()
        #expect(!router.isAttached)
    }

    @Test func resetDestroysRunningGuest() async throws {
        let root = try makeControllerTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: root)
        }
        try RuntimeTestELF.install(root: root, image: RuntimeTestELF.loopForever())
        let router = SessionAudioTransportRouter()
        let controller = SystemRuntimeController(router: router, rootURL: root)

        try await controller.start()
        #expect(controller.state == .running)
        #expect(router.isAttached)

        try await controller.reset()
        let state = await controller.status()
        #expect(state == .stopped)
        #expect(!router.isAttached)
    }

    @Test func startWhileStoppingWaitsAndStartsAfterStopCompletes() async throws {
        let root = try makeControllerTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: root)
        }
        try RuntimeTestELF.install(root: root, image: RuntimeTestELF.loopForever())
        let router = SessionAudioTransportRouter()
        let controller = SystemRuntimeController(router: router, rootURL: root)

        try await controller.start()
        #expect(controller.state == .running)
        #expect(router.isAttached)

        let stopTask = Task { @MainActor in
            try await controller.stop()
        }
        await Task.yield()
        let startTask = Task { @MainActor in
            try await controller.start()
        }
        try await stopTask.value
        try await startTask.value

        #expect(controller.state == .running)
        #expect(router.isAttached)

        try await controller.stop()
        #expect(controller.state == .stopped)
        #expect(!router.isAttached)
    }
#endif
}
#endif
