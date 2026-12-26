import AnixShell
import SwiftUI
import UniformTypeIdentifiers

/// Manages document-picker security-scoped bookmarks for iCloud Drive folders
/// that can be mounted into the guest.
struct DriveBookmarksView: View {
    @State private var model: DriveBookmarkModel
    @State private var isImporterPresented = false
    @Environment(\.dismiss) private var dismiss

    init(service: any DriveBookmarkServicing) {
        _model = State(initialValue: DriveBookmarkModel(service: service))
    }

    var body: some View {
        Form {
            introSection
            if !model.mounts.isEmpty {
                mountsSection
            }
        }
        .navigationTitle("Drive Mounts")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") { dismiss() }
            }
        }
        .task {
            await model.load()
        }
        .fileImporter(
            isPresented: $isImporterPresented,
            allowedContentTypes: [.folder],
            allowsMultipleSelection: false
        ) { result in
            switch result {
            case .success(let urls):
                guard let url = urls.first else { return }
                Task { @MainActor in
                    let didAccess = url.startAccessingSecurityScopedResource()
                    defer {
                        if didAccess {
                            url.stopAccessingSecurityScopedResource()
                        }
                    }
                    do {
                        let data = try url.bookmarkData(
                            options: .minimalBookmark,
                            includingResourceValuesForKeys: nil,
                            relativeTo: nil
                        )
                        await model.add(
                            displayName: url.lastPathComponent,
                            bookmarkData: data
                        )
                    } catch {
                        model.reportPickerError(error)
                    }
                }
            case .failure(let error):
                Task { @MainActor in
                    model.reportPickerError(error)
                }
            }
        }
    }

    private var introSection: some View {
        Section("Folder Bookmarks") {
            Text(
                "iCloud Drive folders reach the guest only through document-picker "
                    + "security-scoped bookmarks. The guest cannot reach the rest of "
                    + "iCloud Drive."
            )
            .font(.caption)
            .foregroundStyle(.secondary)

            Button("Add Folder Bookmark", systemImage: "folder.badge.plus") {
                model.clearError()
                isImporterPresented = true
            }
            .disabled(model.isWorking)
            .accessibilityIdentifier("add-drive-bookmark")

            if let error = model.errorMessage {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .lineLimit(4)
                    .accessibilityIdentifier("drive-bookmark-error")
            }
        }
    }

    private var mountsSection: some View {
        Section("Mounted Folders") {
            ForEach(model.mounts) { mount in
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        Image(systemName: "folder.badge.gearshape")
                            .foregroundStyle(mount.isStale ? Color.orange : Color.accentColor)
                        Text(mount.displayName)
                            .font(.headline)
                            .lineLimit(2)
                            .truncationMode(.middle)
                            .accessibilityIdentifier("drive-mount-\(mount.id)")
                        Spacer(minLength: 4)
                        if mount.isStale {
                            Text("Stale")
                                .font(.caption)
                                .foregroundStyle(.orange)
                                .lineLimit(1)
                                .fixedSize(horizontal: true, vertical: false)
                        }
                    }

                    Text(
                        mount.isStale
                            ? "Bookmark is stale — refresh access."
                            : "Security-scoped access ready"
                    )
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("drive-status-\(mount.id)")

                    HStack(spacing: 12) {
                        Button("Refresh", systemImage: "arrow.clockwise") {
                            Task { await model.refresh(id: mount.id) }
                        }
                        .disabled(model.isWorking)
                        .accessibilityIdentifier("refresh-drive-\(mount.id)")

                        Button("Remove", systemImage: "trash", role: .destructive) {
                            Task { await model.remove(id: mount.id) }
                        }
                        .disabled(model.isWorking)
                        .accessibilityIdentifier("remove-drive-\(mount.id)")
                    }
                    .buttonStyle(.bordered)
                    .font(.caption)
                }
                .padding(.vertical, 2)
            }
        }
    }
}
