import AnixShell
import SwiftUI

/// Host inventory and status, opened from the dock or the hub launcher.
struct HostManagerView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                hostsSection
                statusSection
            }
            .navigationTitle("Hosts")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
    }

    private var hostsSection: some View {
        Section("Hosts") {
            if model.hosts.isEmpty {
                ContentUnavailableView(
                    "No Hosts",
                    systemImage: "server.rack",
                    description: Text("Add hosts to the config inventory to manage them here.")
                )
            } else {
                ForEach(model.hosts) { host in
                    Button {
                        model.activeHostID = host.id
                    } label: {
                        HStack(spacing: 10) {
                            Circle()
                                .fill(host.status.indicatorColor)
                                .frame(width: 8, height: 8)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(host.name)
                                    .foregroundStyle(.primary)
                                Text(host.kind.displayName)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            if host.id == model.activeHostID {
                                Image(systemName: "checkmark.circle.fill")
                                    .foregroundStyle(.tint)
                            }
                        }
                    }
                    .buttonStyle(.plain)
                }
            }

            Button("Refresh", systemImage: "arrow.clockwise") {
                Task { await model.refreshHosts() }
            }
        }
    }

    private var statusSection: some View {
        Section("Status") {
            LabeledContent("Network", value: model.systemStatus.networkAvailable ? "Available" : "Unavailable")
            LabeledContent("Runtime", value: model.runtimeState.displayName)
            LabeledContent("Bootstrap", value: bootstrapSummary)
        }
    }

    private var bootstrapSummary: String {
        switch model.bootstrapState {
        case .idle: "Idle"
        case .running(let progress): progress.message
        case .failed: "Failed"
        case .complete: "Complete"
        }
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(
        arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
    )
    HostManagerView()
        .environment(fixtures.makeModel())
}
#endif
