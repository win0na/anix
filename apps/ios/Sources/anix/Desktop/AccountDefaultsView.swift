import AnixShell
import SwiftUI

/// Edits account defaults used when creating a new host or device entry.
struct AccountDefaultsView: View {
    @State private var model: AccountDefaultsModel

    init(store: any AccountDefaultsStoring, clock: (any Clock)? = nil) {
        _model = State(initialValue: AccountDefaultsModel(store: store, clock: clock))
    }

    init(model: AccountDefaultsModel) {
        _model = State(initialValue: model)
    }

    var body: some View {
        Form {
            syncSection
            accountSection
            defaultsSection
            integrationsSection
            if let error = model.errorMessage {
                Section {
                    Label(error, systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                        .accessibilityIdentifier("account-defaults-error")
                }
            }
        }
        .navigationTitle("Account Defaults")
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("account-defaults-view")
        .task {
            if !model.hasLoaded {
                await model.load()
            }
        }
        .refreshable {
            await model.load()
        }
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Save") {
                    Task { _ = await model.save() }
                }
                .disabled(!model.isDirty || model.isBusy)
                .accessibilityIdentifier("account-defaults-save")
            }
        }
    }

    private var syncSection: some View {
        Section("Sync") {
            LabeledContent("Mode", value: availabilityText)
            if let result = model.lastSyncResult {
                LabeledContent("Last Sync", value: result.didSync ? "Synced" : "Local only")
            }
            if !model.conflictCopyKeys.isEmpty {
                ForEach(model.conflictCopyKeys, id: \.self) { key in
                    Label(key, systemImage: "doc.on.doc")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .accessibilityIdentifier("account-defaults-conflict")
                }
            }
            if model.isLoading || model.isSaving || model.isSyncing {
                HStack(spacing: 8) {
                    ProgressView()
                    Text(model.isSyncing ? "Syncing…" : "Working…")
                        .foregroundStyle(.secondary)
                }
            }
            Button("Sync Now", systemImage: "arrow.triangle.2.circlepath") {
                Task { _ = await model.sync() }
            }
            .disabled(model.isBusy)
            .accessibilityIdentifier("account-defaults-sync")
            if case .localOnly(let reason) = model.availability {
                Text(reason)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var accountSection: some View {
        Section("Account") {
            TextField("Linux login", text: stringBinding(for: .linuxLogin))
                .accessibilityIdentifier("defaults-linux-login")
            TextField("Mac login", text: stringBinding(for: .macLogin))
                .accessibilityIdentifier("defaults-mac-login")
            TextField("Projects directory", text: stringBinding(for: .projectsDir))
                .accessibilityIdentifier("defaults-projects-dir")
            TextField("Time zone", text: stringBinding(for: .timeZone))
                .accessibilityIdentifier("defaults-timezone")
        }
    }

    private var defaultsSection: some View {
        Section("New Host Defaults") {
            TextField("Modules (comma separated)", text: listBinding(for: .modules))
                .accessibilityIdentifier("defaults-modules")
            TextField(
                "Secret references (host=path)",
                text: mapBinding(for: .secretReferences)
            )
            .accessibilityIdentifier("defaults-secret-references")
            TextField(
                "Remote builders (comma separated)",
                text: listBinding(for: .remoteBuilders)
            )
            .accessibilityIdentifier("defaults-remote-builders")
        }
    }

    private var integrationsSection: some View {
        Section("Integrations") {
            Toggle("Tailscale", isOn: boolBinding(for: .tailscale))
            Toggle("Rex", isOn: boolBinding(for: .rex))
            Toggle("Cache", isOn: boolBinding(for: .cache))
        }
    }

    private var availabilityText: String {
        model.availability.isAvailable ? "iCloud" : "Local only"
    }

    private func stringBinding(for field: AccountDefaultField) -> Binding<String> {
        Binding(
            get: {
                if case .string(let value) = model.value(for: field) {
                    return value
                }
                return ""
            },
            set: { text in
                if text.isEmpty {
                    model.clear(field)
                } else {
                    model.set(.string(text), for: field)
                }
            }
        )
    }

    private func boolBinding(for field: AccountDefaultField) -> Binding<Bool> {
        Binding(
            get: {
                if case .bool(let flag) = model.value(for: field) {
                    return flag
                }
                return false
            },
            set: { flag in
                model.set(.bool(flag), for: field)
            }
        )
    }

    private func listBinding(for field: AccountDefaultField) -> Binding<String> {
        Binding(
            get: {
                if case .strings(let values) = model.value(for: field) {
                    return values.joined(separator: ", ")
                }
                return ""
            },
            set: { text in
                let values = text.split(separator: ",").map {
                    $0.trimmingCharacters(in: .whitespacesAndNewlines)
                }.filter { !$0.isEmpty }
                if values.isEmpty {
                    model.clear(field)
                } else {
                    model.set(.strings(values), for: field)
                }
            }
        )
    }

    private func mapBinding(for field: AccountDefaultField) -> Binding<String> {
        Binding(
            get: {
                guard case .stringMap(let map) = model.value(for: field) else { return "" }
                return map.keys.sorted().map { "\($0)=\(map[$0] ?? "")" }
                    .joined(separator: ", ")
            },
            set: { text in
                var map: [String: String] = [:]
                for item in text.split(separator: ",") {
                    let parts = item.split(separator: "=", maxSplits: 1)
                    guard parts.count == 2 else { continue }
                    let key = parts[0].trimmingCharacters(in: .whitespacesAndNewlines)
                    let value = parts[1].trimmingCharacters(in: .whitespacesAndNewlines)
                    if !key.isEmpty, !value.isEmpty {
                        map[key] = value
                    }
                }
                if map.isEmpty {
                    model.clear(field)
                } else {
                    model.set(.stringMap(map), for: field)
                }
            }
        )
    }
}

#if DEBUG
#Preview {
    let document = AccountDefaultsDocument(
        entries: [
            "linuxLogin": AccountDefaultsEntry(
                value: .string("wi"),
                updatedAt: Date(timeIntervalSince1970: 1_767_000_000)
            ),
        ]
    )
    AccountDefaultsView(
        model: AccountDefaultsModel(
            store: FixtureAccountDefaultsStore(document: document),
            clock: FixtureClock()
        )
    )
}
#endif
