import AnixShell
import AppIntents
import Foundation

/// Non-mutating App Intents that foreground the app on an existing surface.
/// Host mutations still go through the foreground confirmation sheets.
struct OpenHostInAnixIntent: AppIntent {
    static var title: LocalizedStringResource { "Open Host in anix" }
    static var description: IntentDescription {
        IntentDescription("Opens a host in the anix host manager.")
    }
    static var openAppWhenRun: Bool { true }

    @Parameter(title: "Host Name")
    var host: String

    init() {}

    init(host: String) {
        self.host = host
    }

    func perform() async throws -> some IntentResult {
        let name = host
        try await MainActor.run {
            try AppIntentRouter.shared.requestOpenHost(named: name)
        }
        return .result()
    }
}

struct OpenHostManagerInAnixIntent: AppIntent {
    static var title: LocalizedStringResource { "Open Host Manager in anix" }
    static var description: IntentDescription {
        IntentDescription("Opens the anix host manager.")
    }
    static var openAppWhenRun: Bool { true }

    func perform() async throws -> some IntentResult {
        await MainActor.run {
            AppIntentRouter.shared.request(.openHosts)
        }
        return .result()
    }
}

struct OpenFilesInAnixIntent: AppIntent {
    static var title: LocalizedStringResource { "Open Files in anix" }
    static var description: IntentDescription {
        IntentDescription("Opens the anix file browser.")
    }
    static var openAppWhenRun: Bool { true }

    func perform() async throws -> some IntentResult {
        await MainActor.run {
            AppIntentRouter.shared.request(.openFiles)
        }
        return .result()
    }
}

struct OpenTerminalInAnixIntent: AppIntent {
    static var title: LocalizedStringResource { "Open Terminal in anix" }
    static var description: IntentDescription {
        IntentDescription("Opens the anix terminal tabs.")
    }
    static var openAppWhenRun: Bool { true }

    func perform() async throws -> some IntentResult {
        await MainActor.run {
            AppIntentRouter.shared.request(.openTerminal)
        }
        return .result()
    }
}

struct OpenSecretsInAnixIntent: AppIntent {
    static var title: LocalizedStringResource { "Open Secrets in anix" }
    static var description: IntentDescription {
        IntentDescription("Opens the anix secrets surface.")
    }
    static var openAppWhenRun: Bool { true }

    func perform() async throws -> some IntentResult {
        await MainActor.run {
            AppIntentRouter.shared.request(.openSecrets)
        }
        return .result()
    }
}

struct OpenQuickSettingsInAnixIntent: AppIntent {
    static var title: LocalizedStringResource { "Open Quick Settings in anix" }
    static var description: IntentDescription {
        IntentDescription("Opens the anix quick settings.")
    }
    static var openAppWhenRun: Bool { true }

    func perform() async throws -> some IntentResult {
        await MainActor.run {
            AppIntentRouter.shared.request(.openQuickSettings)
        }
        return .result()
    }
}

struct OpenCommandPaletteInAnixIntent: AppIntent {
    static var title: LocalizedStringResource { "Open Command Palette in anix" }
    static var description: IntentDescription {
        IntentDescription("Opens the anix command palette.")
    }
    static var openAppWhenRun: Bool { true }

    func perform() async throws -> some IntentResult {
        await MainActor.run {
            AppIntentRouter.shared.request(.openCommandPalette)
        }
        return .result()
    }
}
