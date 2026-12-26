#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Secret broker approval")
struct SecretBrokerApprovalTests {
    private let epoch = Date(timeIntervalSince1970: 1_800_000_000)

    private func makeModel(
        biometrics: FixtureBiometricAuthorizer = FixtureBiometricAuthorizer(),
        biometricsEnabled: Bool = true
    ) -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(now: epoch),
            biometrics: biometrics,
            launchAtDesktop: true,
            biometricsEnabled: biometricsEnabled
        )
    }

    private func request(
        host: String = "aphone",
        action: BrokerAction = .ageDecrypt
    ) -> BrokerAuthorizationRequest {
        BrokerAuthorizationRequest(
            action: action,
            hostName: host,
            callerPeer: "guest:root",
            arguments: ["file": "secrets/aphone.yaml"],
            reason: "Decrypt the host secret for activation"
        )
    }

    @Test func biometricApprovalIssuesAndRedeemsCapability() async {
        let model = makeModel()
        let request = request()
        let issued = await model.approveBrokerRequest(request)

        #expect(issued != nil)
        #expect(model.brokerApprovalError == nil)
        #expect(model.brokerAuthorizer.activeTokenCount == 1)

        guard let capability = issued else { return }
        #expect(model.redeemBrokerCapability(capability.token, for: request) == .authorized)
        #expect(model.redeemBrokerCapability(capability.token, for: request) == .replayed)
        #expect(model.brokerAuthorizer.activeTokenCount == 0)
    }

    @Test func deniedBiometricsIssuesNothing() async {
        let model = makeModel(biometrics: FixtureBiometricAuthorizer(allows: false))
        let issued = await model.approveBrokerRequest(request())

        #expect(issued == nil)
        #expect(
            model.brokerApprovalError
                == "Biometric authorization is required to approve Decrypt age secret."
        )
        #expect(model.brokerAuthorizer.activeTokenCount == 0)
    }

    @Test func disabledBiometricsApprovesWithoutAuthorization() async {
        let model = makeModel(
            biometrics: FixtureBiometricAuthorizer(allows: false),
            biometricsEnabled: false
        )
        let request = request(action: .gitCommitSign)
        let issued = await model.approveBrokerRequest(request)

        #expect(issued != nil)
        #expect(model.brokerApprovalError == nil)
        #expect(model.brokerAuthorizer.activeTokenCount == 1)

        guard let capability = issued else { return }
        #expect(model.redeemBrokerCapability(capability.token, for: request) == .authorized)
    }

    @Test func untrustedBuildAndInvalidRequestReportErrors() async {
        let model = makeModel()
        let untrusted = await model.approveBrokerRequest(request(), untrustedBuild: true)

        #expect(untrusted == nil)
        #expect(
            model.brokerApprovalError
                == "The secret broker is unavailable for this runtime."
        )
        #expect(model.brokerAuthorizer.activeTokenCount == 0)

        let invalid = await model.approveBrokerRequest(request(host: ""))
        #expect(invalid == nil)
        #expect(model.brokerApprovalError == "The broker request has an invalid host name.")
        #expect(model.brokerAuthorizer.activeTokenCount == 0)
    }
}
#endif
