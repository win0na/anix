import Foundation
import Observation

/// The observable state for one host provisioning flow.
///
/// The model owns target editing, preflight evaluation, host-key trust, typed
/// confirmation, and live installer output. Every side effect goes through an
/// injected `HostProvisioningServicing` implementation so tests and debug runs
/// use deterministic fixtures.
@MainActor
@Observable
public final class ProvisioningModel {
    // MARK: Stage

    public enum Stage: Equatable, Sendable {
        case editing
        case preflighting
        case issues([ProvisioningPreflightIssue], ProvisioningPreflight)
        case hostKey(
            decision: HostKeyPinDecision,
            key: String,
            pinned: String?,
            preflight: ProvisioningPreflight,
            target: ProvisioningTarget
        )
        case confirming(
            preflight: ProvisioningPreflight,
            target: ProvisioningTarget,
            hostKey: String,
            decision: HostKeyPinDecision
        )
        case running
        case succeeded
        case failed(String)
    }

    // MARK: Target fields

    public var kind: ProvisioningKind = .freshNixOS
    public var hostname: String = ""
    public var architecture: String = "aarch64"
    public var diskPath: String = ""
    public var minimumDiskBytes: Int64 = 8 * 1024 * 1024 * 1024
    public let pinnedHostKey: String?

    // MARK: Flow state

    public private(set) var stage: Stage = .editing
    public private(set) var preflight: ProvisioningPreflight?
    public private(set) var logs: [HostLogLine] = []
    public private(set) var installerArtifact: InstallerArtifact?
    public private(set) var errorMessage: String?
    public var confirmationHostname: String = ""
    public var confirmationDiskPath: String = ""

    private let service: any HostProvisioningServicing
    private let onAudit: AuditHandler?

    public init(
        service: any HostProvisioningServicing,
        pinnedHostKey: String? = nil,
        onAudit: AuditHandler? = nil
    ) {
        self.service = service
        self.pinnedHostKey = pinnedHostKey
        self.onAudit = onAudit
    }

    // MARK: Derived state

    public var isBusy: Bool {
        stage == .preflighting || stage == .running
    }

    public var canStartPreflight: Bool {
        guard !isBusy else { return false }
        switch stage {
        case .editing, .issues, .failed:
            return true
        case .preflighting, .hostKey, .confirming, .running, .succeeded:
            return false
        }
    }

    public var target: ProvisioningTarget {
        let trimmedHost = hostname.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedArchitecture = architecture.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedDisk = diskPath.trimmingCharacters(in: .whitespacesAndNewlines)
        return ProvisioningTarget(
            kind: kind,
            expectedHostname: trimmedHost,
            expectedArchitecture: trimmedArchitecture,
            diskPath: trimmedDisk.isEmpty ? nil : trimmedDisk,
            minimumDiskBytes: minimumDiskBytes
        )
    }

    public var isConfirmationValid: Bool {
        guard case .confirming(_, let target, _, _) = stage else { return false }
        return ProvisioningConfirmation(target: target)
            .isValid(hostname: confirmationHostname, diskPath: confirmationDiskPath)
    }

    // MARK: Actions

