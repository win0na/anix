#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Host creation service")
struct HostCreationServiceTests {
    private func makeModel(
        hosts: [HostSummary] = [HostSummary(name: "aphone", kind: .ios, status: .online)],
        hostCreation: FixtureHostCreationService = FixtureHostCreationService()
    ) -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(hosts: hosts),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true,
            hostCreation: hostCreation
        )
    }

    private func defaults() throws -> HostCreationDefaults {
        var document = AccountDefaultsDocument()
        let date = Date(timeIntervalSince1970: 1_000)
        document.set(.string("wi"), for: .linuxLogin, at: date)
        document.set(.string("winona"), for: .macLogin, at: date)
        document.set(.string("~/Projects"), for: .projectsDir, at: date)
        document.set(.string("America/Los_Angeles"), for: .timeZone, at: date)
        document.set(.strings(["desktop", "work"]), for: .modules, at: date)
        document.set(.stringMap(["home": "secrets/aphone.yaml"]), for: .secretReferences, at: date)
        document.set(.bool(true), for: .tailscale, at: date)
        document.set(.bool(false), for: .rex, at: date)
        document.set(.bool(true), for: .cache, at: date)
        document.set(.strings(["builder-one"]), for: .remoteBuilders, at: date)
        return try HostCreationDefaults(accountDefaults: document)
    }

    @Test func createHostUsesSeedAppendsHostAndActivatesIt() async throws {
        let service = FixtureHostCreationService()
        let model = makeModel(hostCreation: service)
        await model.handleAppear()
        let defaults = try defaults()
        let expected = try HostCreationSeeder.seed(
            defaults: defaults,
            hostName: "anewbox",
            kind: .nixos,
            existingHostNames: ["aphone"]
        )

        let created = await model.createHost(
            defaults: defaults,
            hostName: " anewbox ",
            kind: .nixos
        )

        #expect(created)
        #expect(model.hosts.map(\.name) == ["aphone", "anewbox"])
        #expect(model.activeHostID == "anewbox")
        #expect(model.hostCreationError == nil)
        let seeds = await service.seeds
        #expect(seeds == [expected])
        #expect(expected.preferences.login == "wi")
        #expect(expected.preferences.tailscale == true)
        #expect(expected.preferences.rex == false)
        #expect(expected.secretReferences["home"] == "secrets/aphone.yaml")
    }

    @Test func createHostRejectsExistingAndReservedNamesBeforeCallingService() async throws {
        let service = FixtureHostCreationService()
        let model = makeModel(hostCreation: service)
        await model.handleAppear()

        let duplicate = await model.createHost(
            defaults: HostCreationDefaults(),
            hostName: "aphone",
            kind: .ios
        )
        #expect(!duplicate)
        #expect(model.hostCreationError != nil)
        #expect(model.activeHostID == "aphone")

        let reserved = await model.createHost(
            defaults: HostCreationDefaults(),
            hostName: "anix",
            kind: .nixos
        )
        #expect(!reserved)
        #expect(model.hostCreationError != nil)
        #expect(model.hosts.map(\.name) == ["aphone"])
        let seeds = await service.seeds
        #expect(seeds.isEmpty)
    }

    @Test func createHostSurfacesServiceFailureWithoutChangingHosts() async throws {
        let service = FixtureHostCreationService(failureMessage: "The fixture failed.")
        let model = makeModel(hostCreation: service)
        await model.handleAppear()

        let created = await model.createHost(
            defaults: HostCreationDefaults(),
            hostName: "anewbox",
            kind: .nixos
        )

        #expect(!created)
        #expect(model.hostCreationError == "The fixture failed.")
        #expect(model.hosts.map(\.name) == ["aphone"])
        #expect(model.activeHostID == "aphone")
    }

    @Test func darwinSeedUsesMacLogin() async throws {
        let service = FixtureHostCreationService()
        let model = makeModel(hostCreation: service)
        await model.handleAppear()

        let created = await model.createHost(
            defaults: try defaults(),
            hostName: "astudio",
            kind: .darwin
        )

        #expect(created)
        let seeds = await service.seeds
        #expect(seeds.first?.preferences.login == "winona")
    }
}
#endif
