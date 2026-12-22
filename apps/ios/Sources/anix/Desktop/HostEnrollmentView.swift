import AnixShell
import SwiftUI

/// Issues single-use host enrollment bundles and records installer receipts.
struct HostEnrollmentView: View {
    @Environment(\.dismiss) private var dismiss
    @State private var model: HostEnrollmentModel

    init(
        clock: any Clock,
        activeRepository: ConfigRepositorySummary? = nil,
        initialHostName: String = "",
        audit: AuditHandler? = nil
    ) {
        let repositoryURL = activeRepository?.remote ?? activeRepository?.location ?? ""
        _model = State(
            initialValue: HostEnrollmentModel(
                clock: clock,
                hostName: initialHostName,
                repositoryURL: repositoryURL,
                repositoryRef: "main",
                onAudit: audit
            )
        )
    }

    init(model: HostEnrollmentModel) {
        _model = State(initialValue: model)
    }

    var body: some View {
        NavigationStack {
            Form {
                Section("Host") {
                    TextField("Host name", text: hostnameBinding)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("enrollment-hostname")
                    TextField("Config repository URL", text: repositoryURLBinding)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .keyboardType(.URL)
                        .accessibilityIdentifier("enrollment-repository-url")
                    TextField("Config repository ref", text: repositoryRefBinding)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("enrollment-repository-ref")
                    TextField("SSH public key", text: sshPublicKeyBinding, axis: .vertical)
                        .font(.caption.monospaced())
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("enrollment-ssh-key")
                    TextField("age public key", text: agePublicKeyBinding)
                        .font(.caption.monospaced())
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("enrollment-age-key")
                }

                Section {
                    Button {
                        _ = model.issueBundle()
                    } label: {
                        Label("Generate Enrollment Bundle", systemImage: "key.horizontal")
                    }
                    .accessibilityIdentifier("enrollment-issue")
                }

                if let error = model.errorMessage {
                    Section("Status") {
                        Label(error, systemImage: "exclamationmark.triangle.fill")
                            .font(.caption)
                            .foregroundStyle(.orange)
                            .accessibilityIdentifier("enrollment-error")
                    }
                }

                if let bundle = model.bundle {
                    bundleSection(bundle)
                }

                sessionsSection
                receiptSection
            }
            .navigationTitle("Enroll Host")
            .navigationBarTitleDisplayMode(.inline)
            .accessibilityIdentifier("enrollment-view")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
    }

    private func bundleSection(_ bundle: EnrollmentBundle) -> some View {
        Section("Enrollment Bundle") {
            LabeledContent("Host", value: bundle.hostName)
            LabeledContent("Repository", value: bundle.configRepositoryURL)
            LabeledContent("Ref", value: bundle.configRepositoryRef)
            LabeledContent("SSH key") {
                Text(bundle.sshPublicKey)
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
            }
            LabeledContent("age key") {
                Text(bundle.agePublicKey)
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
            }
            LabeledContent("Join token") {
                Text(bundle.joinToken)
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
                    .privacySensitive()
                    .accessibilityIdentifier("enrollment-join-token")
            }
        }
    }

    private var sessionsSection: some View {
        Section("Pending Tokens") {
            if model.sessions.isEmpty {
                Text("No enrollment sessions yet.")
                    .foregroundStyle(.secondary)
            } else {
                ForEach(model.sessions, id: \.sessionID) { session in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(session.hostName)
                            .font(.subheadline.weight(.medium))
                        Text(
                            session.isConsumed
                                ? "Consumed"
                                : (model.isExpired(session) ? "Expired" : "Pending")
                        )
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        Text(session.tokenHash)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityIdentifier("enrollment-session-\(session.sessionID)")
                }
            }
        }
    }

    private var receiptSection: some View {
        Section("Installer Receipt") {
            TextField("Host name", text: receiptHostBinding)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .accessibilityIdentifier("enrollment-receipt-host")
            TextField("Token digest", text: receiptHashBinding)
                .font(.caption.monospaced())
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .accessibilityIdentifier("enrollment-receipt-hash")
            Button("Consume Receipt") {
                _ = model.consumeReceipt()
            }
            .accessibilityIdentifier("enrollment-consume")
            if let decision = model.lastDecision {
                Label(
                    HostEnrollmentModel.message(for: decision),
                    systemImage: decision == .accepted
                        ? "checkmark.circle.fill"
                        : "exclamationmark.triangle.fill"
                )
                .font(.caption)
                .foregroundStyle(decision == .accepted ? .green : .orange)
                .accessibilityIdentifier("enrollment-decision")
            }
        }
    }

    private var hostnameBinding: Binding<String> {
        Binding(
            get: { model.hostName },
            set: { model.hostName = $0 }
        )
    }

    private var repositoryURLBinding: Binding<String> {
        Binding(
            get: { model.repositoryURL },
            set: { model.repositoryURL = $0 }
        )
    }

    private var repositoryRefBinding: Binding<String> {
        Binding(
            get: { model.repositoryRef },
            set: { model.repositoryRef = $0 }
        )
    }

    private var sshPublicKeyBinding: Binding<String> {
        Binding(
            get: { model.sshPublicKey },
            set: { model.sshPublicKey = $0 }
        )
    }

    private var agePublicKeyBinding: Binding<String> {
        Binding(
            get: { model.agePublicKey },
            set: { model.agePublicKey = $0 }
        )
    }

    private var receiptHostBinding: Binding<String> {
        Binding(
            get: { model.receiptHostName },
            set: { model.receiptHostName = $0 }
        )
    }

    private var receiptHashBinding: Binding<String> {
        Binding(
            get: { model.receiptTokenHash },
            set: { model.receiptTokenHash = $0 }
        )
    }
}

#if DEBUG
#Preview {
    HostEnrollmentView(
        model: HostEnrollmentModel(
            clock: FixtureClock(),
            hostName: "awsl",
            repositoryURL: "https://example.invalid/anix-config",
            repositoryRef: "main",
            sshPublicKey: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPreviewKey",
            agePublicKey: "age1" + String(repeating: "q", count: 58)
        )
    )
}
#endif