    /// Runs preflight, evaluates it against the edited target, and reads the
    /// host key. Matching pins proceed to typed confirmation; first-use or
    /// changed pins require an explicit trust decision before confirmation.
    @discardableResult
    public func runPreflight() async -> Bool {
        guard canStartPreflight else { return false }
        errorMessage = nil
        logs = []
        preflight = nil

        let resolvedTarget = target
        guard !resolvedTarget.expectedHostname.isEmpty else {
            errorMessage = "Enter the target host name."
            return false
        }
        if resolvedTarget.kind.requiresDisk && resolvedTarget.diskPath == nil {
            errorMessage = "Enter the target disk path."
            return false
        }

        stage = .preflighting
        do {
            let result = try await service.preflight(for: resolvedTarget)
            guard stage == .preflighting else { return false }
            preflight = result

            let issues = ProvisioningPreflightEvaluator.evaluate(result, for: resolvedTarget)
            if !issues.isEmpty {
                stage = .issues(issues, result)
                return false
            }

            let presentedKey = try await service.hostKey(for: resolvedTarget)
            guard stage == .preflighting else { return false }
            let decision = HostKeyPinning.decision(
                presented: presentedKey,
                pinned: pinnedHostKey
            )
            guard decision != .invalid else {
                let message = "The host presented an invalid key fingerprint."
                errorMessage = message
                stage = .failed(message)
                return false
            }

            if decision == .matches {
                stage = .confirming(
                    preflight: result,
                    target: resolvedTarget,
                    hostKey: presentedKey,
                    decision: decision
                )
            } else {
                stage = .hostKey(
                    decision: decision,
                    key: presentedKey,
                    pinned: pinnedHostKey,
                    preflight: result,
                    target: resolvedTarget
                )
            }
            return true
        } catch {
            let message = error.localizedDescription
            errorMessage = message
            stage = .failed(message)
            return false
        }
    }

    /// Trusts the presented host key and advances to typed confirmation.
    public func approveHostKey() {
        guard case .hostKey(
            let decision,
            let key,
            _,
            let preflight,
            let target
        ) = stage else {
            return
        }
        errorMessage = nil
        confirmationHostname = ""
        confirmationDiskPath = ""
        stage = .confirming(
            preflight: preflight,
            target: target,
            hostKey: key,
            decision: decision
        )
    }

    /// Runs the installer after the typed hostname and disk confirmation match.
    @discardableResult
    public func confirm() async -> Bool {
        guard case .confirming(
            _,
            let target,
            let key,
            _
        ) = stage else {
            return false
        }
        guard isConfirmationValid else {
            errorMessage = "The typed confirmation does not match the target."
            return false
        }
        errorMessage = nil
        logs = []
        installerArtifact = nil
        stage = .running
        let targetDetails = auditDetails(for: target)
        onAudit?(.provisioningStarted, target.expectedHostname, targetDetails)
        do {
            let artifact = try await service.installerArtifact(for: target)
            guard stage == .running else { return false }
            let data = try await service.downloadInstaller(artifact)
            guard stage == .running else { return false }
            let issues = InstallerVerifier.verify(artifact, data: data)
            guard issues.isEmpty else {
                let message = issues.map(\.message).joined(separator: " ")
                errorMessage = message
                stage = .failed(message)
                onAudit?(
                    .provisioningFailed,
                    target.expectedHostname,
                    targetDetails.merging(["reason": message]) { $1 }
                )
                return false
            }
            installerArtifact = artifact
            try await service.run(target: target, hostKey: key) { [weak self] line in
                await self?.receiveLog(line)
            }
            guard stage == .running else { return false }
            stage = .succeeded
            onAudit?(
                .provisioningSucceeded,
                target.expectedHostname,
                targetDetails.merging(["logLines": "\(logs.count)"]) { $1 }
            )
            return true
        } catch {
            guard stage == .running else { return false }
            let message = error.localizedDescription
            errorMessage = message
            stage = .failed(message)
            onAudit?(
                .provisioningFailed,
                target.expectedHostname,
                targetDetails.merging(["reason": message]) { $1 }
            )
            return false
        }
    }

    /// Returns to target editing after reviewing issues, a failure, or a
    /// completed flow.
    public func reset() {
        errorMessage = nil
        preflight = nil
        logs = []
        installerArtifact = nil
        confirmationHostname = ""
        confirmationDiskPath = ""
        stage = .editing
    }

    private func auditDetails(for target: ProvisioningTarget) -> [String: String] {
        var details = [
            "kind": target.kind.rawValue,
            "architecture": target.expectedArchitecture,
        ]
        if let diskPath = target.diskPath, !diskPath.isEmpty {
            details["disk"] = diskPath
        }
        return details
    }

    private func receiveLog(_ line: HostLogLine) {
        guard stage == .running else { return }
        logs.append(line)
    }
}
