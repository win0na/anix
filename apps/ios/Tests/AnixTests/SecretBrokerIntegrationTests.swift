#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Secret broker integration")
struct SecretBrokerIntegrationTests {
    private let epoch = Date(timeIntervalSince1970: 1_800_000_000)

    private func makeModel() -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(now: epoch),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true
        )
    }

    private func request() -> BrokerAuthorizationRequest {
        BrokerAuthorizationRequest(
            action: .ageDecrypt,
            hostName: "aphone",
            callerPeer: "guest:root",
            arguments: ["file": "secrets/aphone.yaml"],
            reason: "Decrypt the host secret for activation"
        )
    }

    private func approval(
        for request: BrokerAuthorizationRequest,
        approved: Bool = true
    ) -> BrokerApproval {
        BrokerApproval(
            requestID: request.id,
            approved: approved,
            action: request.action,
            hostName: request.hostName,
            reason: request.reason,
            approvedAt: epoch
        )
    }

    @Test func approvedRequestIssuesSingleUseCapability() throws {
        let model = makeModel()
        let request = request()
        let capability = try model.authorizeBrokerRequest(
            request,
            approval: approval(for: request)
        ).get()

        #expect(model.brokerAuthorizer.activeTokenCount == 1)
        #expect(
            model.redeemBrokerCapability(capability.token, for: request) == .authorized
        )
        #expect(
            model.redeemBrokerCapability(capability.token, for: request) == .replayed
        )
        #expect(model.brokerAuthorizer.activeTokenCount == 0)
    }

    @Test func deniedAndUntrustedRequestsIssueNothing() {
        let model = makeModel()
        let request = request()

        #expect(
            model.authorizeBrokerRequest(request, approval: approval(for: request, approved: false))
                == .failure(.denied)
        )
        #expect(
            model.authorizeBrokerRequest(
                request,
                approval: approval(for: request),
                untrustedBuild: true
            ) == .failure(.brokerDisabled)
        )
        #expect(model.brokerAuthorizer.activeTokenCount == 0)
    }

    @Test func expiredAndRevokedCapabilitiesAreRefused() throws {
        let model = makeModel()
        let request = request()
        let capability = try model.authorizeBrokerRequest(
            request,
            approval: approval(for: request)
        ).get()

        #expect(
            model.redeemBrokerCapability(
                capability.token,
                for: request,
                at: epoch.addingTimeInterval(60)
            ) == .expired
        )
        model.revokeBrokerCapability(capability.token)
        #expect(model.redeemBrokerCapability(capability.token, for: request) == .invalid)
    }
}
#endif
