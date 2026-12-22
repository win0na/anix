#if DEBUG
import Testing
@testable import AnixShell

@MainActor
@Suite("Workspaces")
struct WorkspaceTests {
    private func makeModel() -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true
        )
    }

    @Test func switchingWorkspacesDismissesOldWindowsAndOpensNewOnes() throws {
        let model = makeModel()
        let firstWorkspace = model.activeWorkspaceID
        let firstWindow = try #require(model.launchWindow(appID: "editor", title: "Editor"))
        let secondWorkspace = model.createWorkspace(named: "Work")

        let toSecond = model.switchWorkspace(to: secondWorkspace)
        #expect(toSecond.dismiss == [firstWindow])
        #expect(toSecond.deactivate == [firstWindow])
        #expect(toSecond.open.isEmpty)
        #expect(model.activeWorkspaceID == secondWorkspace)
        #expect(model.window(firstWindow)?.isActive == false)

        let secondWindow = try #require(model.launchWindow(appID: "terminal", title: "Terminal"))
        let toFirst = model.switchWorkspace(to: firstWorkspace)
        #expect(toFirst.dismiss == [secondWindow])
        #expect(toFirst.open == [firstWindow])
        #expect(model.window(firstWindow)?.isActive == true)
        #expect(model.window(secondWindow)?.isActive == false)
    }

    @Test func switchingToTheActiveWorkspaceDoesNothing() {
        let model = makeModel()
        let activation = model.switchWorkspace(to: model.activeWorkspaceID)
        #expect(activation.isEmpty)
    }

    @Test func movingAWindowBetweenWorkspacesUpdatesSceneState() throws {
        let model = makeModel()
        let main = model.activeWorkspaceID
        let window = try #require(model.launchWindow(appID: "editor", title: "Editor"))
        let second = model.createWorkspace(named: "Work")

        let away = model.moveWindow(window, to: second)
        #expect(away.dismiss == [window])
        #expect(model.window(window)?.isActive == false)
        #expect(model.workspaces.first { $0.id == second }?.windows.map(\.id) == [window])

        let back = model.moveWindow(window, to: main)
        #expect(back.open == [window])
        #expect(model.window(window)?.isActive == true)
    }

    @Test func deletingTheActiveWorkspaceActivatesTheRemainingWorkspace() throws {
        let model = makeModel()
        let main = model.activeWorkspaceID
        let window = try #require(model.launchWindow(appID: "editor", title: "Editor"))
        let second = model.createWorkspace(named: "Work")
        _ = model.switchWorkspace(to: second)

        let activation = try #require(model.deleteWorkspace(second))

        #expect(model.workspaces.count == 1)
        #expect(model.activeWorkspaceID == main)
        #expect(activation.open == [window])
    }

    @Test func theLastWorkspaceCannotBeDeleted() {
        let model = makeModel()
        #expect(model.deleteWorkspace(model.activeWorkspaceID) == nil)
        #expect(model.workspaces.count == 1)
    }

    @Test func workspacesCanBeCreatedAndRenamed() throws {
        let model = makeModel()
        let id = model.createWorkspace(named: "  Research  ")
        #expect(model.workspaces.last?.name == "Research")

        model.renameWorkspace(id, to: "Reading")
        #expect(model.workspaces.last?.name == "Reading")
    }

    @Test func anUnknownRestoredWindowJoinsTheActiveWorkspace() {
        let model = makeModel()
        let restored = GuestWindowID()

        #expect(model.adoptRestoredWindow(restored))
        #expect(model.window(restored)?.title == "Restored Window")
        #expect(model.activeWorkspace?.windows.count == 1)
    }

    @Test func closingAWindowRemovesItFromItsWorkspace() throws {
        let model = makeModel()
        let window = try #require(model.launchWindow(appID: "editor", title: "Editor"))

        #expect(model.closeWindow(window))
        #expect(model.window(window) == nil)
        #expect(!model.closeWindow(window))
    }
}
#endif
