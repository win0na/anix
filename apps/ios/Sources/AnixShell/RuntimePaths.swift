import Foundation

/// Locations for files the app persists under Application Support.
public enum AnixRuntimePaths {
    /// The app's private directory under Application Support.
    public static func applicationSupportRoot() -> URL {
        let base = FileManager.default.urls(
            for: .applicationSupportDirectory,
            in: .userDomainMask
        ).first ?? URL(
            fileURLWithPath: NSHomeDirectory(),
            isDirectory: true
        ).appendingPathComponent(
            "Library/Application Support",
            isDirectory: true
        )
        return base.appendingPathComponent("anix", isDirectory: true)
    }

    /// The active guest root installed by bootstrap.
    public static func bootstrapCurrentRoot() -> URL {
        applicationSupportRoot()
            .appendingPathComponent("bootstrap", isDirectory: true)
            .appendingPathComponent("current", isDirectory: true)
    }

    /// The persisted runtime settings file.
    public static func runtimeSettingsURL() -> URL {
        applicationSupportRoot()
            .appendingPathComponent("runtime-settings.json", isDirectory: false)
    }
}
