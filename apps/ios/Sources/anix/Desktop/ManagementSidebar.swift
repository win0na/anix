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
                defaultsSection
                secretsSection
                runtimeSection
                backupSection
                filesSection
                clipboardSection
                notificationsSection
                mediaSection
                auditSection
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
                    Button {
                        model.activeHostID = host.id
                        model.pendingHostManagerHostID = host.id
                        model.pendingHostManagerHostName = nil
                        isHostManagerPresented = true
                    } label: {
                        HStack(spacing: 10) {
                            Circle()
                                .fill(host.status.indicatorColor)
                                .frame(width: 8, height: 8)
                                .accessibilityHidden(true)
                            Text(host.name)
                                .lineLimit(1)
                                .truncationMode(.middle)
                            Spacer(minLength: 8)
                            Text(host.status.displayName)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                            Image(systemName: "gearshape")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .accessibilityHidden(true)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(PressableButtonStyle())
                    .accessibilityLabel("\(host.name) host settings")
                    .accessibilityValue(host.status.displayName)
                    .accessibilityIdentifier("management-host-\(host.id)")
                }
                if model.hosts.count > 4 {
                    Text("\((model.hosts.count - 4).formatted()) more hosts in Host Manager")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            Button("Host Manager", systemImage: "server.rack") {
                model.pendingHostManagerHostID = nil
                model.pendingHostManagerHostName = nil
                isHostManagerPresented = true
            }
            .accessibilityIdentifier("management-host-manager")
        }
    }

    private var repositorySection: some View {
        Section("Config Repository") {
            if let repository = model.activeRepository {
                LabeledContent("Name") {
                    Text(repository.displayName)
                        .lineLimit(2)
                        .multilineTextAlignment(.trailing)
                }
                LabeledContent("Location") {
                    Text(repository.location)
                        .lineLimit(2)
                        .truncationMode(.middle)
                        .multilineTextAlignment(.trailing)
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
            .accessibilityIdentifier("management-repositories")
        }
    }

    private var defaultsSection: some View {
        Section("Account Defaults") {
            NavigationLink {
                AccountDefaultsView(store: model.accountDefaults)
            } label: {
                Label("Account Defaults", systemImage: "person.text.rectangle")
            }
            .accessibilityIdentifier("management-account-defaults")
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

            NavigationLink {
                SecretBrokerView()
            } label: {
                Label("Secret Broker", systemImage: "key.radiowaves.forward")
            }
            .accessibilityIdentifier("management-secret-broker")
        }
    }

    private var runtimeSection: some View {
        Section("Runtime") {
            LabeledContent("State", value: model.runtimeState.displayName)

            LabeledContent(
                "Background Keep Alive",
                value: model.backgroundKeepAlivePhase.displayName
            )
            .accessibilityIdentifier("management-background-keepalive")

            if let error = model.backgroundKeepAliveError {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .lineLimit(2)
                    .accessibilityIdentifier("management-background-keepalive-error")
            }

            NavigationLink {
                RuntimeSettingsView(
                    service: model.runtimeSettings,
                    capabilities: model.capabilities,
                    onSaved: { await model.refreshBackgroundKeepAlive() }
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

    private var backupSection: some View {
        Section("Backup") {
            LabeledContent("Snapshots", value: "\(model.backupReceipts.count.formatted())")

            NavigationLink {
                BackupView()
            } label: {
                Label("Guest Home Backup", systemImage: "icloud.and.arrow.up")
            }
            .accessibilityIdentifier("management-backup")
        }
    }

    private var filesSection: some View {
        Section("Files") {
            LabeledContent("iCloud Drive", value: "Bookmarks only")

            NavigationLink {
                DriveBookmarksView(service: model.driveBookmarks)
            } label: {
                Label("Drive Mounts", systemImage: "externaldrive.connected.to.line.below")
            }
            .accessibilityIdentifier("management-drive-bookmarks")
        }
    }

    private var clipboardSection: some View {
        Section("Clipboard") {
            NavigationLink {
                ClipboardView(service: model.clipboard)
            } label: {
                Label("Shared Clipboard", systemImage: "doc.on.clipboard")
            }
            .accessibilityIdentifier("management-clipboard")
        }
    }

    private var notificationsSection: some View {
        Section("Notifications") {
            NavigationLink {
                NotificationsView(service: model.notifications)
            } label: {
                Label("Notifications", systemImage: "bell")
            }
            .accessibilityIdentifier("management-notifications")
        }
    }

    private var mediaSection: some View {
        Section("Media") {
            NavigationLink {
                MediaSessionView()
            } label: {
                Label("Now Playing", systemImage: "music.note")
            }
            .accessibilityIdentifier("management-media")
        }
    }

    private var auditSection: some View {
        Section("Audit") {
            LabeledContent("Events", value: "\(model.auditTrail.events.count.formatted())")

            NavigationLink {
                AuditLogView()
            } label: {
                Label("Audit Log", systemImage: "list.bullet.rectangle")
            }
            .accessibilityIdentifier("management-audit-log")
        }
    }
}

/// Slide-over overlay for the management sidebar. The host view places it
/// over its content area so the desktop top panel and dock stay visible.
struct ManagementSidebarOverlay: View {
    @Binding var isPresented: Bool
    @Binding var isHostManagerPresented: Bool
    @Binding var isQuickSettingsPresented: Bool
    var width: CGFloat = 340

    var body: some View {
        ZStack(alignment: .trailing) {
            Rectangle()
                .fill(.black.opacity(0.16))
                .contentShape(Rectangle())
                .onTapGesture {
                    isPresented = false
                }
                .accessibilityHidden(true)

            ManagementSidebar(
                isHostManagerPresented: $isHostManagerPresented,
                isQuickSettingsPresented: $isQuickSettingsPresented
            )
            .frame(width: width)
            .frame(maxHeight: .infinity)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 22))
            .clipShape(RoundedRectangle(cornerRadius: 22))
            .overlay {
                RoundedRectangle(cornerRadius: 22)
                    .strokeBorder(.separator, lineWidth: 0.5)
            }
            .shadow(color: .black.opacity(0.18), radius: 18, x: -4, y: 2)
            .padding(.vertical, 10)
            .padding(.trailing, 10)
            .accessibilityIdentifier("managementSidebar")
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
