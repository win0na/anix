import Foundation

/// One action offered by the desktop command palette.
public enum CommandPaletteAction: Equatable, Hashable, Sendable {
    case showLauncher
    case openFiles
    case openTerminal
    case openHostHub
    case openQuickSettings
    case openSecrets
    case newWorkspace
    case switchWorkspace(WorkspaceID)
    case launchApp(String)
    case togglePin(String)
}

/// A searchable command palette row.
public struct CommandPaletteEntry: Identifiable, Equatable, Sendable {
    public let id: String
    public let title: String
    public let subtitle: String?
    public let systemImage: String
    public let keywords: [String]
    public let action: CommandPaletteAction

    public init(
        id: String,
        title: String,
        subtitle: String? = nil,
        systemImage: String,
        keywords: [String] = [],
        action: CommandPaletteAction
    ) {
        self.id = id
        self.title = title
        self.subtitle = subtitle
        self.systemImage = systemImage
        self.keywords = keywords
        self.action = action
    }
}

/// Builds and filters command palette entries without any view state.
public enum CommandPalette {
    public static func entries(
        apps: [AppDescriptor],
        workspaces: [Workspace],
        activeWorkspaceID: WorkspaceID?
    ) -> [CommandPaletteEntry] {
        var result: [CommandPaletteEntry] = [
            CommandPaletteEntry(
                id: "desktop.launcher",
                title: "Open Launcher",
                subtitle: "Desktop overview",
                systemImage: "square.grid.2x2",
                keywords: ["launcher", "desktop", "home", "overview"],
                action: .showLauncher
            ),
            CommandPaletteEntry(
                id: "files.open",
                title: "Files",
                subtitle: "Browse host files",
                systemImage: "folder",
                keywords: ["files", "browser", "explorer", "folders"],
                action: .openFiles
            ),
            CommandPaletteEntry(
                id: "terminal.open",
                title: "Terminal",
                subtitle: "Open terminal tabs",
                systemImage: "terminal",
                keywords: ["terminal", "shell", "console", "tabs", "ssh"],
                action: .openTerminal
            ),
            CommandPaletteEntry(
                id: "hosts.open",
                title: "Host Hub",
                subtitle: "Manage hosts and logs",
                systemImage: "server.rack",
                keywords: ["hosts", "hub", "servers", "logs", "doctor", "rebuild"],
                action: .openHostHub
            ),
            CommandPaletteEntry(
                id: "settings.open",
                title: "Quick Settings",
                subtitle: "Runtime and device controls",
                systemImage: "gearshape",
                keywords: ["settings", "quick", "runtime", "preferences", "controls"],
                action: .openQuickSettings
            ),
            CommandPaletteEntry(
                id: "secrets.open",
                title: "Secrets",
                subtitle: "Device age key and recovery code",
                systemImage: "key",
                keywords: ["secrets", "keys", "age", "recovery", "sops", "credentials"],
                action: .openSecrets
            ),
            CommandPaletteEntry(
                id: "workspace.new",
                title: "New Workspace",
                subtitle: "Create a workspace",
                systemImage: "plus.square",
                keywords: ["workspace", "new", "create", "desktop"],
                action: .newWorkspace
            ),
        ]

        for workspace in workspaces {
            result.append(CommandPaletteEntry(
                id: "workspace.\(workspace.id.rawValue.uuidString)",
                title: "Switch to \(workspace.name)",
                subtitle: workspace.id == activeWorkspaceID ? "Active workspace" : "Workspace",
                systemImage: "square.grid.2x2",
                keywords: ["workspace", "switch", workspace.name],
                action: .switchWorkspace(workspace.id)
            ))
        }

        for app in apps {
            result.append(CommandPaletteEntry(
                id: "app.launch.\(app.id)",
                title: "Launch \(app.name)",
                subtitle: app.isPinned ? "Pinned app" : "App",
                systemImage: app.systemImage,
                keywords: ["app", "launch", "open", app.id],
                action: .launchApp(app.id)
            ))
            result.append(CommandPaletteEntry(
                id: "app.pin.\(app.id)",
                title: app.isPinned ? "Unpin \(app.name) from Dock" : "Pin \(app.name) to Dock",
                subtitle: "App",
                systemImage: "pin",
                keywords: ["dock", "pin", "unpin", app.id],
                action: .togglePin(app.id)
            ))
        }

        return result
    }

    public static func filter(
        _ query: String,
        entries: [CommandPaletteEntry]
    ) -> [CommandPaletteEntry] {
        let tokens = query
            .split(whereSeparator: { $0.isWhitespace })
            .map { $0.lowercased() }
        guard !tokens.isEmpty else { return entries }

        return entries.filter { entry in
            let haystack = (
                [entry.title, entry.subtitle ?? ""] + entry.keywords
            )
            .joined(separator: " ")
            .lowercased()
            return tokens.allSatisfy { haystack.contains($0) }
        }
    }
}
