#if DEBUG
import AnixCore
import AnixShell
import Foundation
import Testing

private func float32LE(_ samples: [Float]) -> Data {
    var data = Data(capacity: samples.count * 4)
    for sample in samples {
        let bits = sample.bitPattern.littleEndian
        data.append(UInt8(truncatingIfNeeded: bits))
        data.append(UInt8(truncatingIfNeeded: bits >> 8))
        data.append(UInt8(truncatingIfNeeded: bits >> 16))
        data.append(UInt8(truncatingIfNeeded: bits >> 24))
    }
    return data
}

private func makeTemporaryRoot() throws -> URL {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent(
            "anix-handle-tests-\(UUID().uuidString)",
            isDirectory: true
        )
    try FileManager.default.createDirectory(
        at: root,
        withIntermediateDirectories: true
    )
    return root
}

@MainActor
@Suite("Anix session runtime handle")
struct AnixSessionRuntimeHandleTests {
    @Test func runtimeErrorsHaveReadableDescriptions() {
        let unavailable = AnixSessionRuntimeError.unavailable.errorDescription ?? ""
        let abi = AnixSessionRuntimeError.abiMismatch(
            expected: 4,
            found: 3
        ).errorDescription ?? ""
        let io = AnixSessionRuntimeError.createFailed(5).errorDescription ?? ""
        let load = AnixSessionRuntimeError.createFailed(6).errorDescription ?? ""
        let panic = AnixSessionRuntimeError.createFailed(7).errorDescription ?? ""
        let unexpected = AnixSessionRuntimeError.createFailed(42).errorDescription ?? ""
        let run = AnixSessionRuntimeError.runFailed(9).errorDescription ?? ""
        let closed = AnixSessionRuntimeError.closed.errorDescription ?? ""

        #expect(!unavailable.isEmpty)
        #expect(abi == "The runtime ABI version 3 does not match the app's 4.")
        #expect(io.contains("status 5"))
        #expect(load.contains("status 6"))
        #expect(panic.contains("status 7"))
        #expect(unexpected.contains("status 42"))
        #expect(run.contains("status 9"))
        #expect(!closed.isEmpty)
        #expect(AnixSessionRuntimeError.createFailed(42) == .createFailed(42))
        #expect(AnixSessionRuntimeError.createFailed(42) != .createFailed(43))
        #expect(AnixSessionRuntimeError.unavailable != .closed)
        #expect(AnixSessionRuntimeError.abiMismatch(expected: 1, found: 2) != .unavailable)
        #expect(AnixSessionRuntimeError.runFailed(1) != .runFailed(2))
    }

    // `ANIX_IOS_FFI` is set on the AnixCore target. Xcode's iOS test bundle
    // links that framework, while `swift test` on macOS excludes the C shim.
#if ANIX_IOS_FFI || os(iOS)
    @Test func createRejectsEmptyExecutablePath() {
        let root = URL(fileURLWithPath: "/tmp/anix-test-root", isDirectory: true)
        #expect(throws: AnixSessionRuntimeError.createFailed(3)) {
            _ = try AnixSessionRuntimeHandle.create(rootURL: root, elfPath: "")
        }
    }

    @Test func createReportsMissingRoot() {
        let root = URL(
            fileURLWithPath: "/tmp/anix-missing-root-\(UUID().uuidString)",
            isDirectory: true
        )
        do {
            _ = try AnixSessionRuntimeHandle.create(
                rootURL: root,
                elfPath: "/bin/anix"
            )
            Issue.record("Expected session creation to fail for a missing root")
        } catch let error as AnixSessionRuntimeError {
            guard case .createFailed(let status) = error else {
                Issue.record("Expected createFailed, got \(error)")
                return
            }
            #expect(status != 0)
        } catch {
            Issue.record("Unexpected error: \(error)")
        }
    }

    @Test func createReportsMissingExecutableInExistingRoot() throws {
        let root = try makeTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: root)
        }

        do {
            _ = try AnixSessionRuntimeHandle.create(
                rootURL: root,
                elfPath: "/bin/anix"
            )
            Issue.record("Expected session creation to fail for a missing ELF")
        } catch let error as AnixSessionRuntimeError {
            guard case .createFailed(let status) = error else {
                Issue.record("Expected createFailed, got \(error)")
                return
            }
            #expect(status != 0)
        } catch {
            Issue.record("Unexpected error: \(error)")
        }
    }

    @Test func runExitsForWriteExitImage() async throws {
        let root = try makeTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: root)
        }
        try RuntimeTestELF.install(root: root, image: RuntimeTestELF.writeExit())

        let handle = try AnixSessionRuntimeHandle.create(
            rootURL: root,
            elfPath: "/bin/anix"
        )
        defer { handle.destroy() }

        var outcome: AnixSessionRunOutcome = .running
        for _ in 0..<1000 {
            outcome = try await handle.run(budget: 10_000)
            if outcome == .exited {
                break
            }
        }
        #expect(outcome == .exited)
    }

    @Test func runSlicesDoNotRequireMainActorExecutionForLoopingGuest() async throws {
        let root = try makeTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: root)
        }
        try RuntimeTestELF.install(root: root, image: RuntimeTestELF.loopForever())

        let handle = try AnixSessionRuntimeHandle.create(
            rootURL: root,
            elfPath: "/bin/anix"
        )
        defer { handle.destroy() }

        let outcome = try await handle.run(budget: 50_000)
        #expect(outcome == .budgetExhausted)
    }

    @Test func runAndAudioTransportReachGuestDevice() async throws {
        let root = try makeTemporaryRoot()
        defer {
            try? FileManager.default.removeItem(at: root)
        }
        try RuntimeTestELF.install(root: root, image: RuntimeTestELF.audioWrite())

        let handle = try AnixSessionRuntimeHandle.create(
            rootURL: root,
            elfPath: "/bin/anix"
        )
        defer { handle.destroy() }
        let transport = try handle.makeAudioTransport()

        var outcome: AnixSessionRunOutcome = .running
        for _ in 0..<1000 {
            outcome = try await handle.run(budget: 10_000)
            if outcome == .exited {
                break
            }
        }
        #expect(outcome == .exited)

        let playback = try transport.readPlayback(maxBytes: 16)
        #expect(playback == float32LE([0.0, 0.5, -0.5, -1.0]))
        #expect(playback.count == 16)

        handle.destroy()
        handle.destroy()
        await #expect(throws: AnixSessionRuntimeError.closed) {
            _ = try await handle.run(budget: 10_000)
        }
        #expect(throws: AnixSessionRuntimeError.closed) {
            _ = try handle.makeAudioTransport()
        }
    }
#else
    @Test func createIsUnavailableWithoutNativeBridge() {
        let root = URL(
            fileURLWithPath: "/tmp/anix-missing-root-\(UUID().uuidString)",
            isDirectory: true
        )
        #expect(throws: AnixSessionRuntimeError.unavailable) {
            _ = try AnixSessionRuntimeHandle.create(
                rootURL: root,
                elfPath: "/bin/anix"
            )
        }
    }

    @Test func createIsUnavailableForEmptyExecutableWithoutNativeBridge() {
        let root = URL(fileURLWithPath: "/tmp/anix-test-root", isDirectory: true)
        #expect(throws: AnixSessionRuntimeError.unavailable) {
            _ = try AnixSessionRuntimeHandle.create(rootURL: root, elfPath: "")
        }
    }
#endif
}
#endif
