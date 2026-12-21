import AnixShell
import SwiftUI

/// Native runtime settings panel opened from Quick Settings.
struct RuntimeSettingsView: View {
    @State private var model: RuntimeSettingsModel
    @State private var isResetConfirmationPresented = false
    @Environment(\.dismiss) private var dismiss
    private let onSaved: @MainActor () async -> Void

    init(
        service: any RuntimeSettingsServicing,
        capabilities: any CapabilityProbing,
        onSaved: @escaping @MainActor () async -> Void = {}
    ) {
        _model = State(
            initialValue: RuntimeSettingsModel(service: service, capabilities: capabilities)
        )
        self.onSaved = onSaved
    }

    init(
        model: RuntimeSettingsModel,
        onSaved: @escaping @MainActor () async -> Void = {}
    ) {
        _model = State(initialValue: model)
        self.onSaved = onSaved
    }

    var body: some View {
        Form {
            statusSection
            if !model.validationErrors.isEmpty {
                validationSection
            }
            resourcesSection
            graphicsSection
            featuresSection
            keepAliveSection
            audioSection
            capabilityStatusSection
            resetSection
        }
        .navigationTitle("Runtime Settings")
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("runtime-settings")
        .task {
            if model.loadState == .idle {
                await model.load()
            }
        }
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("Cancel") {
                    model.discardChanges()
                    dismiss()
                }
                .accessibilityIdentifier("runtime-cancel")
            }
            ToolbarItem(placement: .confirmationAction) {
                Button("Save") {
                    Task {
                        if await model.save() {
                            await onSaved()
                            dismiss()
                        }
                    }
                }
                .disabled(!model.isDirty || model.isBusy || model.isLoading)
                .accessibilityIdentifier("runtime-save")
            }
        }
        .confirmationDialog(
            "Reset runtime settings to defaults?",
            isPresented: $isResetConfirmationPresented,
            titleVisibility: .visible
        ) {
            Button("Reset to Defaults", role: .destructive) {
                Task {
                    if await model.resetToDefaults() {
                        await onSaved()
                    }
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("This replaces the saved runtime settings with the defaults.")
        }
    }

    // MARK: Sections

    private var statusSection: some View {
        Section("Status") {
            LabeledContent("Changes", value: model.isDirty ? "Unsaved changes" : "Saved")
                .accessibilityIdentifier("runtime-dirty-state")
            if model.isLoading {
                HStack(spacing: 8) {
                    ProgressView()
                    Text("Loading runtime settings…")
                        .foregroundStyle(.secondary)
                }
            }
            if model.isSaving {
                HStack(spacing: 8) {
                    ProgressView()
                    Text("Saving runtime settings…")
                        .foregroundStyle(.secondary)
                }
            }
            if model.isResetting {
                HStack(spacing: 8) {
                    ProgressView()
                    Text("Resetting runtime settings…")
                        .foregroundStyle(.secondary)
                }
            }
            if let message = model.errorMessage {
                Label(message, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("runtime-error")
                if model.loadState.errorMessage != nil {
                    Button("Retry") {
                        Task { await model.load() }
                    }
                    .accessibilityIdentifier("runtime-retry")
                }
            }
        }
    }

    private var validationSection: some View {
        Section("Validation") {
            ForEach(model.validationErrors, id: \.self) { error in
                Label(error, systemImage: "exclamationmark.circle")
                    .font(.caption)
                    .foregroundStyle(.red)
            }
        }
        .accessibilityIdentifier("runtime-validation-errors")
    }

    private var resourcesSection: some View {
        Section {
            Picker("Guest Memory", selection: memoryBinding) {
                ForEach(RuntimeSettings.memoryOptions, id: \.self) { memoryMB in
                    Text("\(memoryMB) MB").tag(memoryMB)
                }
            }
            .accessibilityLabel("Guest Memory")
            .accessibilityIdentifier("runtime-memory")

            HStack {
                Text("Guest CPUs")
                Spacer()
                Text("\(model.draftSettings.guestCPUCount)")
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
                Stepper(
                    "Guest CPU Count",
                    value: cpuBinding,
                    in: RuntimeSettings.cpuRange
                )
                .labelsHidden()
                .accessibilityLabel("Guest CPU Count")
                .accessibilityValue("\(model.draftSettings.guestCPUCount)")
                .accessibilityIdentifier("runtime-cpu")
            }
        } header: {
            Text("Resources")
        } footer: {
            Text(RuntimeSettings.networkModeNote)
        }
    }

    private var graphicsSection: some View {
        Section {
            Picker("GPU Backend", selection: gpuBinding) {
                ForEach(GPUBackend.allCases) { backend in
                    Text(backend.displayName).tag(backend)
                }
            }
            .accessibilityLabel("GPU Backend")
            .accessibilityIdentifier("runtime-gpu")

            LabeledContent("Capability", value: model.gpuCapabilityStatus.displayTitle)
                .accessibilityIdentifier("runtime-gpu-status")

            if let explanation = model.gpuFallbackExplanation {
                Label(explanation, systemImage: "arrow.triangle.branch")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("runtime-gpu-fallback")
            }
        } header: {
            Text("Graphics")
        } footer: {
            Text(model.gpuCapabilityStatus.detailText)
        }
    }

    private var featuresSection: some View {
        Section {
            Toggle("Enable JIT", isOn: jitBinding)
                .disabled(!model.canEnableJIT)
                .accessibilityLabel("Enable JIT")
                .accessibilityIdentifier("runtime-jit")
        } header: {
            Text("Features")
        } footer: {
            Text("JIT: \(model.jitCapabilityStatus.detailText)")
        }
    }

    private var keepAliveSection: some View {
        Section {
            Picker("Keep Alive", selection: keepAliveBinding) {
                ForEach(KeepAliveMode.allCases) { mode in
                    Text(mode.displayName).tag(mode)
                }
            }
            .accessibilityLabel("Keep Alive")
            .accessibilityIdentifier("runtime-keepalive")

            Text(keepAliveDetailText)
                .font(.caption)
                .foregroundStyle(.secondary)

            if let explanation = model.keepAliveFallbackExplanation {
                Label(explanation, systemImage: "info.circle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("runtime-keepalive-fallback")
            }

            Text("Effective mode: \(model.effectiveKeepAliveMode.displayName)")
                .font(.caption)
                .foregroundStyle(.secondary)
        } header: {
            Text("Keep Alive")
        } footer: {
            Text(
                "Background keep alive: \(model.keepAliveCapabilityStatus.detailText) "
                    + "Allow in Background uses iOS continued processing when available "
                    + "and checkpoints the guest when that time expires."
            )
        }
    }

    private var audioSection: some View {
        Section {
            Toggle("Audio Playback", isOn: audioPlaybackBinding)
                .accessibilityLabel("Audio Playback")
                .accessibilityIdentifier("runtime-audio")

            Toggle("Microphone Capture", isOn: audioCaptureBinding)
                .disabled(!model.canEnableAudioCapture)
                .accessibilityLabel("Microphone Capture")
                .accessibilityIdentifier("runtime-audio-capture")
        } header: {
            Text("Audio")
        } footer: {
            Text("Microphone: \(model.microphoneCapabilityStatus.detailText)")
        }
    }

    private var capabilityStatusSection: some View {
        Section("Capability Status") {
            ForEach(CapabilityKind.allCases) { kind in
                capabilityRow(for: kind)
            }
        }
    }

    private var resetSection: some View {
        Section {
            Button("Reset to Defaults", role: .destructive) {
                isResetConfirmationPresented = true
            }
            .disabled(model.isBusy || model.isLoading)
            .accessibilityIdentifier("runtime-reset")
        } footer: {
            Text("Reset requires confirmation and replaces the saved settings.")
        }
    }

    private var keepAliveDetailText: String {
        switch model.draftSettings.keepAliveMode {
        case .pausedOnSuspend:
            return "The guest pauses and checkpoints when the app is suspended."
        case .optInAudio:
            return "Uses the current suspend checkpoint until the guest audio session bridge is active."
        case .allowedBackground:
            return "Runs the guest in continued processing while iOS allows it, then checkpoints on expiration."
        }
    }

    // MARK: Rows

    private func capabilityRow(for kind: CapabilityKind) -> some View {
        let status = model.capabilityStatus(for: kind)
        return VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Label(kind.displayTitle, systemImage: kind.systemImage)
                Spacer()
                Text(status.displayTitle)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(statusColor(for: status))
            }
            Text(status.detailText)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(kind.displayTitle): \(status.displayTitle). \(status.detailText)")
        .accessibilityIdentifier("capability-\(kind.rawValue)")
    }

    private func statusColor(for status: CapabilityStatus) -> Color {
        switch status {
        case .available:
            return .green
        case .degraded:
            return .orange
        case .unavailable:
            return .red
        }
    }

    // MARK: Bindings

    private var memoryBinding: Binding<Int> {
        Binding(
            get: { model.draftSettings.guestMemoryMB },
            set: { model.draftSettings.guestMemoryMB = $0 }
        )
    }

    private var cpuBinding: Binding<Int> {
        Binding(
            get: { model.draftSettings.guestCPUCount },
            set: { model.draftSettings.guestCPUCount = $0 }
        )
    }

    private var gpuBinding: Binding<GPUBackend> {
        Binding(
            get: { model.draftSettings.gpuBackend },
            set: { model.draftSettings.gpuBackend = $0 }
        )
    }

    private var jitBinding: Binding<Bool> {
        Binding(
            get: { model.draftSettings.enableJIT },
            set: { model.draftSettings.enableJIT = $0 }
        )
    }

    private var keepAliveBinding: Binding<KeepAliveMode> {
        Binding(
            get: { model.draftSettings.keepAliveMode },
            set: { model.draftSettings.keepAliveMode = $0 }
        )
    }

    private var audioPlaybackBinding: Binding<Bool> {
        Binding(
            get: { model.draftSettings.audioPlaybackEnabled },
            set: { model.draftSettings.audioPlaybackEnabled = $0 }
        )
    }

    private var audioCaptureBinding: Binding<Bool> {
        Binding(
            get: { model.draftSettings.audioCaptureEnabled },
            set: { model.draftSettings.audioCaptureEnabled = $0 }
        )
    }
}

#if DEBUG
#Preview {
    NavigationStack {
        RuntimeSettingsView(
            service: FixtureRuntimeSettingsService(),
            capabilities: FixtureCapabilityProbe()
        )
    }
}
#endif
