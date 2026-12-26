#if DEBUG
import Testing
@testable import AnixShell

@MainActor
@Suite("Secrets")
struct SecretsTests {
    private func makeModel(
        secrets: FixtureSecretsBroker = FixtureSecretsBroker(state: .present),
        biometrics: FixtureBiometricAuthorizer = FixtureBiometricAuthorizer(),
        biometricsEnabled: Bool = true
    ) -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: secrets,
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: biometrics,
            launchAtDesktop: true,
            biometricsEnabled: biometricsEnabled
        )
    }

    @Test func revealingTheRecoveryCodeRequiresBiometricsAndCanBeCleared() async {
        let biometrics = FixtureBiometricAuthorizer()
        let model = makeModel(biometrics: biometrics)
        await model.handleAppear()
        #expect(model.hasDeviceAgeKey)

        await model.revealRecoveryCode()

        #expect(model.isRecoveryCodeRevealed)
        #expect(model.recoveryCode?.payload == "anix-age:fixture-device-key")
        #expect(model.secretsError == nil)
        let requests = await biometrics.requests
        #expect(requests.count == 1)

        model.hideRecoveryCode()

        #expect(!model.isRecoveryCodeRevealed)
        #expect(model.recoveryCode == nil)
    }

    @Test func deniedBiometricsDoesNotRevealTheRecoveryCode() async {
        let biometrics = FixtureBiometricAuthorizer(allows: false)
        let model = makeModel(biometrics: biometrics)
        await model.handleAppear()

        await model.revealRecoveryCode()

        #expect(!model.isRecoveryCodeRevealed)
        #expect(model.recoveryCode == nil)
        #expect(model.secretsError != nil)
    }

    @Test func revealingAMissingKeyFailsBeforeAskingForBiometrics() async {
        let biometrics = FixtureBiometricAuthorizer()
        let model = makeModel(
            secrets: FixtureSecretsBroker(state: .missing),
            biometrics: biometrics
        )
        await model.handleAppear()
        #expect(!model.hasDeviceAgeKey)

        await model.revealRecoveryCode()

        #expect(!model.isRecoveryCodeRevealed)
        #expect(model.secretsError != nil)
        let requests = await biometrics.requests
        #expect(requests.isEmpty)
    }

    @Test func creatingTheDeviceKeyFromSettingsRevealsItOnce() async {
        let biometrics = FixtureBiometricAuthorizer()
        let model = makeModel(
            secrets: FixtureSecretsBroker(state: .missing),
            biometrics: biometrics
        )
        await model.handleAppear()

        await model.createDeviceAgeKey()

        #expect(model.hasDeviceAgeKey)
        #expect(model.isRecoveryCodeRevealed)
        #expect(model.recoveryCode?.payload == "anix-age:fixture-device-key")
        #expect(model.secretsError == nil)
        let requests = await biometrics.requests
        #expect(requests.count == 1)
    }

    @Test func disabledBiometricsRevealsWithoutAnAuthorizationRequest() async {
        let biometrics = FixtureBiometricAuthorizer(allows: false)
        let model = makeModel(biometrics: biometrics, biometricsEnabled: false)
        await model.handleAppear()

        await model.revealRecoveryCode()

        #expect(model.isRecoveryCodeRevealed)
        #expect(model.recoveryCode != nil)
        let requests = await biometrics.requests
        #expect(requests.isEmpty)
    }
}
#endif
