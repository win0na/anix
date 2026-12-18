import AnixShell
import SwiftUI

/// Slide-over management surface for hosts, repositories, secrets, and
/// runtime settings. The top panel and dock stay outside this sidebar.
struct ManagementSidebar: View {
    @Environment(AppModel.self) private var model
    @Binding var isHostManagerPresented: Bool
    @Binding var isQuickSettingsPresented: Bool

    var body: some View {
        NavigationStack {
            List {
                hostsSection
                repositorySection
                secretsSection
                runtimeSection
            }
            .navigationTitle("Management")
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    private var hostsSection: some View {
        Section("Hosts") {
            if model.hosts.isEmpty {
                Text("No hosts in the inventory yet.")
                    .foregroundStyle(.secondary)
            } else {
                ForEach(model.hosts.prefix(4)) { host in
                    HStack(spacing: 10) {
                        Circle()
                            .fill(host.status.indicatorColor)
                            .frame(width: 8, height: 8)
                        Text(host.name)
                            .lineLimit(1)
                        Spacer(minLength: 8)
                        Text(host.status.displayName)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }

            Button("Host Manager", systemImage: "server.rack") {
                isHostManagerPresented = true
            }
            .accessibilityIdentifier("management-host-manager")
        }
    }

    private var repositorySection: some View {
        Section("Config Repository") {
            if let repository = model.activeRepository {
                LabeledContent("Name", value: repository.displayName)
                LabeledContent("Location", value: repository.location)
            } else {
                Text("No active config repository.")
                    .foregroundStyle(.secondary)
            }

            NavigationLink {
                ConfigRepositorySettingsView()
            } label: {
                Label("Manage Repositories", systemImage: "folder.badge.gearshape")
            }
            .accessibilityIdentifier("management-repositories")
        }
    }

    private var secretsSection: some View {
        Section("Secrets") {
            LabeledContent(
                "Device age key",
                value: model.hasDeviceAgeKey ? "Ready" : "Missing"
            )
            NavigationLink {
                SecretsView()
            } label: {
                Label("Secrets", systemImage: "key")
            }
            .accessibilityIdentifier("management-secrets")
        }
    }

    private var runtimeSection: some View {
        Section("Runtime") {
            LabeledContent("State", value: model.runtimeState.displayName)

            NavigationLink {
                RuntimeSettingsView(
                    service: model.runtimeSettings,
                    capabilities: model.capabilities
                )
            } label: {
                Label("Runtime Settings", systemImage: "slider.horizontal.3")
            }
            .accessibilityIdentifier("management-runtime-settings")

            Button("Quick Settings", systemImage: "gearshape") {
                isQuickSettingsPresented = true
            }
            .accessibilityIdentifier("management-quick-settings")
        }
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(
        arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
    )
    ManagementSidebar(
        isHostManagerPresented: .constant(false),
        isQuickSettingsPresented: .constant(false)
    )
    .environment(fixtures.makeModel())
}
#endif
