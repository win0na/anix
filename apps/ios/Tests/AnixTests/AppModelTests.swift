#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("App model")
struct AppModelTests {
    private func makeModel(
        bootstrap: FixtureBootstrapService = FixtureBootstrapService(),
        inventory: FixtureHostInventory = FixtureHostInventory(),
        launchAtDesktop: Bool = false,
        deviceKind: DeviceKind = .pad
    ) -> (AppModel, FixtureRuntimeController) {
        let runtime = FixtureRuntimeController()
        let model = AppModel(
            runtime: runtime,
            bootstrap: bootstrap,
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: inventory,
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer(),
            deviceKind: deviceKind,
            launchAtDesktop: launchAtDesktop
        )
        return (model, runtime)
    }

    @Test func prepareStartsAtConfigRepositoryWhenNothingIsStored() async {
        let (model, _) = makeModel()
        await model.prepare()
        #expect(model.launchPhase == .wizard)
        #expect(model.wizardState == .active(.configRepository))
    }

    @Test func aFailedBootstrapCanBeRetried() async {
        let bootstrap = FixtureBootstrapService(failsFirstRun: true)
        let (model, _) = makeModel(bootstrap: bootstrap)

        await model.startBootstrap()
        guard case .failed = model.bootstrapState else {
            Issue.record("Expected the first bootstrap run to fail, got \(model.bootstrapState)")
            return
        }

        await model.retryBootstrap()
        #expect(model.bootstrapState == .complete)
        #expect(model.wizardState == .ready)

        let runs = await bootstrap.runCount
        #expect(runs == 2)
    }

    @Test func backgroundCheckpointsOnceWhenEverySceneIsBackground() async {
        let (model, runtime) = makeModel(launchAtDesktop: true)

        await model.updateScenePhase(.active, for: "desktop")
        await model.updateScenePhase(.active, for: "guest")
        await model.updateScenePhase(.background, for: "guest")
        var preparations = await runtime.backgroundPreparations
        #expect(preparations == 0)

        await model.updateScenePhase(.background, for: "desktop")
        preparations = await runtime.backgroundPreparations
        #expect(preparations == 1)
        #expect(model.fileLocksReleased)
        #expect(model.lastCheckpointAt != nil)

        await model.updateScenePhase(.background, for: "guest")
        preparations = await runtime.backgroundPreparations
        #expect(preparations == 1)

        await model.updateScenePhase(.active, for: "desktop")
        #expect(!model.fileLocksReleased)

        await model.updateScenePhase(.background, for: "desktop")
        preparations = await runtime.backgroundPreparations
        #expect(preparations == 2)
    }

    @Test func disconnectingTheLastSceneReleasesTheRuntime() async {
        let (model, runtime) = makeModel(launchAtDesktop: true)
        await model.updateScenePhase(.active, for: "desktop")
        await model.sceneDidDisconnect("desktop")
        let preparations = await runtime.backgroundPreparations
        #expect(preparations == 1)
    }

    @Test func desktopAppearanceLoadsHostsAndRuntime() async {
        let hosts = [HostSummary(name: "aphone", kind: .ios, status: .online)]
        let (model, _) = makeModel(
            inventory: FixtureHostInventory(hosts: hosts),
            launchAtDesktop: true
        )

        await model.handleAppear()

        #expect(model.hosts == hosts)
        #expect(model.hostsState == .loaded)
        #expect(model.runtimeState == .running)
        #expect(model.activeHost?.name == "aphone")
    }

    @Test func resettingTheRuntimeStopsEveryWindow() async throws {
        let (model, _) = makeModel(launchAtDesktop: true)
        let window = try #require(model.launchWindow(appID: "editor", title: "Editor"))

        let stopped = await model.resetRuntime()

        #expect(stopped == [window])
        #expect(model.window(window)?.isRunning == false)
        #expect(model.window(window)?.isActive == false)
    }
}
#endif
