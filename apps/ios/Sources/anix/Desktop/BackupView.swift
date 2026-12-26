import AnixShell
import SwiftUI

/// App-managed backup of guest home files, runtime settings, and the config
/// repository location. Secrets, runtime images, and the Nix store stay out.
struct BackupView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        Form {
            backupSection
            if let receipt = model.latestBackupReceipt {
                latestSection(receipt)
            }
            if !model.backupReceipts.isEmpty {
                historySection
            }
        }
        .navigationTitle("Backup")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") { dismiss() }
            }
        }
    }

    private var backupSection: some View {
        Section("Guest Home") {
            Text(
                "Backs up guest home files, runtime settings, and the config "
                    + "repository location. Secrets, rootfs, and the Nix store "
                    + "are excluded."
            )
            .font(.caption)
            .foregroundStyle(.secondary)

            Button(
                model.isBackingUp ? "Backing Up…" : "Back Up Guest Home",
                systemImage: "icloud.and.arrow.up"
            ) {
                Task { await model.createGuestHomeBackup() }
            }
            .disabled(model.isBackingUp)
            .accessibilityIdentifier("create-backup")

            if let error = model.backupError {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("backup-error")
            }
        }
    }

    private func latestSection(_ receipt: BackupReceipt) -> some View {
        Section("Latest Backup") {
            Text("Destination: \(receipt.destination.displayName)")
                .accessibilityIdentifier("backup-destination")
            Text("File: \(receipt.fileName)")
                .font(.caption.monospaced())
                .accessibilityIdentifier("backup-file")
            Text("Files: \(receipt.manifest.files.count)")
                .accessibilityIdentifier("backup-file-count")
            Text("Bytes: \(receipt.totalBytes)")
                .font(.caption)
                .foregroundStyle(.secondary)
                .accessibilityIdentifier("backup-total-bytes")
            if receipt.isConflictCopy {
                Text("Saved as a conflict copy")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("backup-conflict-copy")
            }
            if let reason = receipt.iCloudUnavailableReason {
                Text("iCloud unavailable: \(reason)")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("backup-icloud-fallback")
            }
        }
    }

    private var historySection: some View {
        Section("Stored Backups") {
            ForEach(model.backupReceipts, id: \.fileName) { receipt in
                VStack(alignment: .leading, spacing: 2) {
                    Text(receipt.fileName)
                        .font(.caption.monospaced())
                    Text(
                        "\(receipt.destination.displayName) · "
                            + "\(receipt.manifest.files.count) files"
                    )
                    .font(.caption)
                    .foregroundStyle(.secondary)
                }
            }
        }
    }
}
