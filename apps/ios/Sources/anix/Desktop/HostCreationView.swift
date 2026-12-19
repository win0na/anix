import AnixShell
import SwiftUI

/// Creates a host entry seeded from the account defaults the user reviews
/// before creating it. Later default changes do not rewrite existing hosts.
struct HostCreationView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    let accountDefaults: any AccountDefaultsStoring
    @State private var hostName = ""
    @State private var kind: HostKind = .nixos
    @State private var defaults = HostCreationDefaults()
    @State private var errorMessage: String?
    @State private var isCreating = false
    @State private var hasLoadedDefaults = false

    var body: some View {
        NavigationStack {
            Form {
                Section("Host") {
                    TextField("Host name", text: $hostName)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("host-creation-name")
                    Picker("Kind", selection: $kind) {
                        ForEach(HostKind.allCases, id: \.rawValue) { kind in
                            Text(kind.displayName).tag(kind)
                        }
                    }
                    .accessibilityIdentifier("host-creation-kind")
                }

                Section("Seeded Defaults") {
                    LabeledContent("Login", value: defaults.login(for: kind) ?? "None")
                    LabeledContent("Projects", value: defaults.projectsDir ?? "Unset")
                    LabeledContent("Time Zone", value: defaults.timeZone ?? "Unset")
                    LabeledContent(
                        "Modules",
                        value: defaults.modules.isEmpty ? "Unset" : defaults.modules.joined(separator: ", ")
                    )
                    LabeledContent(
                        "Secret References",
                        value: secretReferencesText
                    )
                    LabeledContent("Tailscale", value: defaults.tailscale.map(enabledText) ?? "Unset")
                    LabeledContent("Rex", value: defaults.rex.map(enabledText) ?? "Unset")
                    LabeledContent("Cache", value: defaults.cache.map(enabledText) ?? "Unset")
                    LabeledContent(
                        "Remote Builders",
                        value: defaults.remoteBuilders.isEmpty
                            ? "Unset"
                            : defaults.remoteBuilders.joined(separator: ", ")
                    )
                }

                if let errorMessage {
                    Section {
                        Label(errorMessage, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.red)
                            .accessibilityIdentifier("host-creation-error")
                    }
                }
            }
            .navigationTitle("New Host")
            .navigationBarTitleDisplayMode(.inline)
            .accessibilityIdentifier("host-creation-view")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Create") {
                        createHost()
                    }
                    .disabled(hostName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || isCreating)
                    .accessibilityIdentifier("host-creation-create")
                }
            }
            .task {
                await loadDefaults()
            }
        }
    }

    private var secretReferencesText: String {
        guard !defaults.secretReferences.isEmpty else { return "Unset" }
        return defaults.secretReferences.keys.sorted().map { key in
            "\(key)=\(defaults.secretReferences[key] ?? "")"
        }.joined(separator: ", ")
    }

    private func enabledText(_ enabled: Bool) -> String {
        enabled ? "Enabled" : "Disabled"
    }

    private func loadDefaults() async {
        guard !hasLoadedDefaults else { return }
        hasLoadedDefaults = true
        do {
            let document = try await accountDefaults.load()
            try AccountDefaultsSync.validate(document, source: "account defaults")
            defaults = try HostCreationDefaults(accountDefaults: document)
        } catch {
            errorMessage = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
        }
    }

    private func createHost() {
        guard !isCreating else { return }
        isCreating = true
        errorMessage = nil
        Task {
            let created = await model.createHost(
                defaults: defaults,
                hostName: hostName,
                kind: kind
            )
            isCreating = false
            if created {
                dismiss()
            } else {
                errorMessage = model.hostCreationError
            }
        }
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(
        arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
    )
    HostCreationView(accountDefaults: fixtures.accountDefaults)
        .environment(fixtures.makeModel())
}
#endif
