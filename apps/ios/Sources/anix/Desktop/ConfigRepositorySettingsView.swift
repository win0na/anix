import AnixShell
import SwiftUI

/// Lists known config repository checkouts and lets the user switch between
/// them, clone another repository, or create one from the app template.
struct ConfigRepositorySettingsView: View {
    @Environment(AppModel.self) private var model

    @State private var newRepositoryName = ""
    @State private var cloneURL = ""

    var body: some View {
        Form {
            activeSection
            repositoriesSection
            if let error = model.configRepositoryError {
                Section {
                    Text(error)
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }
            createSection
            cloneSection
        }
        .navigationTitle("Config Repositories")
        .navigationBarTitleDisplayMode(.inline)
        .task {
            await model.refreshConfigRepositories()
        }
        .refreshable {
            await model.refreshConfigRepositories()
        }
    }

    private var activeSection: some View {
        Section("Active") {
            if let repository = model.activeRepository {
                LabeledContent("Name", value: repository.displayName)
                LabeledContent("Location", value: repository.location)
                if let remote = repository.remote {
                    LabeledContent("Remote", value: remote)
                }
            } else {
                Text("No active config repository.")
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var repositoriesSection: some View {
        Section("Repositories") {
            if model.configRepositories.isEmpty {
                Text("No repositories found.")
                    .foregroundStyle(.secondary)
            } else {
                ForEach(model.configRepositories) { repository in
                    let isActive = repository.id == model.activeRepository?.id
                    Button {
                        Task { await model.selectConfigRepository(repository) }
                    } label: {
                        HStack(spacing: 10) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(repository.displayName)
                                    .foregroundStyle(.primary)
                                Text(repository.location)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }
                            Spacer(minLength: 0)
                            if isActive {
                                Image(systemName: "checkmark")
                                    .foregroundStyle(.tint)
                            }
                        }
                    }
                    .disabled(isActive)
                    .accessibilityIdentifier("config-repository.\(repository.id)")
                }
            }
        }
    }

    private var createSection: some View {
        Section("Create Repository") {
            TextField("Repository name", text: $newRepositoryName)
                .textInputAutocapitalization(.words)
            Button("Create from Template") {
                let name = newRepositoryName
                Task {
                    await model.createAdditionalConfigRepository(displayName: name)
                    newRepositoryName = ""
                }
            }
            .disabled(newRepositoryName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }

    private var cloneSection: some View {
        Section("Clone Repository") {
            TextField("Remote URL", text: $cloneURL)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .keyboardType(.URL)
            Button("Clone") {
                let remote = cloneURL
                Task {
                    await model.cloneAdditionalConfigRepository(remote: remote)
                    cloneURL = ""
                }
            }
            .disabled(cloneURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }
}
