import AnixShell
import SwiftUI
import UIKit

/// Native iPadOS terminal workspace with tabs, local shells, and SSH sessions.
///
/// The tab bar shows one pill per session with a status dot and close button.
/// The active tab renders its scrollback in a monospaced output pane with
/// auto-scroll, while the bottom bar keeps the command field and common control
/// keys within reach of the software keyboard.
struct TerminalTabsView: View {
    @Environment(\.dismiss) private var dismiss
    @State private var model: TerminalTabsModel
    @State private var isSSHPresented = false
    @State private var sshTarget = ""
    @State private var renameTabID: TerminalTabID?
    @State private var renameText = ""
    @State private var isRenamePresented = false

    init(service: any TerminalSessionServicing) {
        _model = State(initialValue: TerminalTabsModel(service: service))
    }

    init(model: TerminalTabsModel) {
        _model = State(initialValue: model)
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if !model.isEmpty {
                    tabBar
                    Divider()
                }
                if let message = model.errorMessage {
                    errorBanner(message)
                }
                if model.isEmpty {
                    emptyState
                } else if let tab = model.activeTab {
                    terminalPane(tab)
                    Divider()
                    inputBar
                }
            }
            .background(Color(uiColor: .systemBackground))
            .navigationTitle(model.activeTab?.title ?? "Terminal")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { toolbarContent }
        }
        .task(id: model.activeTabID) {
            guard !model.isEmpty else { return }
            await model.drainOutput()
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(250))
                guard !Task.isCancelled else { break }
                await model.drainOutput()
            }
        }
        .alert("New SSH Session", isPresented: $isSSHPresented) {
            TextField("user@host or host", text: $sshTarget)
            Button("Connect") {
                let target = sshTarget
                sshTarget = ""
                Task { _ = await model.openSSHTab(target: target) }
            }
            Button("Cancel", role: .cancel) {
                sshTarget = ""
            }
        } message: {
            Text("Enter user@host or a host name.")
        }
    }

    // MARK: Toolbar

    @ToolbarContentBuilder
    private var toolbarContent: some ToolbarContent {
        ToolbarItem(placement: .topBarLeading) {
            Menu {
                if let tab = model.activeTab {
                    Button("Rename Tab", systemImage: "pencil") {
                        beginRename(tab)
                    }
                    Button("Close Tab", systemImage: "xmark", role: .destructive) {
                        let id = tab.id
                        Task { await model.closeTab(id) }
                    }
                }
            } label: {
                Image(systemName: "ellipsis.circle")
            }
            .accessibilityLabel("Tab actions")
            .disabled(model.activeTab == nil)
        }

        ToolbarItemGroup(placement: .topBarTrailing) {
            Menu {
                Button("Local Shell", systemImage: "terminal") {
                    Task { _ = await model.openLocalTab() }
                }
                Button("SSH", systemImage: "network") {
                    presentSSH()
                }
            } label: {
                Image(systemName: "plus")
            }
            .accessibilityLabel("New tab")
        }

        ToolbarItem(placement: .confirmationAction) {
            Button("Done") { dismiss() }
        }
    }

    // MARK: Tab bar

    private var tabBar: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(model.tabs) { tab in
                    tabItem(tab)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
        }
        .background(.bar)
        .accessibilityLabel("Terminal tabs")
        .alert("Rename Tab", isPresented: $isRenamePresented) {
            TextField("Tab name", text: $renameText)
            Button("Save") {
                if let id = renameTabID {
                    _ = model.renameTab(id, to: renameText)
                }
                renameTabID = nil
            }
            Button("Cancel", role: .cancel) {
                renameTabID = nil
            }
        } message: {
            Text("Enter a name for this terminal tab.")
        }
    }

    private func tabItem(_ tab: TerminalTab) -> some View {
        let isActive = tab.id == model.activeTabID
        return HStack(spacing: 6) {
            Button {
                model.selectTab(tab.id)
            } label: {
                HStack(spacing: 6) {
                    Circle()
                        .fill(statusColor(tab.state))
                        .frame(width: 7, height: 7)
                        .accessibilityHidden(true)
                    Image(systemName: tab.kind == .local ? "terminal" : "network")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Text(tab.title)
                        .font(.subheadline.weight(isActive ? .semibold : .regular))
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                .foregroundStyle(.primary)
                .padding(.vertical, 4)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("\(tab.title) terminal tab")
            .accessibilityValue(tabAccessibilityValue(for: tab, isActive: isActive))
            .contextMenu {
                Button("Rename", systemImage: "pencil") {
                    beginRename(tab)
                }
                Button("Close", systemImage: "xmark", role: .destructive) {
                    Task { await model.closeTab(tab.id) }
                }
            }

            Button {
                Task { await model.closeTab(tab.id) }
            } label: {
                Image(systemName: "xmark")
                    .font(.caption2.weight(.bold))
                    .frame(width: 22, height: 22)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .accessibilityLabel("Close \(tab.title)")
        }
        .padding(.leading, 8)
        .padding(.trailing, 4)
        .padding(.vertical, 4)
        .background(
            RoundedRectangle(cornerRadius: 10)
                .fill(
                    isActive
                        ? Color.accentColor.opacity(0.16)
                        : Color(uiColor: .tertiarySystemFill)
                )
        )
    }

    // MARK: Empty state

    private var emptyState: some View {
        ContentUnavailableView {
            Label("No Terminal Tabs", systemImage: "terminal")
        } description: {
            Text("Open a local shell or connect to a host over SSH.")
        } actions: {
            HStack(spacing: 12) {
                Button("Local Shell", systemImage: "terminal") {
                    Task { _ = await model.openLocalTab() }
                }
                .buttonStyle(.borderedProminent)
                Button("SSH", systemImage: "network") {
                    presentSSH()
                }
                .buttonStyle(.bordered)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: Terminal output

    private func terminalPane(_ tab: TerminalTab) -> some View {
        ZStack {
            Color(uiColor: .secondarySystemBackground)
            GeometryReader { proxy in
                ScrollViewReader { scrollProxy in
                    ScrollView {
                        VStack(alignment: .leading, spacing: 0) {
                            Text(outputText(for: tab))
                                .font(.system(.footnote, design: .monospaced))
                                .foregroundStyle(
                                    tab.output.isEmpty ? Color.secondary : Color.primary
                                )
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(12)
                                .textSelection(.enabled)
                            Color.clear
                                .frame(height: 1)
                                .id(endID(for: tab.id))
                        }
                    }
                    .onAppear {
                        scrollProxy.scrollTo(endID(for: tab.id), anchor: .bottom)
                        scheduleResize(for: tab, size: proxy.size)
                    }
                    .onChange(of: tab.output) { _, _ in
                        scrollProxy.scrollTo(endID(for: tab.id), anchor: .bottom)
                    }
                    .onChange(of: proxy.size) { _, newSize in
                        scheduleResize(for: tab, size: newSize)
                    }
                }
            }
            if tab.state == .connecting {
                VStack(spacing: 8) {
                    ProgressView()
                    Text("Connecting…")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                .padding(12)
                .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .id(tab.id)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Terminal output")
    }

    private func outputText(for tab: TerminalTab) -> String {
        if !tab.output.isEmpty {
            return tab.output
        }
        switch tab.state {
        case .connecting:
            return "Connecting…"
        case .running:
            return ""
        case .exited(let code):
            return "Session ended with exit code \(code)."
        case .failed(let message):
            return message
        }
    }

    private func endID(for id: TerminalTabID) -> String {
        "terminal-end-\(id.rawValue.uuidString)"
    }

    private func scheduleResize(for tab: TerminalTab, size: CGSize) {
        guard size.width > 0, size.height > 0 else { return }
        let columns = max(20, Int(size.width / 8))
        let rows = max(4, Int(size.height / 18))
        let terminalSize = TerminalSize(columns: columns, rows: rows)
        guard terminalSize != tab.size else { return }
        let id = tab.id
        Task {
            await model.resize(id, columns: columns, rows: rows)
        }
    }

    // MARK: Input bar

    private var inputBar: some View {
        VStack(spacing: 8) {
            HStack(spacing: 6) {
                ForEach(TerminalKey.allCases) { key in
                    Button(key.title) {
                        Task { await model.sendKey(key) }
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(!model.activeTabIsRunning)
                    .accessibilityLabel("Send \(key.title)")
                }
                Spacer(minLength: 0)
                if let tab = model.activeTab {
                    Text(statusDescription(tab.state))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }

            HStack(spacing: 8) {
                TextField(inputPlaceholder, text: inputBinding)
                    .font(.system(.subheadline, design: .monospaced))
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .submitLabel(.send)
                    .onSubmit {
                        Task { _ = await model.submitInput() }
                    }
                    .disabled(!model.activeTabIsRunning)
                    .accessibilityLabel("Command input")
                Button("Send", systemImage: "paperplane.fill") {
                    Task { _ = await model.submitInput() }
                }
                .buttonStyle(.borderedProminent)
                .disabled(!model.activeTabIsRunning)
                .accessibilityLabel("Send command")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.bar)
    }

    private var inputPlaceholder: String {
        guard let tab = model.activeTab else { return "Command" }
        switch tab.state {
        case .connecting:
            return "Connecting…"
        case .running:
            return "Command"
        case .exited(let code):
            return "Session ended (exit \(code))"
        case .failed:
            return "Session failed"
        }
    }

    private var inputBinding: Binding<String> {
        Binding(
            get: { model.inputText },
            set: { model.inputText = $0 }
        )
    }

    // MARK: Error banner

    private func errorBanner(_ message: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(.orange)
            Text(message)
                .font(.caption)
                .foregroundStyle(.primary)
                .lineLimit(3)
            Spacer(minLength: 8)
            Button("Dismiss") {
                model.dismissError()
            }
            .font(.caption)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(.orange.opacity(0.12))
    }

    // MARK: Status and actions

    private func statusColor(_ state: TerminalTabState) -> Color {
        switch state {
        case .connecting: .orange
        case .running: .green
        case .exited: .gray
        case .failed: .red
        }
    }

    private func statusDescription(_ state: TerminalTabState) -> String {
        switch state {
        case .connecting: "Connecting"
        case .running: "Running"
        case .exited(let code): "Exited with code \(code)"
        case .failed(let message): "Failed: \(message)"
        }
    }

    private func tabAccessibilityValue(for tab: TerminalTab, isActive: Bool) -> String {
        let status = statusDescription(tab.state)
        return isActive ? "\(status), selected" : status
    }

    private func presentSSH() {
        sshTarget = ""
        isSSHPresented = true
    }

    private func beginRename(_ tab: TerminalTab) {
        renameTabID = tab.id
        renameText = tab.title
        isRenamePresented = true
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(
        arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureTerminal"]
    )
    TerminalTabsView(service: fixtures.terminal)
}
#endif
