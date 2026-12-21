import Foundation

/// Stores the guest runtime settings as JSON under Application Support.
///
/// Missing files load as ``RuntimeSettings/defaults``. A corrupt file is
/// reported as an error instead of being silently replaced.
public struct SystemRuntimeSettingsService: RuntimeSettingsServicing {
    private let fileURL: URL

    public init(fileURL: URL = AnixRuntimePaths.runtimeSettingsURL()) {
        self.fileURL = fileURL
    }

    public func loadSettings() async throws -> RuntimeSettings {
        guard FileManager.default.fileExists(atPath: fileURL.path) else {
            return .defaults
        }
        let data = try Data(contentsOf: fileURL)
        return try JSONDecoder().decode(RuntimeSettings.self, from: data)
    }

    public func saveSettings(_ settings: RuntimeSettings) async throws {
        let directory = fileURL.deletingLastPathComponent()
        try FileManager.default.createDirectory(
            at: directory,
            withIntermediateDirectories: true,
            attributes: nil
        )
        let data = try JSONEncoder().encode(settings)
        try data.write(to: fileURL, options: .atomic)
    }

    public func resetSettings() async throws -> RuntimeSettings {
        let defaults = RuntimeSettings.defaults
        try await saveSettings(defaults)
        return defaults
    }
}
