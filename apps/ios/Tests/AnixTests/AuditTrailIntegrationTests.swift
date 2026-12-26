#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Audit trail integration")
struct AuditTrailIntegrationTests {
    private let keyP = "age1" + String(repeating: "p", count: 58)
    private let keyQ = "age1" + String(repeating: "q", count: 58)
    private let keyZ = "age1" + String(repeating: "z", count: 58)

    @Test func appActionsAppendRedactedAuditEvents() async throws {
        let repository = ConfigRepositorySummary(
            id: "initial",
            displayName: "Initial",
            location: "fixture://config/initial"
        )
        let store = FixtureConfigRepositoryStore(active: repository)
        let sops = FixtureSopsRecipientService(
            recipients: [SopsRecipient(hostName: "aphone", publicKey: keyQ)]
        )
        let model = AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(state: .present),
            configRepository: store,
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true,
            sopsRecipients: sops
        )
        await model.handleAppear()

        await model.revealRecoveryCode()
        await model.addSopsRecipient(hostName: "awsl", publicKey: keyP)
        await model.rotateSopsRecipient(hostName: "AWSL", publicKey: keyZ)
        await model.removeSopsRecipient(hostName: "awsl")

        let second = try await store.createRepository(displayName: "Second")
        await model.selectConfigRepository(second)

        let actions = model.auditTrail.events.map(\.action)
        #expect(
            actions == [
                .secretRevealed,
                .sopsRecipientChanged,
                .sopsRecipientChanged,
                .sopsRecipientChanged,
                .repositorySwitched,
            ]
        )
        let sopsEvents = model.auditTrail.events.filter { $0.action == .sopsRecipientChanged }
        #expect(sopsEvents.map { $0.hostName } == ["awsl", "awsl", "awsl"])
        #expect(sopsEvents.map { $0.details["operation"] } == ["add", "rotate", "remove"])
        #expect(sopsEvents.first?.details["publicKey"] == keyP)
        #expect(model.auditTrail.events.last?.details["repository"] == "Second")

        let encoded = try JSONEncoder().encode(model.auditTrail)
        let text = try #require(String(data: encoded, encoding: .utf8))
        #expect(!text.contains("anix-age:fixture-device-key"))
    }

    @Test func provisioningRecordsStartedAndSucceededActions() async {
        let recorder = AuditCapture()
        let model = ProvisioningModel(
            service: FixtureHostProvisioningService(),
            onAudit: recorder.handler
        )
        configure(model)

        let preflightPassed = await model.runPreflight()
        #expect(preflightPassed)
        model.approveHostKey()
        model.confirmationHostname = "aphone"
        model.confirmationDiskPath = "/dev/disk/by-id/nixos"

        let confirmed = await model.confirm()

        #expect(confirmed)
        #expect(recorder.actions == [.provisioningStarted, .provisioningSucceeded])
        #expect(recorder.events.allSatisfy { $0.hostName == "aphone" })
        #expect(recorder.events.last?.details["logLines"] == "4")
        #expect(recorder.events.last?.details["kind"] == ProvisioningKind.freshNixOS.rawValue)
    }

    @Test func provisioningFailureRecordsFailedAction() async {
        let recorder = AuditCapture()
        let service = FixtureHostProvisioningService(
            behavior: FixtureHostProvisioningBehavior(failsRun: true)
        )
        let model = ProvisioningModel(service: service, onAudit: recorder.handler)
        configure(model)

        let preflightPassed = await model.runPreflight()
        #expect(preflightPassed)
        model.approveHostKey()
        model.confirmationHostname = "aphone"
        model.confirmationDiskPath = "/dev/disk/by-id/nixos"

        let confirmed = await model.confirm()

        #expect(!confirmed)
        #expect(recorder.actions == [.provisioningStarted, .provisioningFailed])
        #expect(recorder.events.last?.details["reason"] != nil)
    }

    @Test func enrollmentRecordsBundleAndEnrolledHostWithRedactedToken() throws {
        let recorder = AuditCapture()
        let model = HostEnrollmentModel(
            clock: FixtureClock(now: Date(timeIntervalSince1970: 1_800_000_000)),
            hostName: "aphone",
            repositoryURL: "https://example.com/anix-config.git",
            repositoryRef: "main",
            sshPublicKey: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA",
            agePublicKey: keyQ,
            onAudit: recorder.handler
        )

        let bundle = try #require(model.issueBundle())
        #expect(recorder.actions == [.bundleIssued])
        #expect(recorder.events[0].hostName == "aphone")
        #expect(recorder.events[0].details["repositoryRef"] == "main")
        #expect(recorder.events[0].details["joinToken"] == AuditRedactor.placeholder)
        #expect(!recorder.events[0].details.values.contains(bundle.joinToken))

        model.receiptHostName = "aphone"
        model.receiptTokenHash = EnrollmentToken.digest(
            token: bundle.joinToken,
            hostName: bundle.hostName,
            sshPublicKey: bundle.sshPublicKey,
            agePublicKey: bundle.agePublicKey
        )

        let decision = model.consumeReceipt()

        #expect(decision == .accepted)
        #expect(recorder.actions == [.bundleIssued, .hostEnrolled])
        #expect(recorder.events[1].hostName == "aphone")
        #expect(recorder.events[1].details["decision"] == "accepted")
    }

    private func configure(_ model: ProvisioningModel) {
        model.kind = .freshNixOS
        model.hostname = "aphone"
        model.architecture = "aarch64"
        model.diskPath = "/dev/disk/by-id/nixos"
    }
}

@MainActor
private final class AuditCapture {
    private(set) var events: [AuditEvent] = []

    var actions: [AuditAction] {
        events.map(\.action)
    }

    var handler: AuditHandler {
        { [weak self] action, hostName, details in
            self?.events.append(
                AuditEvent(
                    timestamp: Date(timeIntervalSince1970: 1_800_000_000),
                    action: action,
                    hostName: hostName,
                    details: details
                )
            )
        }
    }
}
#endif
