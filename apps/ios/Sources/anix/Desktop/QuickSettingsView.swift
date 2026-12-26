import AnixShell
import SwiftUI

/// Runtime controls and device summary opened from the top panel.
struct QuickSettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dismissWindow) private var dismissWindow
    @State private var runtimeOperationInFlight = false

    var body: some View {
        NavigationStack {
            Form {
                runtimeSection
                defaultsSection
                bootstrapSection
                deviceSection
                secretsSection
                brokerSection
                repositorySection
            }
            .navigationTitle("Quick Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
    }

    private var runtimeSection: some View {
        Section("Runtime") {
            LabeledContent("State", value: model.runtimeState.displayName)

            HStack {
                Button("Start") {
                    Task {
                        runtimeOperationInFlight = true
                        defer { runtimeOperationInFlight = false }
                        await model.startRuntime()
                    }
                }
                .disabled(runtimeOperationInFlight || model.runtimeState == .stopping)
                Button("Stop") {
                    Task {
                        runtimeOperationInFlight = true
                        defer { runtimeOperationInFlight = false }
                        await model.stopRuntime()
                    }
                }
                .disabled(runtimeOperationInFlight || model.runtimeState == .stopping)
                Button("Reset", role: .destructive) {
                    Task {
                        runtimeOperationInFlight = true
                        defer { runtimeOperationInFlight = false }
                        let windows = await model.resetRuntime()
                        for window in windows {
                            dismissWindow(id: SceneID.guestWindow, value: window)
                        }
                    }
                }
                .disabled(runtimeOperationInFlight || model.runtimeState == .stopping)
            }
            .buttonStyle(.bordered)

            NavigationLink {
                RuntimeSettingsView(
                    service: model.runtimeSettings,
                    capabilities: model.capabilities,
                    onSaved: { await model.runtimeSettingsDidChange() }
                )
            } label: {
                Label("Runtime Settings", systemImage: "slider.horizontal.3")
            }
            .accessibilityIdentifier("runtime-settings-link")
        }
    }

    private var defaultsSection: some View {
        Section("Account Defaults") {
            NavigationLink {
                AccountDefaultsView(store: model.accountDefaults)
            } label: {
                Label("Account Defaults", systemImage: "person.text.rectangle")
            }
            .accessibilityIdentifier("account-defaults-link")
        }
    }

    private var bootstrapSection: some View {
        Section("Bootstrap") {
            switch model.bootstrapState {
            case .idle:
                Button("Start Bootstrap") {
                    Task { await model.startBootstrap() }
                }
            case .running(let progress):
                ProgressView(value: progress.fraction) {
                    Text(progress.message)
                }
            case .failed(let message):
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Button("Retry") {
                    Task { await model.retryBootstrap() }
                }
            case .complete:
                Label("Complete", systemImage: "checkmark.circle.fill")
                    .foregroundStyle(.green)
            }
        }
    }

    private var deviceSection: some View {
        Section("This Device") {
            LabeledContent("Host name", value: model.deviceHostName)
            LabeledContent("Device key", value: model.hasDeviceAgeKey ? "Ready" : "Missing")
            LabeledContent("Hosts", value: "\(model.hosts.count)")
            if !model.biometricsEnabled {
                Label("Biometrics disabled by launch argument", systemImage: "faceid")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Button("Refresh Hosts", systemImage: "arrow.clockwise") {
                Task { await model.refreshHosts() }
            }
        }
    }

    private var secretsSection: some View {
        Section("Secrets") {
            LabeledContent("Device age key", value: model.hasDeviceAgeKey ? "Ready" : "Missing")
            NavigationLink {
                SecretsView()
            } label: {
                Label("Secrets", systemImage: "key")
            }
            .accessibilityIdentifier("secrets-link")
        }
    }

    private var brokerSection: some View {
        Section("Secret Broker") {
            NavigationLink {
                SecretBrokerView()
            } label: {
                Label("Secret Broker", systemImage: "key.radiowaves.forward")
            }
            .accessibilityIdentifier("secret-broker-link")
        }
    }

    private var repositorySection: some View {
        Section("Config Repository") {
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
            NavigationLink {
                ConfigRepositorySettingsView()
            } label: {
                Label("Manage Repositories", systemImage: "folder.badge.gearshape")
            }
            .accessibilityIdentifier("config-repositories-link")
        }
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(arguments: ["-anixFixture", "-anixSkipBootstrap"])
    QuickSettingsView()
        .environment(fixtures.makeModel())
}
#endif
