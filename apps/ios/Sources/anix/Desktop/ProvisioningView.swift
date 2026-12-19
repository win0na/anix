import AnixShell
import SwiftUI

/// Host onboarding flow: target, preflight, host-key trust, typed
/// confirmation, and live installer output.
struct ProvisioningView: View {
    @Environment(\.dismiss) private var dismiss
    @State private var model: ProvisioningModel

    init(
        service: any HostProvisioningServicing,
        pinnedHostKey: String? = nil,
        audit: AuditHandler? = nil
    ) {
        _model = State(
            initialValue: ProvisioningModel(
                service: service,
                pinnedHostKey: pinnedHostKey,
                onAudit: audit
            )
        )
    }

    init(model: ProvisioningModel) {
        _model = State(initialValue: model)
    }

    var body: some View {
        NavigationStack {
            Form {
                switch model.stage {
                case .editing, .preflighting, .issues, .failed:
                    targetSections
                    statusSection
                    logsSection
                case .hostKey:
                    hostKeySection
                case .confirming(let preflight, let target, let hostKey, let decision):
                    summarySection(
                        preflight: preflight,
                        target: target,
                        hostKey: hostKey,
                        decision: decision
                    )
                    confirmationSection(target: target)
                    statusSection
                case .running, .succeeded:
                    statusSection
                    logsSection
                }
                if let installer = model.installerArtifact {
                    installerSection(installer)
                }
            }
            .navigationTitle("Provision Host")
            .navigationBarTitleDisplayMode(.inline)
            .accessibilityIdentifier("provision-host-view")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") {
                        if model.isBusy {
                            model.reset()
                        }
                        dismiss()
                    }
                }
            }
        }
    }

    // MARK: Target

    @ViewBuilder
    private var targetSections: some View {
        Section {
            Picker("Flow", selection: kindBinding) {
                ForEach(ProvisioningKind.allCases) { kind in
                    Text(kind.displayName).tag(kind)
                }
            }
            .disabled(model.isBusy)
            .accessibilityIdentifier("provisioning-kind")
            Text(model.kind.summary)
                .font(.caption)
                .foregroundStyle(.secondary)
        } header: {
            Text("Target")
        }

        Section("Host") {
            TextField("Host name", text: hostnameBinding)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .disabled(model.isBusy)
                .accessibilityIdentifier("provisioning-hostname")
            TextField("Architecture", text: architectureBinding)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .disabled(model.isBusy)
                .accessibilityIdentifier("provisioning-architecture")
            if model.kind.requiresDisk {
                TextField("Disk path", text: diskPathBinding)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .disabled(model.isBusy)
                    .accessibilityIdentifier("provisioning-disk-path")
            }
        }

        if case .issues(let issues, _) = model.stage {
            Section("Preflight Issues") {
                ForEach(Array(issues.enumerated()), id: \.offset) { _, issue in
                    Label(issue.message, systemImage: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
            }
        }

        Section {
            Button {
                Task { await model.runPreflight() }
            } label: {
                Label("Run Preflight", systemImage: "checklist")
            }
            .disabled(!model.canStartPreflight)
            .accessibilityIdentifier("provisioning-preflight")
        }
    }

    // MARK: Host key

    @ViewBuilder
    private var hostKeySection: some View {
        if case .hostKey(
            let decision,
            let key,
            let pinned,
            let preflight,
            let target
        ) = model.stage {
            Section {
                if decision == .firstConnection {
                    Label("First connection", systemImage: "key")
                    Text("Verify this fingerprint with the host owner before trusting it.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else if decision == .changed {
                    Label("Host key changed", systemImage: "exclamationmark.shield")
                        .foregroundStyle(.orange)
                    Text(
                        "The host presented a different key than the pinned one. "
                            + "Only replace it if you expected this change."
                    )
                    .font(.caption)
                    .foregroundStyle(.orange)
                }
                LabeledContent("Host", value: target.expectedHostname)
                LabeledContent("Presented key") {
                    Text(key)
                        .font(.caption.monospaced())
                        .textSelection(.enabled)
                }
                if let pinned {
                    LabeledContent("Pinned key") {
                        Text(pinned)
                            .font(.caption.monospaced())
                            .textSelection(.enabled)
                    }
                }
                LabeledContent("Operating system", value: preflight.operatingSystem)
                LabeledContent("Architecture", value: preflight.architecture)
            } header: {
                Text("Host Key")
            }

            Section {
                Button(role: trustRole(decision)) {
                    model.approveHostKey()
                } label: {
                    Label(
                        decision == .changed ? "Replace Pinned Key" : "Trust Host Key",
                        systemImage: decision == .changed
                            ? "arrow.triangle.2.circlepath"
                            : "checkmark.shield"
                    )
                }
                .accessibilityIdentifier("provisioning-trust-key")
                Button("Cancel") {
                    model.reset()
                }
            }
        }
    }

    // MARK: Confirmation

    private func summarySection(
        preflight: ProvisioningPreflight,
        target: ProvisioningTarget,
        hostKey: String,
        decision: HostKeyPinDecision
    ) -> some View {
        Section("Summary") {
            LabeledContent("Flow", value: target.kind.displayName)
            LabeledContent("Host", value: target.expectedHostname)
            LabeledContent("Operating system", value: preflight.operatingSystem)
            LabeledContent("Architecture", value: target.expectedArchitecture)
            if let disk = target.diskPath {
                LabeledContent("Disk", value: disk)
            }
            LabeledContent("Host key") {
                Text(hostKey)
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
            }
            LabeledContent(
                "Trust",
                value: decision == .changed
                    ? "Replaced pin"
                    : (decision == .matches ? "Pinned key" : "Trusted this session")
            )
        }
    }

    private func confirmationSection(target: ProvisioningTarget) -> some View {
        Section {
            Text(
                "Type the host name to confirm this action. "
                    + "This replaces the active configuration on \(target.expectedHostname)."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            TextField("Type \(target.expectedHostname)", text: confirmationHostnameBinding)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .accessibilityIdentifier("provisioning-confirm-host")
            if let disk = target.diskPath {
                TextField("Type \(disk)", text: confirmationDiskPathBinding)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .accessibilityIdentifier("provisioning-confirm-disk")
            }
            Button(role: .destructive) {
                Task { _ = await model.confirm() }
            } label: {
                Label("Start Provisioning", systemImage: "hammer")
            }
            .disabled(!model.isConfirmationValid)
            .accessibilityIdentifier("provisioning-start")
            Button("Cancel") {
                model.reset()
            }
        } header: {
            Text("Confirmation")
        } footer: {
            Text("This action cannot be undone.")
        }
    }

    // MARK: Status and logs

    @ViewBuilder
    private func installerSection(_ installer: InstallerArtifact) -> some View {
        Section("Verified Installer") {
            LabeledContent("File", value: installer.name)
                .accessibilityIdentifier("provisioning-installer-name")
            LabeledContent("Version", value: installer.version)
            LabeledContent("SHA-256") {
                Text(InstallerVerifier.normalizeDigest(installer.sha256))
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
            }
            .accessibilityIdentifier("provisioning-installer-digest")
        }
    }

    @ViewBuilder
    private var statusSection: some View {
        Section("Status") {
            switch model.stage {
            case .preflighting:
                HStack(spacing: 8) {
                    ProgressView()
                    Text("Running preflight…")
                        .foregroundStyle(.secondary)
                }
            case .running:
                HStack(spacing: 8) {
                    ProgressView()
                    Text("Running installer…")
                        .foregroundStyle(.secondary)
                }
            case .succeeded:
                Label("Provisioning complete", systemImage: "checkmark.circle.fill")
                    .foregroundStyle(.green)
                Button("Provision Another Host") {
                    model.reset()
                }
                .accessibilityIdentifier("provisioning-reset")
            case .failed(let message):
                Label(message, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("provisioning-error")
                Button("Back to Target") {
                    model.reset()
                }
                .accessibilityIdentifier("provisioning-reset")
            case .editing, .issues:
                if let message = model.errorMessage {
                    Label(message, systemImage: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .accessibilityIdentifier("provisioning-error")
                } else {
                    Text("Enter the target and run preflight.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            case .hostKey:
                Text("Trust the host key to continue.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            case .confirming:
                if let message = model.errorMessage {
                    Label(message, systemImage: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .accessibilityIdentifier("provisioning-error")
                } else {
                    Text("Type the confirmation to start provisioning.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
        }
    }

    @ViewBuilder
    private var logsSection: some View {
        if !model.logs.isEmpty {
            Section("Logs") {
                ForEach(model.logs) { line in
                    HStack(alignment: .top, spacing: 8) {
                        Circle()
                            .fill(logColor(line.level))
                            .frame(width: 6, height: 6)
                            .padding(.top, 5)
                            .accessibilityHidden(true)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(line.message)
                                .font(.caption.monospaced())
                            Text(line.level.displayName)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityLabel("\(line.level.displayName): \(line.message)")
                }
            }
        }
    }

    private func logColor(_ level: HostLogLevel) -> Color {
        switch level {
        case .debug: .gray
        case .info: .blue
        case .warn: .orange
        case .error: .red
        }
    }

    private func trustRole(_ decision: HostKeyPinDecision) -> ButtonRole? {
        decision == .changed ? .destructive : nil
    }

    // MARK: Bindings

    private var kindBinding: Binding<ProvisioningKind> {
        Binding(
            get: { model.kind },
            set: { model.kind = $0 }
        )
    }

    private var hostnameBinding: Binding<String> {
        Binding(
            get: { model.hostname },
            set: { model.hostname = $0 }
        )
    }

    private var architectureBinding: Binding<String> {
        Binding(
            get: { model.architecture },
            set: { model.architecture = $0 }
        )
    }

    private var diskPathBinding: Binding<String> {
        Binding(
            get: { model.diskPath },
            set: { model.diskPath = $0 }
        )
    }

    private var confirmationHostnameBinding: Binding<String> {
        Binding(
            get: { model.confirmationHostname },
            set: { model.confirmationHostname = $0 }
        )
    }

    private var confirmationDiskPathBinding: Binding<String> {
        Binding(
            get: { model.confirmationDiskPath },
            set: { model.confirmationDiskPath = $0 }
        )
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(arguments: ["-anixFixture", "-anixSkipBootstrap"])
    ProvisioningView(service: fixtures.hostProvisioning)
}
#endif
