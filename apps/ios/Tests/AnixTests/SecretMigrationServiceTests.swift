#if DEBUG
import Foundation
import Testing
@testable import AnixShell

private actor TestSecretMigrationService: SecretMigrationServicing {
    let failureMessage: String?
    private(set) var requests: [SecretMigrationRequest] = []

    init(failureMessage: String? = nil) {
        self.failureMessage = failureMessage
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
