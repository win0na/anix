#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Provisioning flow")
struct ProvisioningModelTests {
    private let key = "SHA256:fixture-host-key"
    private let diskPath = "/dev/disk/by-id/nvme-anix"

    private func makeModel(
        service: FixtureHostProvisioningService,
        pinnedHostKey: String? = nil
    ) -> ProvisioningModel {
        ProvisioningModel(service: service, pinnedHostKey: pinnedHostKey)
    }

    private func prepareDiskTarget(_ model: ProvisioningModel) {
        model.kind = .freshNixOS
        model.hostname = "anix-host"
        model.diskPath = diskPath
    }

    @Test func preflightRequiresTrustThenExactConfirmation() async {
        let service = FixtureHostProvisioningService()
        let model = makeModel(service: service)
        prepareDiskTarget(model)

        #expect(await model.runPreflight())
        guard case .hostKey(
            let decision,
            let presented,
            let pinned,
            let preflight,
            let target
        ) = model.stage else {
            Issue.record("Expected the host-key trust step")
            return
        }
        #expect(decision == .firstConnection)
        #expect(presented == key)
        #expect(pinned == nil)
        #expect(preflight.hostname == "anix-host")
        #expect(target.diskPath == diskPath)

        model.approveHostKey()
        guard case .confirming(_, let confirmedTarget, let confirmedKey, let confirmedDecision) = model.stage else {
            Issue.record("Expected typed confirmation after approving the host key")
            return
        }
        #expect(confirmedTarget.expectedHostname == "anix-host")
        #expect(confirmedKey == key)
        #expect(confirmedDecision == .firstConnection)

        #expect(!model.isConfirmationValid)
        model.confirmationHostname = " anix-host "
        #expect(!model.isConfirmationValid)
        model.confirmationDiskPath = diskPath
        #expect(model.isConfirmationValid)

        #expect(await model.confirm())
        #expect(model.stage == .succeeded)
        #expect(model.logs.count == 4)
        #expect(model.logs.last?.message == "installer: complete")
        #expect(model.installerArtifact?.name == "anix-installer.sh")

        let runs = await service.runRequests
        #expect(runs.count == 1)
        #expect(runs.first?.hostKey == key)
        #expect(runs.first?.target.expectedHostname == "anix-host")
        #expect(runs.first?.target.diskPath == diskPath)
        let artifactRequests = await service.installerArtifactRequests
        #expect(artifactRequests.count == 1)
        let downloadRequests = await service.installerDownloadRequests
        #expect(downloadRequests.count == 1)
    }

    @Test func matchingPinnedKeySkipsTrustApproval() async {
        let service = FixtureHostProvisioningService()
        let model = makeModel(service: service, pinnedHostKey: key)
        model.kind = .macPrep
        model.hostname = "mac"

        #expect(await model.runPreflight())
        guard case .confirming(_, let target, let presented, let decision) = model.stage else {
            Issue.record("Expected matching pinned keys to go straight to confirmation")
            return
        }
        #expect(target.diskPath == nil)
        #expect(presented == key)
        #expect(decision == .matches)

        model.confirmationHostname = "mac"
        #expect(model.isConfirmationValid)
        #expect(await model.confirm())
        #expect(model.stage == .succeeded)
    }

    @Test func changedPinnedKeyRequiresReplacementAndDiskConfirmation() async {
        let service = FixtureHostProvisioningService()
        let model = makeModel(service: service, pinnedHostKey: "SHA256:old-key")
        prepareDiskTarget(model)

        #expect(await model.runPreflight())
        guard case .hostKey(
            let decision,
            let presented,
            let pinned,
            _,
            _
        ) = model.stage else {
            Issue.record("Expected a changed host-key decision")
            return
        }
        #expect(decision == .changed)
        #expect(presented == key)
        #expect(pinned == "SHA256:old-key")

        model.approveHostKey()
        guard case .confirming(_, _, _, let confirmedDecision) = model.stage else {
            Issue.record("Expected confirmation after replacing the pin")
            return
        }
        #expect(confirmedDecision == .changed)

        model.confirmationHostname = "anix-host"
        model.confirmationDiskPath = diskPath
        #expect(await model.confirm())
        #expect(model.stage == .succeeded)
    }

    @Test func preflightIssuesBlockBeforeHostKeyLookup() async {
        let override = ProvisioningPreflight(
            hostname: "other",
            operatingSystem: "NixOS 26.05",
            architecture: "x86_64",
            machineModel: "Generic",
            disks: [],
            networkAvailable: false
        )
        let service = FixtureHostProvisioningService(
            behavior: FixtureHostProvisioningBehavior(preflightOverride: override)
        )
        let model = makeModel(service: service)
        prepareDiskTarget(model)

        #expect(!(await model.runPreflight()))
        guard case .issues(let issues, let preflight) = model.stage else {
            Issue.record("Expected preflight issues")
            return
        }
        #expect(preflight.hostname == "other")
        #expect(issues.contains(.networkUnavailable))
        #expect(issues.contains(.hostnameMismatch(expected: "anix-host", actual: "other")))
        #expect(issues.contains(.architectureMismatch(expected: "aarch64", actual: "x86_64")))
        #expect(issues.contains(.targetDiskMissing(path: diskPath)))
        let hostKeyRequests = await service.hostKeyRequests
        let runRequests = await service.runRequests
        #expect(hostKeyRequests.isEmpty)
        #expect(runRequests.isEmpty)
        #expect(model.canStartPreflight)
    }

    @Test func diskFlowsRequireHostnameAndDiskBeforePreflight() async {
        let service = FixtureHostProvisioningService()
        let model = makeModel(service: service)
        model.kind = .freshNixOS

        #expect(!(await model.runPreflight()))
        #expect(model.errorMessage == "Enter the target host name.")
        model.hostname = "anix-host"
        #expect(!(await model.runPreflight()))
        #expect(model.errorMessage == "Enter the target disk path.")
        let requests = await service.preflightRequests
        #expect(requests.isEmpty)
    }

