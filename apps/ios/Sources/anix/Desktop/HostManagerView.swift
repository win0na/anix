import AnixShell
import SwiftUI
import UIKit

/// Host inventory, health checks, live logs, and safe actions.
///
/// Wide layouts use a split view with the host list in the sidebar and the
/// selected host in the detail column. Compact layouts use a navigation stack
/// so the host list stays readable on iPhone and the detail pushes cleanly.
struct HostManagerView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    @State private var hub: HostHubModel
    @State private var path: [String]
    @State private var isRebuildConfirmationPresented = false
    @State private var isProvisioningPresented = false
    @State private var isEnrollmentPresented = false
    @State private var isHostCreationPresented = false

    init(service: any HostHubServicing) {
        _hub = State(initialValue: HostHubModel(service: service))
        _path = State(initialValue: [])
    }

    init(model: HostHubModel) {
        _hub = State(initialValue: model)
        _path = State(initialValue: [])
    }

    var body: some View {
        Group {
            if horizontalSizeClass == .compact {
                NavigationStack(path: $path) {
                    sidebar
                        .navigationDestination(for: String.self) { hostID in
                            detailView(hostID: hostID)
                        }
                }
            } else {
                NavigationSplitView {
                    sidebar
                } detail: {
                    detailView(hostID: hub.selectedHostID)
                }
                .navigationSplitViewStyle(.balanced)
            }
        }
        .task {
            if model.hostsState == .idle {
                await model.refreshHosts()
            }
            if let pendingName = model.pendingHostManagerHostName {
                model.pendingHostManagerHostName = nil
                if let host = model.hosts.first(where: { $0.name == pendingName }) {
                    model.activeHostID = host.id
                    model.pendingHostManagerHostID = host.id
                }
            }
            if horizontalSizeClass == .compact,
               path.isEmpty,
               let pending = model.pendingHostManagerHostID {
                path = [pending]
                model.pendingHostManagerHostID = nil
            }
            await syncHosts()
        }
        .onChange(of: model.hosts) { _, _ in
            Task { await syncHosts() }
        }
        .onChange(of: model.activeHostID) { _, hostID in
            guard let hostID else { return }
            Task { await hub.selectHost(hostID) }
        }
        .alert(
            "Rebuild \(confirmationHostName)?",
            isPresented: $isRebuildConfirmationPresented
        ) {
            TextField(
                "Type \(confirmationHostName) to confirm",
                text: confirmationTextBinding
            )
            Button("Rebuild", role: .destructive) {
                Task { _ = await hub.confirmRebuild() }
            }
            .disabled(!hub.canConfirmRebuild)
            Button("Cancel", role: .cancel) {
                hub.cancelConfirmation()
            }
        } message: {
            Text(
                "This replaces the active configuration on \(confirmationHostName). "
                    + "This action cannot be undone."
            )
        }
        .sheet(isPresented: $isProvisioningPresented) {
            ProvisioningView(
                service: model.hostProvisioning,
                audit: { action, hostName, details in
                    model.recordAudit(action, hostName: hostName, details: details)
                }
            )
                .environment(model)
        }
        .sheet(isPresented: $isHostCreationPresented) {
            HostCreationView(accountDefaults: model.accountDefaults)
                .environment(model)
        }
        .sheet(isPresented: $isEnrollmentPresented) {
            HostEnrollmentView(
                clock: SystemClock(),
                activeRepository: model.activeRepository,
                initialHostName: model.activeHost?.name ?? "",
                audit: { action, hostName, details in
                    model.recordAudit(action, hostName: hostName, details: details)
                }
            )
        }
    }

    // MARK: Sidebar

    private var sidebar: some View {
        List {
            hostsSection
            statusSection
        }
        .navigationTitle("Hosts")
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("Hosts")
        .toolbar {
            ToolbarItemGroup(placement: .primaryAction) {
                Button {
                    isHostCreationPresented = true
                } label: {
                    Label("New Host", systemImage: "plus.square")
                }
                .accessibilityLabel("New host")
                .accessibilityIdentifier("new-host")
                Button {
                    isProvisioningPresented = true
                } label: {
                    Label("Provision Host", systemImage: "plus")
                }
                .accessibilityLabel("Provision host")
                .accessibilityIdentifier("provision-host")
                Button {
                    isEnrollmentPresented = true
                } label: {
                    Label("Enroll Host", systemImage: "person.badge.key")
                }
                .accessibilityLabel("Enroll host")
                .accessibilityIdentifier("enroll-host")
            }
            ToolbarItem(placement: .confirmationAction) {
                if horizontalSizeClass == .compact {
                    Button("Done") { dismiss() }
                }
            }
        }
    }

    @ViewBuilder
    private var hostsSection: some View {
        Section("Hosts") {
            switch model.hostsState {
            case .loading:
                if model.hosts.isEmpty {
                    HStack(spacing: 8) {
                        ProgressView()
                        Text("Loading hosts…")
                            .foregroundStyle(.secondary)
                    }
                } else {
                    hostRows
                }
            case .failed(let message):
                if model.hosts.isEmpty {
                    ContentUnavailableView {
                        Label("Can’t Load Hosts", systemImage: "exclamationmark.triangle")
                    } description: {
                        Text(message)
                    } actions: {
                        Button("Retry") {
                            refreshHosts()
                        }
                    }
                } else {
                    hostRows
                    Label(message, systemImage: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
            case .idle, .loaded:
                if model.hosts.isEmpty {
                    ContentUnavailableView(
                        "No Hosts",
                        systemImage: "server.rack",
                        description: Text("Add hosts to the config inventory to manage them here.")
                    )
                } else {
                    hostRows
                }
            }

            Button("Refresh", systemImage: "arrow.clockwise") {
                refreshHosts()
            }
            .disabled(model.hostsState.isLoading)
            .accessibilityIdentifier("refresh-hosts")
        }
    }

    @ViewBuilder
    private var hostRows: some View {
        ForEach(model.hosts) { host in
            if horizontalSizeClass == .compact {
                NavigationLink(value: host.id) {
                    hostRow(host)
                }
                .accessibilityIdentifier("host-\(host.id)")
            } else {
                Button {
                    selectHost(host.id)
                } label: {
                    hostRow(host)
                }
                .buttonStyle(PressableButtonStyle())
                .accessibilityIdentifier("host-\(host.id)")
            }
        }
    }

    private func hostRow(_ host: HostSummary) -> some View {
        HStack(spacing: 10) {
            Circle()
                .fill(host.status.indicatorColor)
                .frame(width: 8, height: 8)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(host.name)
                    .foregroundStyle(.primary)
                    .lineLimit(2)
                    .truncationMode(.middle)
                Text(host.kind.displayName)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            Text(host.status.displayName)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            if host.id == model.activeHostID {
                Image(systemName: "checkmark.circle.fill")
                    .foregroundStyle(.tint)
                    .accessibilityHidden(true)
            }
        }
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
        .accessibilityLabel(
            "\(host.name), \(host.kind.displayName), \(host.status.displayName)"
        )
        .accessibilityValue(host.id == model.activeHostID ? "Selected" : "Not selected")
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

    // MARK: Detail

    @ViewBuilder
    private func detailView(hostID: String?) -> some View {
        let host = resolvedHost(for: hostID)
        Group {
            if let host {
                detailBody(host: host)
            } else {
                ContentUnavailableView(
                    "No Host Selected",
                    systemImage: "server.rack",
                    description: Text("Select a host from the list to view details, checks, and logs.")
                )
            }
        }
        .navigationTitle(host?.name ?? "Host")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") { dismiss() }
            }
        }
        .task(id: hostID ?? hub.selectedHostID) {
            guard let targetID = hostID ?? hub.selectedHostID else { return }
            if model.activeHostID != targetID {
                model.activeHostID = targetID
            }
            await hub.selectHost(targetID)
        }
    }

    @ViewBuilder
    private func detailBody(host: HostSummary) -> some View {
        if hub.loadState.isLoading && hub.detail == nil {
            ProgressView("Loading \(host.name)…")
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if case .failed(let message) = hub.loadState, hub.detail == nil {
            ContentUnavailableView {
                Label("Can’t Load Host", systemImage: "exclamationmark.triangle")
            } description: {
                Text(message)
            } actions: {
                Button("Retry") {
                    Task { await hub.reloadSelectedHost() }
                }
            }
        } else {
            List {
                overviewSection(host)
                actionsSection(host)
                doctorSection
                logsSection
            }
        }
    }

    private func resolvedHost(for hostID: String?) -> HostSummary? {
        if let hostID {
            if let host = model.hosts.first(where: { $0.id == hostID }) {
                return host
            }
            if let host = hub.hosts.first(where: { $0.id == hostID }) {
                return host
            }
        }
        return hub.selectedHost
    }

    // MARK: Overview

    @ViewBuilder
    private func overviewSection(_ host: HostSummary) -> some View {
        Section("Overview") {
            LabeledContent("Status") {
                HStack(spacing: 6) {
                    Circle()
                        .fill(host.status.indicatorColor)
                        .frame(width: 8, height: 8)
                        .accessibilityHidden(true)
                    Text(host.status.displayName)
                }
            }
            LabeledContent("Kind", value: host.kind.displayName)
            if let detail = hub.detail {
                LabeledContent("Address") {
                    Text(detail.overview.address)
                        .lineLimit(2)
                        .truncationMode(.middle)
                        .multilineTextAlignment(.trailing)
                }
                LabeledContent("Operating System", value: detail.overview.operatingSystem)
                LabeledContent("Architecture", value: detail.overview.architecture)
                LabeledContent("Uptime", value: detail.overview.uptime ?? "Unavailable")
                LabeledContent(
                    "Config Revision",
                    value: detail.overview.configRevision ?? "Unavailable"
                )
                LabeledContent("Last Seen", value: lastSeenText(detail.overview.lastSeen))
            } else {
                ProgressView("Loading details…")
            }
        }
        .accessibilityIdentifier("host-overview")
    }

    private func lastSeenText(_ date: Date?) -> String {
        guard let date else { return "Unknown" }
        return date.formatted(date: .abbreviated, time: .shortened)
    }

    // MARK: Actions

    @ViewBuilder
    private func actionsSection(_ host: HostSummary) -> some View {
        Section("Actions") {
            HStack(spacing: 12) {
                Button("Run Doctor", systemImage: "stethoscope") {
                    Task { _ = await hub.runDoctor() }
                }
                .buttonStyle(.bordered)
                .disabled(!hub.canRunDoctor)
                .accessibilityIdentifier("run-doctor")

                Button("Rebuild", systemImage: "hammer", role: .destructive) {
                    if hub.requestRebuild() {
                        isRebuildConfirmationPresented = true
                    }
                }
                .buttonStyle(.bordered)
                .disabled(!hub.canRequestRebuild)
                .accessibilityLabel("Rebuild \(host.name)")
                .accessibilityIdentifier("rebuild")
            }

            if let reason = hub.rebuildDisabledReason {
                Label(reason, systemImage: "lock")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("rebuild-disabled-reason")
            }

            actionStatusView

            if let message = hub.errorMessage {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                    Text(message)
                        .font(.caption)
                        .foregroundStyle(.primary)
                    Spacer(minLength: 8)
                    Button("Dismiss") {
                        hub.dismissError()
                    }
                    .font(.caption)
                }
            }
        }
        .accessibilityIdentifier("host-actions")
    }

    @ViewBuilder
    private var actionStatusView: some View {
        switch hub.actionState {
        case .idle:
            EmptyView()
        case .running(let kind):
            HStack(spacing: 8) {
                ProgressView()
                Text("\(kind.title) in progress…")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .accessibilityIdentifier("action-status")
        case .succeeded(let kind):
            Label("\(kind.title) completed.", systemImage: "checkmark.circle.fill")
                .font(.caption)
                .foregroundStyle(.green)
                .accessibilityIdentifier("action-status")
        case .failed(let kind, let message):
            Label("\(kind.title) failed: \(message)", systemImage: "xmark.octagon.fill")
                .font(.caption)
                .foregroundStyle(.red)
                .accessibilityIdentifier("action-status")
        }
    }

    // MARK: Doctor checks

    private var doctorSection: some View {
        Section {
            if hub.checks.isEmpty {
                Text("Run doctor to inspect this host.")
                    .foregroundStyle(.secondary)
            } else {
                ForEach(hub.checks) { check in
                    doctorRow(check)
                }
            }
        } header: {
            HStack {
                Text("Doctor Checks")
                Spacer()
                Text(hub.doctorStatusSummary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .accessibilityLabel("Doctor status: \(hub.doctorStatusSummary)")
                    .accessibilityIdentifier("doctor-status")
            }
        }
    }

    private func doctorRow(_ check: HostDoctorCheck) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: check.status.systemImage)
                .foregroundStyle(check.status.indicatorColor)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(check.title)
                    .font(.subheadline.weight(.medium))
                    .lineLimit(2)
                Text(check.detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(3)
            }
            Spacer(minLength: 0)
            Text(check.status.displayName)
                .font(.caption2.weight(.semibold))
                .foregroundStyle(check.status.indicatorColor)
                .lineLimit(1)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(
            "\(check.title), \(check.status.displayName). \(check.detail)"
        )
        .accessibilityIdentifier("doctor-check-\(check.id)")
    }

    // MARK: Logs

    private var logsSection: some View {
        Section {
            logControls
            logPane
        } header: {
            HStack {
                Text("Logs")
                Spacer()
                if hub.isLogFollowPaused {
                    Text("Paused · \(hub.bufferedLogCount.formatted()) buffered")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
        }
    }

    private var logControls: some View {
        HStack(spacing: 10) {
            Picker("Level", selection: logFilterBinding) {
                ForEach(HostLogFilter.allCases) { filter in
                    Text(filter.title).tag(filter)
                }
            }
            .pickerStyle(.menu)
            .accessibilityLabel("Log level")
            .accessibilityIdentifier("log-filter")

            Spacer(minLength: 4)

            Button {
                hub.toggleLogFollow()
            } label: {
                Label(
                    hub.isLogFollowPaused ? "Resume" : "Pause",
                    systemImage: hub.isLogFollowPaused ? "play.fill" : "pause.fill"
                )
            }
            .font(.caption)
            .buttonStyle(.bordered)
            .accessibilityLabel(
                hub.isLogFollowPaused
                    ? "Resume log following"
                    : "Pause log following"
            )
            .accessibilityIdentifier("pause-logs")

            Button("Clear", systemImage: "trash") {
                hub.clearLogs()
            }
            .font(.caption)
            .buttonStyle(.bordered)
            .disabled(hub.logs.isEmpty && hub.bufferedLogCount == 0)
            .accessibilityLabel("Clear logs")
            .accessibilityIdentifier("clear-logs")
        }
    }

    private var logPane: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 4) {
                    if hub.filteredLogs.isEmpty {
                        Text(hub.logs.isEmpty ? "No logs yet." : "No logs match this level.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .padding(.vertical, 4)
                    } else {
                        ForEach(hub.filteredLogs) { line in
                            Text(logLineText(line))
                                .font(.system(.caption, design: .monospaced))
                                .foregroundStyle(.primary)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .textSelection(.enabled)
                                .accessibilityLabel(
                                    "\(line.level.displayName): \(line.message)"
                                )
                        }
                    }
                    Color.clear
                        .frame(height: 1)
                        .id("host-log-bottom")
                }
                .padding(10)
            }
            .frame(maxWidth: .infinity, minHeight: 180, maxHeight: 280)
            .background(
                Color(uiColor: .secondarySystemBackground),
                in: RoundedRectangle(cornerRadius: 10)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 10)
                    .stroke(Color(uiColor: .separator), lineWidth: 0.5)
            )
            .onChange(of: hub.logs.count) { _, _ in
                guard !hub.isLogFollowPaused else { return }
                withAnimation(.easeOut(duration: 0.15)) {
                    proxy.scrollTo("host-log-bottom", anchor: .bottom)
                }
            }
            .accessibilityElement(children: .contain)
            .accessibilityLabel("Host logs")
            .accessibilityIdentifier("host-logs")
        }
    }

    private func logLineText(_ line: HostLogLine) -> String {
        let time = line.timestamp.formatted(date: .omitted, time: .standard)
        return "\(time) \(line.level.displayName.uppercased()) \(line.message)"
    }

    // MARK: Bindings and sync

    private var logFilterBinding: Binding<HostLogFilter> {
        Binding(
            get: { hub.logFilter },
            set: { hub.logFilter = $0 }
        )
    }

    private var confirmationTextBinding: Binding<String> {
        Binding(
            get: { hub.confirmationText },
            set: { hub.confirmationText = $0 }
        )
    }

    private var confirmationHostName: String {
        hub.pendingConfirmation?.hostName ?? hub.selectedHost?.name ?? "Host"
    }

    private func syncHosts() async {
        await hub.updateHosts(model.hosts, selectedHostID: model.activeHostID)
        if let selected = hub.selectedHostID, model.activeHostID != selected {
            model.activeHostID = selected
        }
    }

    private func refreshHosts() {
        Task {
            await model.refreshHosts()
            await syncHosts()
        }
    }

    private func selectHost(_ id: String) {
        model.activeHostID = id
        Task { await hub.selectHost(id) }
    }
}

private extension DoctorCheckStatus {
    var systemImage: String {
        switch self {
        case .pass: "checkmark.circle.fill"
        case .warn: "exclamationmark.triangle.fill"
        case .fail: "xmark.octagon.fill"
        }
    }

    var indicatorColor: Color {
        switch self {
        case .pass: .green
        case .warn: .orange
        case .fail: .red
        }
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(
        arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
    )
    HostManagerView(service: fixtures.hostHub)
        .environment(fixtures.makeModel())
}
#endif
