#if DEBUG
import Testing
@testable import AnixShell

@MainActor
@Suite("SOPS recipients")
struct SopsRecipientsTests {
    private let keyQ = "age1" + String(repeating: "q", count: 58)
    private let keyP = "age1" + String(repeating: "p", count: 58)
    private let keyZ = "age1" + String(repeating: "z", count: 58)

    @Test func ageRecipientKeysRequirePrefixLengthAndBech32Characters() {
        #expect(AgeRecipientKey.isValid(keyQ))
        #expect(AgeRecipientKey.isValid(" \(keyQ)\n"))
        #expect(!AgeRecipientKey.isValid("age1short"))
        #expect(!AgeRecipientKey.isValid("age2" + String(repeating: "q", count: 58)))
        #expect(!AgeRecipientKey.isValid("age1" + String(repeating: "b", count: 58)))
    }

    @Test func rosterAddsOneRecipientPerHostAndRejectsDuplicates() throws {
        var roster = SopsRecipientRoster()

        let added = try roster.add(hostName: " aphone ", publicKey: " \(keyQ)\n")
        #expect(added.hostName == "aphone")
        #expect(added.publicKey == keyQ)

        expectError(.emptyHostName) {
            _ = try roster.add(hostName: " ", publicKey: keyP)
        }
        expectError(.invalidPublicKey) {
            _ = try roster.add(hostName: "awsl", publicKey: "age1bad")
        }
        expectError(.hostAlreadyEnrolled(hostName: "aphone")) {
            _ = try roster.add(hostName: "APHONE", publicKey: keyP)
        }

        _ = try roster.add(hostName: "awsl", publicKey: keyP)
        expectError(.duplicatePublicKey(hostName: "aphone")) {
            _ = try roster.add(hostName: "amac", publicKey: keyQ)
        }
    }

    @Test func rosterRotatesAndRefusesToRemoveTheLastRecipient() throws {
        var roster = SopsRecipientRoster(
            recipients: [SopsRecipient(hostName: "aphone", publicKey: keyQ)]
        )

        expectError(.cannotRemoveLastRecipient) {
            _ = try roster.remove(hostName: "aphone")
        }
        expectError(.hostNotEnrolled(hostName: "awsl")) {
            _ = try roster.rotate(hostName: "awsl", publicKey: keyP)
        }

        let rotated = try roster.rotate(hostName: "APHONE", publicKey: keyP)
        #expect(rotated.hostName == "aphone")
        #expect(rotated.publicKey == keyP)
        #expect(roster.recipients.count == 1)
        #expect(roster.recipient(forHost: "aphone")?.publicKey == keyP)

        _ = try roster.add(hostName: "awsl", publicKey: keyQ)
        expectError(.duplicatePublicKey(hostName: "aphone")) {
            _ = try roster.rotate(hostName: "awsl", publicKey: keyP)
        }

        let removed = try roster.remove(hostName: "awsl")
        #expect(removed.hostName == "awsl")
        #expect(roster.recipients.count == 1)
    }

    @Test func appModelLoadsAndMutatesRecipients() async {
        let existing = SopsRecipient(hostName: "aphone", publicKey: keyQ)
        let service = FixtureSopsRecipientService(recipients: [existing])
        let model = makeModel(service: service)
        await model.handleAppear()
        #expect(model.sopsRecipientList == [existing])
        #expect(model.sopsRecipientError == nil)

        await model.addSopsRecipient(hostName: "awsl", publicKey: keyP)
        #expect(model.sopsRecipientList.contains { $0.hostName == "awsl" && $0.publicKey == keyP })
        #expect(model.sopsRecipientError == nil)

        await model.rotateSopsRecipient(hostName: "awsl", publicKey: keyQ)
        #expect(model.sopsRecipientError != nil)

        await model.rotateSopsRecipient(hostName: "awsl", publicKey: keyZ)
        #expect(model.sopsRecipientList.first { $0.hostName == "awsl" }?.publicKey == keyZ)
        #expect(model.sopsRecipientError == nil)

        await model.removeSopsRecipient(hostName: "awsl")
        #expect(!model.sopsRecipientList.contains { $0.hostName == "awsl" })
        #expect(model.sopsRecipientError == nil)

        await model.removeSopsRecipient(hostName: "aphone")
        #expect(model.sopsRecipientError != nil)
        #expect(model.sopsRecipientList.count == 1)
    }

    @Test func appModelSurfacesLoadAndMutationFailures() async {
        let failingLoad = makeModel(
            service: FixtureSopsRecipientService(
                behavior: FixtureSopsRecipientBehavior(failsLoad: true)
            )
        )
        await failingLoad.refreshSopsRecipients()
        #expect(failingLoad.sopsRecipientError != nil)
        #expect(failingLoad.sopsRecipientList.isEmpty)

        let failingMutation = makeModel(
            service: FixtureSopsRecipientService(
                behavior: FixtureSopsRecipientBehavior(failsMutation: true)
            )
        )
        await failingMutation.refreshSopsRecipients()
        #expect(failingMutation.sopsRecipientError == nil)

        await failingMutation.addSopsRecipient(hostName: "awsl", publicKey: keyP)
        #expect(failingMutation.sopsRecipientError != nil)
        #expect(failingMutation.sopsRecipientList.isEmpty)
    }

    private func makeModel(service: FixtureSopsRecipientService) -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(state: .present),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true,
            sopsRecipients: service
        )
    }

    private func expectError(
        _ expected: SopsRecipientError,
        _ body: () throws -> Void
    ) {
        do {
            try body()
            Issue.record("Expected \(expected), but the call succeeded.")
        } catch let error as SopsRecipientError {
            #expect(error == expected)
        } catch {
            Issue.record("Unexpected error \(error).")
        }
    }
}
#endif
