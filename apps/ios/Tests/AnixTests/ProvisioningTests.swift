#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@Suite("Provisioning preflight")
struct ProvisioningTests {
    private let disk = ProvisioningDisk(
        path: "/dev/disk/by-id/nvme-anix",
        sizeBytes: 32 * 1024 * 1024 * 1024
    )

    private func preflight(
        hostname: String = "anix-host",
        architecture: String = "aarch64",
        disks: [ProvisioningDisk]? = nil,
        networkAvailable: Bool = true
    ) -> ProvisioningPreflight {
        ProvisioningPreflight(
            hostname: hostname,
            operatingSystem: "NixOS 26.05",
            architecture: architecture,
            machineModel: "Generic",
            disks: disks ?? [disk],
            networkAvailable: networkAvailable
        )
    }

    private func target(
        diskPath: String? = "/dev/disk/by-id/nvme-anix",
        expectedHostname: String = "anix-host",
        expectedArchitecture: String = "aarch64"
    ) -> ProvisioningTarget {
        ProvisioningTarget(
            kind: .freshNixOS,
            expectedHostname: expectedHostname,
            expectedArchitecture: expectedArchitecture,
            diskPath: diskPath,
            minimumDiskBytes: 8 * 1024 * 1024 * 1024
        )
    }

    @Test func cleanPreflightHasNoIssues() {
        #expect(
            ProvisioningPreflightEvaluator.evaluate(preflight(), for: target()).isEmpty
        )
    }

    @Test func reportsNetworkHostAndArchitectureMismatches() {
        let issues = ProvisioningPreflightEvaluator.evaluate(
            preflight(hostname: "other", architecture: "x86_64", networkAvailable: false),
            for: target()
        )
        #expect(issues.contains(.networkUnavailable))
        #expect(
            issues.contains(.hostnameMismatch(expected: "anix-host", actual: "other"))
        )
        #expect(
            issues.contains(.architectureMismatch(expected: "aarch64", actual: "x86_64"))
        )
    }

    @Test func reportsMissingAndSmallTargetDisks() {
        let missing = ProvisioningPreflightEvaluator.evaluate(
            preflight(disks: []),
            for: target()
        )
        #expect(issues(missing, contains: .targetDiskMissing(path: "/dev/disk/by-id/nvme-anix")))

        let smallDisk = ProvisioningDisk(path: disk.path, sizeBytes: 4 * 1024 * 1024 * 1024)
        let tooSmall = ProvisioningPreflightEvaluator.evaluate(
            preflight(disks: [smallDisk]),
            for: target()
        )
        #expect(
            issues(
                tooSmall,
                contains: .targetDiskTooSmall(
                    path: disk.path,
                    minimumBytes: 8 * 1024 * 1024 * 1024,
                    actualBytes: 4 * 1024 * 1024 * 1024
                )
            )
        )
    }

    @Test func targetsWithoutADiskSkipDiskChecks() {
        let target = ProvisioningTarget(
            kind: .macPrep,
            expectedHostname: "anix-host",
            expectedArchitecture: "aarch64"
        )
        #expect(
            ProvisioningPreflightEvaluator.evaluate(preflight(disks: []), for: target).isEmpty
        )
    }

    @Test func confirmationRequiresTheTypedHostAndDisk() {
        let confirmation = ProvisioningConfirmation(target: target())

        #expect(confirmation.isValid(hostname: " anix-host\n", diskPath: " /dev/disk/by-id/nvme-anix "))
        #expect(!confirmation.isValid(hostname: "anix-host", diskPath: "/dev/disk0"))
        #expect(!confirmation.isValid(hostname: "other", diskPath: "/dev/disk/by-id/nvme-anix"))
        #expect(!confirmation.isValid(hostname: "anix-host"))
    }

    @Test func confirmationWithoutADiskChecksOnlyTheHostname() {
        let confirmation = ProvisioningConfirmation(
            target: ProvisioningTarget(kind: .macPrep, expectedHostname: "mac")
        )

        #expect(confirmation.isValid(hostname: "mac"))
        #expect(!confirmation.isValid(hostname: "mac", diskPath: "/dev/disk0"))
    }

    @Test func hostKeyPinningRequiresConfirmationOnFirstUseAndRejectsChanges() {
        #expect(HostKeyPinning.decision(presented: "SHA256:abc", pinned: nil) == .firstConnection)
        #expect(HostKeyPinning.decision(presented: "", pinned: "SHA256:abc") == .invalid)
        #expect(HostKeyPinning.decision(presented: "SHA256:abc", pinned: " SHA256:abc ") == .matches)
        #expect(HostKeyPinning.decision(presented: "SHA256:new", pinned: "SHA256:abc") == .changed)
    }

    @Test func everyProvisioningKindHasDisplayText() {
        for kind in ProvisioningKind.allCases {
            #expect(!kind.displayName.isEmpty)
            #expect(!kind.summary.isEmpty)
            #expect(!kind.id.isEmpty)
        }
    }

    private func issues(
        _ list: [ProvisioningPreflightIssue],
        contains expected: ProvisioningPreflightIssue
    ) -> Bool {
        list.contains(expected)
    }
}
#endif
