#if DEBUG
import Testing
@testable import AnixShell

@MainActor
@Suite("First-run wizard")
struct WizardTests {
    private func makeModel(
        configRepository: FixtureConfigRepositoryStore = FixtureConfigRepositoryStore(),
        biometrics: FixtureBiometricAuthorizer = FixtureBiometricAuthorizer(),
        deviceKind: DeviceKind = .pad
    ) -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: configRepository,
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: biometrics,
            deviceKind: deviceKind
        )
    }

    private func makeModelWithActiveRepository(
        biometrics: FixtureBiometricAuthorizer = FixtureBiometricAuthorizer()
    ) -> AppModel {
        makeModel(
            configRepository: FixtureConfigRepositoryStore(
                active: ConfigRepositorySummary(
                    displayName: "Fixture Config",
                    location: "fixture://config"
                )
            ),
            biometrics: biometrics
        )
    }

    // MARK: Host name validation

    @Test(arguments: ["aphone", "apad", "a1", "adevice", "averylongbutvalidhost"])
    func validHostNamesPass(_ name: String) {
        #expect(HostName.isValid(name))
    }

    @Test(arguments: ["", "phone", "Anix", "a-", "-a", "a-device", "a_device", "1phone"])
    func invalidHostNamesFail(_ name: String) {
        #expect(!HostName.isValid(name))
    }

    @Test func theReservedNameFails() {
        #expect(!HostName.isValid("anix"))
    }

    @Test func overlyLongHostNamesFail() {
        let name = "a" + String(repeating: "b", count: HostName.maximumLength)
        #expect(!HostName.isValid(name))
    }

    @Test func theDefaultHostNameMatchesTheDeviceKind() {
        #expect(makeModel(deviceKind: .phone).deviceHostName == "aphone")
        #expect(makeModel(deviceKind: .pad).deviceHostName == "apad")
    }

    // MARK: State machine

    @Test func theWizardWalksFromRepositoryToDesktop() async {
        let fixtures = FixtureContainer(arguments: ["-anixFixture", "-anixFixtureInventory"])
        let model = fixtures.makeModel()

        await model.prepare()
        #expect(model.wizardState == .active(.configRepository))

        await model.createConfigRepository(displayName: "Test Config")
        #expect(model.wizardState == .active(.deviceHostName))
        #expect(model.activeRepository?.displayName == "Test Config")

        model.deviceHostName = "aphone"
        model.confirmDeviceHostName()
        #expect(model.wizardState == .active(.deviceKey))
        #expect(model.hostNameError == nil)

        await model.generateDeviceAgeKey()
        #expect(model.hasDeviceAgeKey)
        #expect(model.recoveryCode?.payload == "anix-age:fixture-device-key")
        #expect(model.wizardState == .active(.deviceKey))
        #expect(model.bootstrapState == .idle)

        await model.confirmDeviceKey()
        #expect(model.recoveryCode == nil)
        #expect(!model.isRecoveryCodeRevealed)
        #expect(!model.isGeneratingDeviceAgeKey)
        #expect(model.bootstrapState == .complete)
        #expect(model.wizardState == .ready)

        await model.enterDesktop()
        #expect(model.launchPhase == .desktop)
        #expect(model.hosts.count == 3)
    }

    @Test func hidingRecoveryCodeKeepsKeyAndAllowsContinue() async {
        let model = makeModelWithActiveRepository()
        await model.prepare()
        model.confirmDeviceHostName()
        await model.generateDeviceAgeKey()
        #expect(model.isRecoveryCodeRevealed)
        #expect(model.recoveryCode != nil)

        model.hideRecoveryCode()

        #expect(!model.isRecoveryCodeRevealed)
        #expect(model.recoveryCode == nil)
        #expect(model.hasDeviceAgeKey)
        #expect(model.wizardState == .active(.deviceKey))

        await model.confirmDeviceKey()
        #expect(model.wizardState == .ready)
    }

    @Test func confirmDeviceKeyRequiresAnExistingKey() async {
        let model = makeModelWithActiveRepository()
        await model.prepare()
        model.confirmDeviceHostName()
        #expect(model.wizardState == .active(.deviceKey))

        await model.confirmDeviceKey()

        #expect(model.wizardState == .active(.deviceKey))
        #expect(model.wizardError == "Create the device age key before continuing.")
        #expect(model.bootstrapState == .idle)
    }

    @Test func cloningARepositoryAlsoAdvancesTheWizard() async {
        let model = makeModel()

        await model.cloneConfigRepository(remote: "https://example.com/anix-config.git")

        #expect(model.wizardState == .active(.deviceHostName))
        #expect(model.activeRepository?.remote == "https://example.com/anix-config.git")
    }

    @Test func anEmptyRepositoryNameStaysOnTheStep() async {
        let model = makeModel()
        await model.createConfigRepository(displayName: "   ")
        #expect(model.wizardState == .active(.configRepository))
        #expect(model.wizardError != nil)
    }

    @Test func anInvalidHostNameStaysOnTheStep() async {
        let model = makeModelWithActiveRepository()
        await model.prepare()
        #expect(model.wizardState == .active(.deviceHostName))

        model.deviceHostName = "phone"
        model.confirmDeviceHostName()

        #expect(model.wizardState == .active(.deviceHostName))
        #expect(model.hostNameError != nil)
    }

    @Test func deniedBiometricsKeepTheDeviceKeyStep() async {
        let model = makeModelWithActiveRepository(
            biometrics: FixtureBiometricAuthorizer(allows: false)
        )
        await model.prepare()
        model.confirmDeviceHostName()
        #expect(model.wizardState == .active(.deviceKey))

        await model.generateDeviceAgeKey()

        #expect(model.wizardState == .active(.deviceKey))
        #expect(!model.hasDeviceAgeKey)
        #expect(model.wizardError != nil)
    }

    @Test func prepareResumesAtTheHostNameStepWhenTheRepositoryExists() async {
        let model = makeModelWithActiveRepository()
        await model.prepare()
        #expect(model.wizardState == .active(.deviceHostName))
    }
}
#endif
