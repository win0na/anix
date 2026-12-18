import AnixShell
import SwiftUI

/// Shell actions published by the desktop scene to the app's menu bar.
struct ShellCommandActions {
    let showLauncher: () -> Void
    let openFiles: () -> Void
    let openTerminal: () -> Void
    let openHostHub: () -> Void
    let openQuickSettings: () -> Void
    let openSecrets: () -> Void
    let openCommandPalette: () -> Void
    let newWorkspace: () -> Void
    let nextWorkspace: () -> Void
    let previousWorkspace: () -> Void
}

private struct ShellCommandActionsKey: FocusedValueKey {
    typealias Value = ShellCommandActions
}

extension FocusedValues {
    var shellCommandActions: ShellCommandActions? {
        get { self[ShellCommandActionsKey.self] }
        set { self[ShellCommandActionsKey.self] = newValue }
    }
}

/// iPadOS menu bar commands and hardware-keyboard shortcuts for the shell.
///
/// The focused desktop scene publishes the handlers, so commands stay
/// disabled until a shell scene can receive them.
struct ShellCommands: Commands {
    @FocusedValue(\.shellCommandActions) private var actions

    var body: some Commands {
        CommandMenu("Shell") {
            Button("Show Launcher") { actions?.showLauncher() }
                .keyboardShortcut("l", modifiers: [.command, .shift])
                .disabled(actions == nil)
            Button("Files") { actions?.openFiles() }
                .keyboardShortcut("f", modifiers: [.command, .shift])
                .disabled(actions == nil)
            Button("Terminal") { actions?.openTerminal() }
                .keyboardShortcut("t", modifiers: [.command, .shift])
                .disabled(actions == nil)
            Button("Host Manager") { actions?.openHostHub() }
                .keyboardShortcut("h", modifiers: [.command, .shift])
                .disabled(actions == nil)
            Button("Quick Settings") { actions?.openQuickSettings() }
                .keyboardShortcut("s", modifiers: [.command, .shift])
                .disabled(actions == nil)
            Button("Secrets") { actions?.openSecrets() }
                .keyboardShortcut("e", modifiers: [.command, .shift])
                .disabled(actions == nil)
            Divider()
            Button("New Workspace") { actions?.newWorkspace() }
                .keyboardShortcut("n", modifiers: [.command, .option])
                .disabled(actions == nil)
            Button("Next Workspace") { actions?.nextWorkspace() }
                .keyboardShortcut("]", modifiers: [.command, .shift])
                .disabled(actions == nil)
            Button("Previous Workspace") { actions?.previousWorkspace() }
                .keyboardShortcut("[", modifiers: [.command, .shift])
                .disabled(actions == nil)
            Divider()
            Button("Command Palette…") { actions?.openCommandPalette() }
                .keyboardShortcut("k", modifiers: [.command])
                .disabled(actions == nil)
        }
    }
}
