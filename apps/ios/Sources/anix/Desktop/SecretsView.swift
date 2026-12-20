import AnixShell
import CoreImage
import CoreImage.CIFilterBuiltins
import SwiftUI
import UIKit

/// Device age key state and the biometric-gated recovery code.
///
/// The payload and QR clear when the view closes or after a short timeout.
struct SecretsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    @State private var recipientHostName = ""
    @State private var recipientPublicKey = ""
    @State private var lifecycleInputError: String?

    var body: some View {
        Form {
            keySection
            sopsRecipientsSection
            if let receipt = model.secretLifecycleReceipt {
                lifecycleReceiptSection(receipt)
            }
            if showsSecretMigrationSection {
                secretMigrationSection
            }
            if let receipt = model.secretMigrationReceipt {
                secretMigrationReceiptSection(receipt)
            }
            if model.isRecoveryCodeRevealed, let code = model.recoveryCode {
                recoverySection(code)
            }
            if let error = model.secretsError {
                Section {
                    Label(error, systemImage: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .accessibilityIdentifier("secrets-error")
                }
            }
        }
        .navigationTitle("Secrets")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") { dismiss() }
            }
        }
        .task {
            await model.refreshSopsRecipients()
            await model.refreshSecretMigrationRequest()
        }
        .task(id: model.isRecoveryCodeRevealed) {
            guard model.isRecoveryCodeRevealed else { return }
            try? await Task.sleep(for: .seconds(60))
            guard !Task.isCancelled else { return }
            model.hideRecoveryCode()
        }
        .onDisappear {
            model.hideRecoveryCode()
        }
    }

    private var keySection: some View {
        Section("Device Age Key") {
            LabeledContent("Status", value: model.hasDeviceAgeKey ? "Ready" : "Missing")

            if model.hasDeviceAgeKey {
                Button("Reveal Recovery Code", systemImage: "qrcode") {
                    Task { await model.revealRecoveryCode() }
                }
                .accessibilityIdentifier("reveal-recovery-code")
            } else {
                Button("Create Device Key", systemImage: "key") {
                    Task { await model.createDeviceAgeKey() }
                }
                .accessibilityIdentifier("create-device-key")
            }

            Text(
                "The private key stays in the Keychain behind biometric access. "
                    + "The recovery code needs a fresh check and clears after 60 seconds."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
        }
    }

    private var sopsRecipientsSection: some View {
        Section("SOPS Recipients") {
            if model.sopsRecipientList.isEmpty {
                Text("No host recipients are enrolled yet.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(model.sopsRecipientList) { recipient in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(recipient.hostName)
                            .font(.subheadline.weight(.semibold))
                        Text(recipient.publicKey)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                    .swipeActions {
                        Button("Remove", role: .destructive) {
                            revokeRecipient(recipient.hostName)
                        }
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityIdentifier("sops-recipient-\(recipient.hostName)")
                }
            }

            TextField("Host name", text: $recipientHostName)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .accessibilityIdentifier("recipient-host-name")
            TextField("Age public key", text: $recipientPublicKey)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .font(.caption.monospaced())
                .accessibilityIdentifier("recipient-public-key")

            Button("Enroll Recipient", systemImage: "person.badge.key") {
                enrollRecipient()
            }
            .disabled(recipientInputIsEmpty)
            .accessibilityIdentifier("enroll-sops-recipient")

            Button("Rotate Recipient", systemImage: "arrow.triangle.2.circlepath") {
                rotateRecipient()
            }
            .disabled(recipientInputIsEmpty)
            .accessibilityIdentifier("rotate-sops-recipient")

            if let error = lifecycleInputError
                ?? model.sopsRecipientError
                ?? model.secretLifecycleError
            {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("sops-recipient-error")
            }
        }
    }

    private var recipientInputIsEmpty: Bool {
        recipientHostName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || recipientPublicKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private enum LifecycleAction {
        case enroll(hostName: String, publicKey: String)
        case rotate(hostName: String, publicKey: String)
        case revoke(hostName: String)
    }

    private func enrollRecipient() {
        applyLifecycle(
            .enroll(hostName: recipientHostName, publicKey: recipientPublicKey)
        )
    }

    private func rotateRecipient() {
        applyLifecycle(
            .rotate(hostName: recipientHostName, publicKey: recipientPublicKey)
        )
    }

    private func revokeRecipient(_ hostName: String) {
        applyLifecycle(.revoke(hostName: hostName))
    }

    private func applyLifecycle(_ action: LifecycleAction) {
        lifecycleInputError = nil
        Task {
            do {
                let roster = SopsRecipientRoster(recipients: model.sopsRecipientList)
                let plan: SecretLifecyclePlan
                switch action {
                case .enroll(let hostName, let publicKey):
                    plan = try SecretLifecyclePlanner.planEnrollment(
                        roster: roster,
                        hostName: hostName,
                        publicKey: publicKey
                    )
                case .rotate(let hostName, let publicKey):
                    plan = try SecretLifecyclePlanner.planRotation(
                        roster: roster,
                        hostName: hostName,
                        newPublicKey: publicKey
                    )
                case .revoke(let hostName):
                    plan = try SecretLifecyclePlanner.planRevocation(
                        roster: roster,
                        hostName: hostName
                    )
                }
                if await model.applySecretLifecycle(plan) {
                    recipientHostName = ""
                    recipientPublicKey = ""
                }
            } catch {
                lifecycleInputError = (error as? LocalizedError)?.errorDescription
                    ?? error.localizedDescription
            }
        }
    }

    private func lifecycleReceiptSection(
        _ receipt: SecretLifecycleReceipt
    ) -> some View {
        Section("Secret Lifecycle") {
            HStack {
                Text("Change")
                Spacer(minLength: 8)
                Text(Self.describe(receipt.plan.change))
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("secret-lifecycle-change")
            }
            ForEach(receipt.rewrittenFiles, id: \.self) { path in
                Text(path)
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
            }
        }
    }

    private static func describe(_ change: SecretRecipientChange) -> String {
        switch change {
        case .enrolled(let hostName, _):
            return "Enrolled \(hostName)"
        case .rotated(let hostName, _, _):
            return "Rotated \(hostName)"
        case .revoked(let hostName, _):
            return "Revoked \(hostName)"
        }
    }

    private var showsSecretMigrationSection: Bool {
        model.pendingSecretMigrationRequest != nil
            || model.secretMigrationError != nil
            || model.secretMigrationDiscoveryError != nil
    }

    private var secretMigrationSection: some View {
        Section("Secret Migration") {
            if let request = model.pendingSecretMigrationRequest {
                Text(
                    "Move the legacy shared secrets into fresh per-host files "
                        + "encrypted to each host recipient."
                )
                .font(.caption)
                .foregroundStyle(.secondary)

                LabeledContent(
                    "Target Hosts",
                    value: request.hosts.map(\.hostName).joined(separator: ", ")
                )
                LabeledContent(
                    "Legacy Secrets",
                    value: request.legacySecrets.joined(separator: ", ")
                )

                Button("Migrate Legacy Secrets", systemImage: "arrow.triangle.branch") {
                    Task { await model.migrateLegacySecrets(request) }
                }
                .accessibilityIdentifier("migrate-legacy-secrets")
            }

            if let error = model.secretMigrationError
                ?? model.secretMigrationDiscoveryError
            {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("secret-migration-error")
            }
        }
    }

    private func secretMigrationReceiptSection(
        _ receipt: SecretMigrationReceipt
    ) -> some View {
        Section("Migration Receipt") {
            Text("Files: \(receipt.writtenFiles.joined(separator: ", "))")
                .font(.caption.monospaced())
                .accessibilityIdentifier("secret-migration-files")
            Text("Verified Hosts: \(receipt.verifiedHosts.joined(separator: ", "))")
                .font(.caption)
                .foregroundStyle(.secondary)
                .accessibilityIdentifier("secret-migration-hosts")
            Text(
                "Migrated Secrets: "
                    + receipt.plan.migratedSecrets.joined(separator: ", ")
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier("secret-migration-secrets")
        }
    }

    private func recoverySection(_ code: RecoveryCode) -> some View {
        Section("Recovery Code") {
            VStack(alignment: .leading, spacing: 12) {
                RecoveryQRCodeView(payload: code.payload)
                    .frame(width: 220, height: 220)
                    .frame(maxWidth: .infinity)

                Text(code.payload)
                    .font(.caption.monospaced())
                    .textSelection(.disabled)

                Button("Hide Now", role: .destructive) {
                    model.hideRecoveryCode()
                }
                .accessibilityIdentifier("hide-recovery-code")
            }
            .privacySensitive()
        }
    }
}

/// Renders the recovery payload as a QR image at a pixel-sharp scale.
private struct RecoveryQRCodeView: View {
    let payload: String

    var body: some View {
        if let image = Self.makeImage(payload: payload) {
            Image(uiImage: image)
                .interpolation(.none)
                .resizable()
                .scaledToFit()
                .accessibilityLabel("Recovery QR code")
        } else {
            Image(systemName: "qrcode")
                .resizable()
                .scaledToFit()
                .foregroundStyle(.secondary)
                .accessibilityLabel("Recovery QR placeholder")
        }
    }

    private static func makeImage(payload: String) -> UIImage? {
        guard let data = payload.data(using: .utf8) else { return nil }
        let filter = CIFilter.qrCodeGenerator()
        filter.message = data
        filter.correctionLevel = "M"
        guard let output = filter.outputImage else { return nil }
        let extent = output.extent
        let scale = max(1, floor(220 / max(extent.width, 1)))
        let scaled = output.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
        let context = CIContext()
        guard let cgImage = context.createCGImage(scaled, from: scaled.extent) else { return nil }
        return UIImage(cgImage: cgImage)
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(arguments: ["-anixFixture", "-anixSkipBootstrap"])
    NavigationStack {
        SecretsView()
    }
    .environment(fixtures.makeModel())
}
#endif
