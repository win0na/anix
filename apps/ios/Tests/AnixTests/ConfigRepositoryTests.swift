#if DEBUG
import Testing
@testable import AnixShell

@MainActor
@Suite("Config repositories")
struct ConfigRepositoryTests {
    private let initial = ConfigRepositorySummary(
        id: "initial",
        displayName: "Initial",
        location: "fixture://config/initial"
    )

    private func makeModel(store: FixtureConfigRepositoryStore? = nil) -> (AppModel, FixtureConfigRepositoryStore) {
        let repositoryStore = store ?? FixtureConfigRepositoryStore(active: initial)
        let model = AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: repositoryStore,
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true
        )
        return (model, repositoryStore)
    }

    @Test func prepareLoadsTheAvailableRepositories() async {
        let (model, _) = makeModel()
        await model.handleAppear()
        #expect(model.activeRepository == initial)
        #expect(model.configRepositories == [initial])
    }

    @Test func creatingFromSettingsAddsAndActivatesARepository() async {
        let (model, _) = makeModel()
        await model.handleAppear()

        await model.createAdditionalConfigRepository(displayName: "Second")

        #expect(model.activeRepository?.displayName == "Second")
        #expect(model.configRepositories.count == 2)
        #expect(model.configRepositoryError == nil)
    }

    @Test func cloningFromSettingsStoresTheRemoteAndKeepsOthers() async {
        let (model, _) = makeModel()
        await model.handleAppear()

        await model.cloneAdditionalConfigRepository(remote: "https://example.com/anix-config.git")

        #expect(model.activeRepository?.remote == "https://example.com/anix-config.git")
        #expect(model.configRepositories.count == 2)
        #expect(model.configRepositories.contains { $0.id == initial.id })
    }

    @Test func switchingRepositoriesUpdatesTheActiveCheckout() async {
        let (model, _) = makeModel()
        await model.handleAppear()
        await model.createAdditionalConfigRepository(displayName: "Second")
        let second = model.activeRepository

        await model.selectConfigRepository(initial)

        #expect(model.activeRepository == initial)
        #expect(second?.id != model.activeRepository?.id)
    }

    @Test func emptyValuesKeepTheCurrentRepositoryAndReportAnError() async {
        let (model, _) = makeModel()
        await model.handleAppear()

        await model.createAdditionalConfigRepository(displayName: "  ")
        #expect(model.configRepositoryError == "Enter a repository name.")

        await model.cloneAdditionalConfigRepository(remote: "  ")
        #expect(model.configRepositoryError == "Enter a repository URL.")
        #expect(model.activeRepository == initial)
        #expect(model.configRepositories == [initial])
    }

    @Test func refreshingPicksUpRepositoryChanges() async {
        let (model, store) = makeModel()
        await model.handleAppear()
        _ = try? await store.createRepository(displayName: "External")

        await model.refreshConfigRepositories()

        #expect(model.configRepositories.contains { $0.displayName == "External" })
    }
}
#endif
PY
git status --short; rg -n 'configRepositories\.' apps/ios/Sources/AnixShell/AppModel.swift apps/ios/Sources | head -40