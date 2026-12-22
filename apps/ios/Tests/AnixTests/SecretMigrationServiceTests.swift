#if DEBUG
import Foundation
import Testing
@testable import AnixShell

private actor TestSecretMigrationService: SecretMigrationServicing {
    let failureMessage: String?
    let pendingRequest: SecretMigrationRequest?
    let discoveryFailure: String?
    private(set) var requests: [SecretMigrationRequest] = []
    private(set) var pendingCalls = 0

    init(
        failureMessage: String? = nil,
        pendingRequest: SecretMigrationRequest? = nil,
        discoveryFailure: String? = nil
    ) {
        self.failureMessage = failureMessage
        self.pendingRequest = pendingRequest
        self.discoveryFailure = discoveryFailure
    }

    func pendingMigrationRequest() async throws -> SecretMigrationRequest? {
        pendingCalls += 1
        if let discoveryFailure {
            throw AnixServiceError(discoveryFailure)
        }
        return pendingRequest
    }

    func migrate(_ request: SecretMigrationRequest) async throws -> SecretMigrationReceipt {
        requests.append(request)
        let plan = try SecretMigrationPlanner.plan(request)
        if let failureMessage {
            throw AnixServiceError(failureMessage)
        }
        return SecretMigrationReceipt(
            plan: plan,
            writtenFiles: plan.files.map(\.repositoryPath),
            verifiedHosts: plan.files.map(\.hostName)
        )
    }
}

@MainActor
@Suite("Secret migration service")
struct SecretMigrationServiceTests {
    private func request() -> SecretMigrationRequest {
        SecretMigrationRequest(
            legacySharedRecipient: key("q"),
            hosts: [
                SecretMigrationHost(hostName: "awsl", recipientPublicKey: key("a")),
                SecretMigrationHost(hostName: "amac", recipientPublicKey: key("z")),
            ],
            legacySecrets: ["hcli-api-key", "tailscale-authkey"],
            usage: [
                "hcli-api-key": ["awsl", "amac"],
                "tailscale-authkey": ["awsl"],
            ]
        )
    }

    private func key(_ character: Character) -> String {
        "age1" + String(repeating: character, count: 58)
    }

