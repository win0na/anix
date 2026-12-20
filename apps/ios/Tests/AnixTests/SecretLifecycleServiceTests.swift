#if DEBUG
import Foundation
import Testing
@testable import AnixShell

private actor TestSecretLifecycleService: SecretLifecycleServicing {
    let failureMessage: String?
    private(set) var plans: [SecretLifecyclePlan] = []

    init(failureMessage: String? = nil) {
        self.failureMessage = failureMessage
    }

    func apply(_ plan: SecretLifecyclePlan) async throws -> SecretLifecycleReceipt {
        plans.append(plan)
        if let failureMessage {
            throw AnixServiceError(failureMessage)
        }
        return SecretLifecycleReceipt(plan: plan, rewrittenFiles: plan.repositoryPaths)
    }
}

@MainActor
@Suite("Secret lifecycle service")
struct SecretLifecycleServiceTests {
    private func key(_ character: Character) -> String {
        "age1" + String(repeating: character, count: 58)
    }

    private func enrollmentPlan() throws -> SecretLifecyclePlan {
        try SecretLifecyclePlanner.planEnrollment(
            roster: SopsRecipientRoster(),
            hostName: "aphone",
            publicKey: key("q")
        )
    }

    private func makeModel(
        secretLifecycle: any SecretLifecycleServicing
    ) -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true,
            secretLifecycle: secretLifecycle
        )
    }

    @Test func applyStoresPlanAndRewrittenFiles() async throws {
        let service = TestSecretLifecycleService()
        let model = makeModel(secretLifecycle: service)
        let plan = try enrollmentPlan()

        let applied = await model.applySecretLifecycle(plan)
        let plans = await service.plans
        #expect(applied)
        #expect(model.secretLifecycleError == nil)
        #expect(model.secretLifecyclePlan == plan)
        #expect(model.secretLifecycleReceipt?.plan == plan)
        #expect(model.secretLifecycleReceipt?.rewrittenFiles == ["secrets/aphone.yaml"])
        #expect(model.sopsRecipientList == plan.roster.recipients)
        #expect(plans == [plan])
        #expect(model.auditTrail.events.count == 1)
        #expect(model.auditTrail.events.last?.action == .secretLifecycleApplied)
        #expect(model.auditTrail.events.last?.hostName == "aphone")
        #expect(model.auditTrail.events.last?.details["operation"] == "enrolled")
        #expect(model.auditTrail.events.last?.details["files"] == "1")
    }

    @Test func failureReportsLocalizedErrorAndKeepsNoReceipt() async throws {
        let service = TestSecretLifecycleService(
            failureMessage: "The fixture could not rewrite the secret file."
        )
        let model = makeModel(secretLifecycle: service)

        let applied = await model.applySecretLifecycle(try enrollmentPlan())
        let requests = await service.plans
        #expect(applied == false)
        #expect(model.secretLifecycleError == "The fixture could not rewrite the secret file.")
        #expect(model.secretLifecyclePlan == nil)
        #expect(model.secretLifecycleReceipt == nil)
        #expect(requests.count == 1)
        #expect(model.auditTrail.events.last?.action == .secretLifecycleFailed)
        #expect(
            model.auditTrail.events.last?.details["reason"]
                == "The fixture could not rewrite the secret file."
        )
    }

    @Test func unavailableServiceReportsLinkError() async throws {
        let model = makeModel(secretLifecycle: UnavailableSecretLifecycleService())

        let applied = await model.applySecretLifecycle(try enrollmentPlan())
        #expect(applied == false)
        #expect(
            model.secretLifecycleError
                == "The secret lifecycle service is not linked in this build."
        )
        #expect(model.secretLifecycleReceipt == nil)
    }

    @Test func fixtureLifecycleUpdatesRecipientStore() async throws {
        let store = FixtureSopsRecipientService()
        let service = FixtureSecretLifecycleService(recipients: store)
        let plan = try enrollmentPlan()

        let receipt = try await service.apply(plan)
        let recipients = try await store.recipients()

        #expect(receipt.rewrittenFiles == ["secrets/aphone.yaml"])
        #expect(recipients == plan.roster.recipients)
    }
}
#endif
