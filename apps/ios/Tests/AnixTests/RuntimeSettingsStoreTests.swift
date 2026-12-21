#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@Suite("System runtime settings store")
struct RuntimeSettingsStoreTests {
    private func makeSettingsURL() throws -> (directory: URL, fileURL: URL) {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent(
                "anix-settings-store-tests-\(UUID().uuidString)",
                isDirectory: true
            )
        try FileManager.default.createDirectory(
            at: directory,
            withIntermediateDirectories: true
        )
        return (
            directory,
            directory.appendingPathComponent(
                "runtime-settings.json",
                isDirectory: false
            )
        )
    }

    @Test func missingFileLoadsDefaults() async throws {
        let (directory, fileURL) = try makeSettingsURL()
        defer {
            try? FileManager.default.removeItem(at: directory)
        }
        let service = SystemRuntimeSettingsService(fileURL: fileURL)

        let loaded = try await service.loadSettings()

        #expect(loaded == .defaults)
        #expect(!FileManager.default.fileExists(atPath: fileURL.path))
    }

    @Test func saveCreatesDirectoriesAndRoundTripsSettings() async throws {
        let (directory, _) = try makeSettingsURL()
        defer {
            try? FileManager.default.removeItem(at: directory)
        }
        let fileURL = directory
            .appendingPathComponent("nested", isDirectory: true)
            .appendingPathComponent("deeper", isDirectory: true)
            .appendingPathComponent("runtime-settings.json", isDirectory: false)
        let service = SystemRuntimeSettingsService(fileURL: fileURL)
        let settings = RuntimeSettings(
            guestMemoryMB: 8192,
            guestCPUCount: 4,
            gpuBackend: .venus,
            enableJIT: true,
            audioPlaybackEnabled: false,
            audioCaptureEnabled: true,
            keepAliveMode: .optInAudio
        )

        try await service.saveSettings(settings)

        #expect(FileManager.default.fileExists(atPath: fileURL.path))
        let loaded = try await service.loadSettings()
        #expect(loaded == settings)
    }

    @Test func saveOverwritesExistingSettings() async throws {
        let (directory, fileURL) = try makeSettingsURL()
        defer {
            try? FileManager.default.removeItem(at: directory)
        }
        let service = SystemRuntimeSettingsService(fileURL: fileURL)
        let first = RuntimeSettings(guestMemoryMB: 2048)
        let second = RuntimeSettings(
            guestMemoryMB: 4096,
            audioPlaybackEnabled: false,
            audioCaptureEnabled: true
        )

        try await service.saveSettings(first)
        try await service.saveSettings(second)

        let loaded = try await service.loadSettings()
        #expect(loaded == second)
    }

    @Test func resetWritesAndReturnsDefaults() async throws {
        let (directory, fileURL) = try makeSettingsURL()
        defer {
            try? FileManager.default.removeItem(at: directory)
        }
        let service = SystemRuntimeSettingsService(fileURL: fileURL)
        let custom = RuntimeSettings(
            guestMemoryMB: 8192,
            guestCPUCount: 4,
            audioPlaybackEnabled: false,
            audioCaptureEnabled: true
        )
        try await service.saveSettings(custom)

        let reset = try await service.resetSettings()

        #expect(reset == .defaults)
        let loaded = try await service.loadSettings()
        #expect(loaded == .defaults)
    }

    @Test func corruptFileThrowsInsteadOfResetting() async throws {
        let (directory, fileURL) = try makeSettingsURL()
        defer {
            try? FileManager.default.removeItem(at: directory)
        }
        try Data("{not valid runtime settings".utf8).write(
            to: fileURL,
            options: .atomic
        )
        let service = SystemRuntimeSettingsService(fileURL: fileURL)

        do {
            _ = try await service.loadSettings()
            Issue.record("Expected corrupt settings JSON to fail decoding")
        } catch is DecodingError {
            // Expected.
        } catch {
            Issue.record("Expected DecodingError, got \(error)")
        }

        #expect(FileManager.default.fileExists(atPath: fileURL.path))
        let contents = try Data(contentsOf: fileURL)
        #expect(contents == Data("{not valid runtime settings".utf8))
    }
}
#endif