    private func makeModel(
        secretMigration: any SecretMigrationServicing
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
            secretMigration: secretMigration
        )
    }

    @Test func migrateWritesVerifiedPerHostFiles() async {
        let service = TestSecretMigrationService()
        let model = makeModel(secretMigration: service)
        let request = request()

        let migrated = await model.migrateLegacySecrets(request)

        #expect(migrated)
        #expect(model.secretMigrationError == nil)
        #expect(
            model.secretMigrationReceipt?.writtenFiles
                == ["secrets/amac.yaml", "secrets/awsl.yaml"]
        )
        #expect(
            model.secretMigrationReceipt?.verifiedHosts
                == ["amac", "awsl"]
        )
        let requests = await service.requests
        #expect(requests == [request])
        #expect(model.auditTrail.events.count == 1)
        let event = model.auditTrail.events[0]
        #expect(event.action == .secretsMigrated)
        #expect(event.details["hosts"] == "amac,awsl")
        #expect(event.details["files"] == "2")
    }

    @Test func fixtureServiceReturnsReceiptAndClearsPendingRequest() async throws {
        let service = FixtureSecretMigrationService(pendingRequest: request())
        let pending = try await service.pendingMigrationRequest()
        #expect(pending == request())

        let receipt = try await service.migrate(request())
        let remaining = try await service.pendingMigrationRequest()

        #expect(receipt.writtenFiles == ["secrets/amac.yaml", "secrets/awsl.yaml"])
        #expect(receipt.verifiedHosts == ["amac", "awsl"])
        #expect(remaining == nil)
    }

    @Test func refreshLoadsPendingMigrationRequest() async {
        let pending = request()
        let service = TestSecretMigrationService(pendingRequest: pending)
        let model = makeModel(secretMigration: service)

        await model.refreshSecretMigrationRequest()

        let pendingCalls = await service.pendingCalls
        #expect(model.pendingSecretMigrationRequest == pending)
        #expect(model.secretMigrationDiscoveryError == nil)
        #expect(pendingCalls == 1)
    }

    @Test func refreshReportsDiscoveryFailureWithoutRequest() async {
        let service = TestSecretMigrationService(
            pendingRequest: request(),
            discoveryFailure: "The fixture could not scan legacy secrets."
        )
        let model = makeModel(secretMigration: service)

        await model.refreshSecretMigrationRequest()

        #expect(model.pendingSecretMigrationRequest == nil)
        let pendingCalls = await service.pendingCalls
        #expect(
            model.secretMigrationDiscoveryError
                == "The fixture could not scan legacy secrets."
        )
        #expect(pendingCalls == 1)
    }

    @Test func migrationClearsPendingRequestAfterSuccess() async {
        let service = TestSecretMigrationService(pendingRequest: request())
        let model = makeModel(secretMigration: service)
        await model.refreshSecretMigrationRequest()

        let migrated = await model.migrateLegacySecrets(request())

        #expect(migrated)
        #expect(model.pendingSecretMigrationRequest == nil)
        #expect(model.secretMigrationReceipt?.writtenFiles.count == 2)
    }

    @Test func failedRetryClearsPreviousReceipt() async {
        let service = TestSecretMigrationService()
        let model = makeModel(secretMigration: service)
        let first = await model.migrateLegacySecrets(request())
        #expect(first)
        #expect(model.secretMigrationReceipt != nil)

        let invalid = SecretMigrationRequest(
            legacySharedRecipient: key("z"),
            hosts: request().hosts,
            legacySecrets: request().legacySecrets,
            usage: request().usage
        )
        let migrated = await model.migrateLegacySecrets(invalid)

        #expect(!migrated)
        #expect(model.secretMigrationReceipt == nil)
        #expect(
            model.secretMigrationError
                == "The recipient for amac must be fresh, not the legacy shared recipient."
        )
    }

    @Test func invalidPlanReportsLocalizedErrorAndNoReceipt() async {
        var invalid = request()
        invalid = SecretMigrationRequest(
            legacySharedRecipient: invalid.legacySharedRecipient,
            hosts: invalid.hosts,
            legacySecrets: invalid.legacySecrets,
            usage: ["hcli-api-key": ["awsl", "ghost"]]
        )
        let service = TestSecretMigrationService()
        let model = makeModel(secretMigration: service)

        let migrated = await model.migrateLegacySecrets(invalid)

        #expect(!migrated)
        #expect(model.secretMigrationReceipt == nil)
        #expect(
            model.secretMigrationError
                == "The secret hcli-api-key names unknown host ghost."
        )
        let requests = await service.requests
        #expect(requests == [invalid])
        #expect(model.auditTrail.events.last?.action == .secretsMigrationFailed)
        #expect(
            model.auditTrail.events.last?.details["reason"]
                == "The secret hcli-api-key names unknown host ghost."
        )
    }

    @Test func backendFailurePreservesReceiptAndReportsError() async {
        let service = TestSecretMigrationService(
            failureMessage: "The fixture could not verify a migrated file."
        )
        let model = makeModel(secretMigration: service)

        let migrated = await model.migrateLegacySecrets(request())

        #expect(!migrated)
        #expect(model.secretMigrationReceipt == nil)
        #expect(
            model.secretMigrationError
                == "The fixture could not verify a migrated file."
        )
    }

    @Test func unavailableServiceReportsLinkError() async {
        let model = makeModel(secretMigration: UnavailableSecretMigrationService())

        let migrated = await model.migrateLegacySecrets(request())

        #expect(!migrated)
        #expect(model.secretMigrationReceipt == nil)
        #expect(
            model.secretMigrationError
                == "The secret migration service is not linked in this build."
        )
    }
}
#endif
