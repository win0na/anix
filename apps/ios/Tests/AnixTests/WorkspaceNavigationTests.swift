#if DEBUG
import Testing
@testable import AnixShell

@Suite("Workspace navigation")
struct WorkspaceNavigationTests {
    @Test func nextAndPreviousWrapAround() {
        let first = Workspace(name: "Main")
        let second = Workspace(name: "Work")
        let third = Workspace(name: "Research")
        let workspaces = [first, second, third]

        #expect(
            WorkspaceNavigation.adjacentID(in: workspaces, activeID: first.id, offset: 1) == second.id
        )
        #expect(
            WorkspaceNavigation.adjacentID(in: workspaces, activeID: second.id, offset: 1) == third.id
        )
        #expect(
            WorkspaceNavigation.adjacentID(in: workspaces, activeID: third.id, offset: 1) == first.id
        )
        #expect(
            WorkspaceNavigation.adjacentID(in: workspaces, activeID: first.id, offset: -1) == third.id
        )
        #expect(
            WorkspaceNavigation.adjacentID(in: workspaces, activeID: third.id, offset: -1) == second.id
        )
    }

    @Test func oneWorkspaceHasNoAdjacentTarget() {
        let only = Workspace(name: "Main")

        #expect(
            WorkspaceNavigation.adjacentID(in: [only], activeID: only.id, offset: 1) == nil
        )
        #expect(
            WorkspaceNavigation.adjacentID(in: [only], activeID: only.id, offset: -1) == nil
        )
    }

    @Test func unknownActiveWorkspaceReturnsNil() {
        let first = Workspace(name: "Main")
        let second = Workspace(name: "Work")

        #expect(
            WorkspaceNavigation.adjacentID(in: [first, second], activeID: WorkspaceID(), offset: 1) == nil
        )
    }
}
#endif
