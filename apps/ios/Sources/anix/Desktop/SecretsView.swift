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

    var body: some View {
        NavigationStack {
            Form {
                keySection
                sopsRecipientsSection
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
                            let hostName = recipient.hostName
                            Task { await model.removeSopsRecipient(hostName: hostName) }
                        }
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityIdentifier("sops-recipient-\(recipient.hostName)")
                }
            }

            TextField("Host name", text: $recipientHostName)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            TextField("Age public key", text: $recipientPublicKey)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .font(.caption.monospaced())

            Button("Enroll Recipient", systemImage: "person.badge.key") {
                let hostName = recipientHostName
                let publicKey = recipientPublicKey
                Task {
                    await model.addSopsRecipient(hostName: hostName, publicKey: publicKey)
                    if model.sopsRecipientError == nil {
                        recipientHostName = ""
                        recipientPublicKey = ""
                    }
                }
            }
            .disabled(
                recipientHostName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    || recipientPublicKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            )
            .accessibilityIdentifier("enroll-sops-recipient")

            if let error = model.sopsRecipientError {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("sops-recipient-error")
            }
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
    SecretsView()
        .environment(fixtures.makeModel())
}
#endif
