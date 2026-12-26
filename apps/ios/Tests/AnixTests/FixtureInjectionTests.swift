#if DEBUG
import Testing
@testable import AnixShell

@MainActor
@Suite("Fixture launch arguments")
struct FixtureInjectionTests {
    @Test func launchArgumentsParse() {
        let options = LaunchOptions(arguments: [
            "anix",
            "-anixFixture",
            "-anixSkipBootstrap",
            "-anixFixtureInventory",
            "-anixDisableBiometrics",
            "-anixDisableNetwork",
        ])

        #expect(options.fixture)
        #expect(options.skipBootstrap)
        #expect(options.fixtureInventory)
        #expect(options.disableBiometrics)
        #expect(options.disableNetwork)
        #expect(options.useFixtures)
    }

    @Test func noArgumentsMeansNoFixtures() {
        #expect(!LaunchOptions(arguments: ["anix"]).useFixtures)
    }

    @Test func anyFixtureArgumentSelectsTheContainer() {
        #expect(LaunchOptions(arguments: ["anix", "-anixSkipBootstrap"]).useFixtures)
        #expect(LaunchOptions(arguments: ["anix", "-anixDisableNetwork"]).useFixtures)
    }

    @Test func skipBootstrapStartsOnTheDesktop() async {
        let fixtures = FixtureContainer(arguments: ["-anixFixture", "-anixSkipBootstrap"])
        let model = fixtures.makeModel()

        #expect(model.launchPhase == .desktop)

        await model.handleAppear()
        #expect(model.activeRepository != nil)
        #expect(model.hasDeviceAgeKey)
        #expect(model.hosts.isEmpty)
    }

    @Test func fixtureInventoryLoadsHosts() async {
        let fixtures = FixtureContainer(
            arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        )
        let model = fixtures.makeModel()

        await model.handleAppear()

        #expect(model.hosts.count == 3)
        #expect(model.activeHost != nil)
    }

    @Test func disablingNetworkMarksHostsOffline() async {
        let fixtures = FixtureContainer(arguments: [
            "-anixFixture",
            "-anixSkipBootstrap",
            "-anixFixtureInventory",
            "-anixDisableNetwork",
        ])
        let model = fixtures.makeModel()

        await model.handleAppear()

        #expect(!model.systemStatus.networkAvailable)
        #expect(model.hosts.allSatisfy { $0.status == .offline })
    }

    @Test func disablingBiometricsSkipsTheAuthorizationPrompt() async {
        let fixtures = FixtureContainer(arguments: ["-anixFixture", "-anixDisableBiometrics"])
        let model = fixtures.makeModel()

        #expect(!model.biometricsEnabled)

        await model.createConfigRepository(displayName: "Fixture")
        model.confirmDeviceHostName()
        await model.generateDeviceAgeKey()

        #expect(model.hasDeviceAgeKey)
        let requests = await fixtures.biometrics.requests
        #expect(requests.isEmpty)
    }

    @Test func enabledBiometricsRequestsAuthorization() async {
        let fixtures = FixtureContainer(arguments: ["-anixFixture"])
        let model = fixtures.makeModel()

        await model.createConfigRepository(displayName: "Fixture")
        model.confirmDeviceHostName()
        await model.generateDeviceAgeKey()

        let requests = await fixtures.biometrics.requests
        #expect(requests.count == 1)
    }
}
#endif