    @Test func confirmationMismatchBlocksTheInstaller() async {
        let service = FixtureHostProvisioningService()
        let model = makeModel(service: service)
        prepareDiskTarget(model)

        #expect(await model.runPreflight())
        model.approveHostKey()
        model.confirmationHostname = "wrong"
        model.confirmationDiskPath = diskPath
        #expect(!(await model.confirm()))
        #expect(model.errorMessage == "The typed confirmation does not match the target.")
        let firstRuns = await service.runRequests
        #expect(firstRuns.isEmpty)
        if case .confirming = model.stage {
        } else {
            Issue.record("A mismatched confirmation must stay on the confirmation step")
        }

        model.confirmationHostname = "anix-host"
        model.confirmationDiskPath = "wrong-disk"
        #expect(!(await model.confirm()))
        let secondRuns = await service.runRequests
        #expect(secondRuns.isEmpty)
        model.confirmationDiskPath = diskPath
        #expect(await model.confirm())
        let finalRuns = await service.runRequests
        #expect(finalRuns.count == 1)
    }

    @Test func installerDigestMismatchBlocksTheRun() async throws {
        let payload = Data("tampered-installer".utf8)
        let artifact = InstallerArtifact(
            name: "anix-installer.sh",
            version: "1.0.0-fixture",
            sha256: String(repeating: "0", count: 64),
            sizeBytes: Int64(payload.count),
            sourceURL: try #require(URL(string: "https://example.invalid/anix-installer.sh"))
        )
        let service = FixtureHostProvisioningService(
            behavior: FixtureHostProvisioningBehavior(
                installerArtifactOverride: artifact,
                installerPayload: payload
            )
        )
        let model = makeModel(service: service)
        prepareDiskTarget(model)

        #expect(await model.runPreflight())
        model.approveHostKey()
        model.confirmationHostname = "anix-host"
        model.confirmationDiskPath = diskPath
        #expect(!(await model.confirm()))
        guard case .failed(let message) = model.stage else {
            Issue.record("Expected verification to fail the flow")
            return
        }
        #expect(message.contains("does not match the pinned"))
        #expect(model.installerArtifact == nil)
        let runs = await service.runRequests
        #expect(runs.isEmpty)
        let downloads = await service.installerDownloadRequests
        #expect(downloads.count == 1)
        model.reset()
        #expect(model.stage == .editing)
    }

    @Test func installerMetadataAndDownloadFailuresBlockTheRun() async {
        let metadataService = FixtureHostProvisioningService(
            behavior: FixtureHostProvisioningBehavior(failsInstallerMetadata: true)
        )
        let metadataModel = makeModel(service: metadataService)
        prepareDiskTarget(metadataModel)
        #expect(await metadataModel.runPreflight())
        metadataModel.approveHostKey()
        metadataModel.confirmationHostname = "anix-host"
        metadataModel.confirmationDiskPath = diskPath
        #expect(!(await metadataModel.confirm()))
        #expect(
            metadataModel.errorMessage == "The fixture installer metadata failed for anix-host."
        )
        let metadataRuns = await metadataService.runRequests
        let metadataDownloads = await metadataService.installerDownloadRequests
        #expect(metadataRuns.isEmpty)
        #expect(metadataDownloads.isEmpty)

        let downloadService = FixtureHostProvisioningService(
            behavior: FixtureHostProvisioningBehavior(failsInstallerDownload: true)
        )
        let downloadModel = makeModel(service: downloadService)
        prepareDiskTarget(downloadModel)
        #expect(await downloadModel.runPreflight())
        downloadModel.approveHostKey()
        downloadModel.confirmationHostname = "anix-host"
        downloadModel.confirmationDiskPath = diskPath
        #expect(!(await downloadModel.confirm()))
        #expect(
            downloadModel.errorMessage
                == "The fixture installer download failed for anix-installer.sh."
        )
        let downloadRuns = await downloadService.runRequests
        let downloads = await downloadService.installerDownloadRequests
        #expect(downloadRuns.isEmpty)
        #expect(downloads.count == 1)
    }

    @Test func preflightAndInstallerFailuresRespectReset() async {
        let preflightFailure = FixtureHostProvisioningService(
            behavior: FixtureHostProvisioningBehavior(failsPreflight: true)
        )
        let preflightModel = makeModel(service: preflightFailure)
        prepareDiskTarget(preflightModel)
        #expect(!(await preflightModel.runPreflight()))
        #expect(preflightModel.stage == .failed("The fixture preflight failed for anix-host."))
        #expect(preflightModel.errorMessage == "The fixture preflight failed for anix-host.")
        #expect(preflightModel.canStartPreflight)
        preflightModel.reset()
        #expect(preflightModel.stage == .editing)
        #expect(preflightModel.errorMessage == nil)

        let runFailure = FixtureHostProvisioningService(
            behavior: FixtureHostProvisioningBehavior(failsRun: true)
        )
        let runModel = makeModel(service: runFailure)
        prepareDiskTarget(runModel)
        #expect(await runModel.runPreflight())
        runModel.approveHostKey()
        runModel.confirmationHostname = "anix-host"
        runModel.confirmationDiskPath = diskPath
        #expect(!(await runModel.confirm()))
        #expect(runModel.stage == .failed("The fixture installer failed for anix-host."))
        #expect(runModel.errorMessage == "The fixture installer failed for anix-host.")
        #expect(runModel.logs.map(\.message) == ["installer: fixture failure injected"])
        #expect(runModel.canStartPreflight)
    }
}
#endif
