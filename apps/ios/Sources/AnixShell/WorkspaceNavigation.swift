import Foundation

/// Workspace ordering helpers shared by menu commands and tests.
public enum WorkspaceNavigation {
    /// The workspace `offset` steps from the active one, wrapping at either
    /// end. Returns `nil` when there is nowhere else to go.
    public static func adjacentID(
        in workspaces: [Workspace],
        activeID: WorkspaceID,
        offset: Int
    ) -> WorkspaceID? {
        guard workspaces.count > 1,
              let index = workspaces.firstIndex(where: { $0.id == activeID })
        else {
            return nil
        }
        let count = workspaces.count
        let target = ((index + offset) % count + count) % count
        let id = workspaces[target].id
        return id == activeID ? nil : id
    }
}
