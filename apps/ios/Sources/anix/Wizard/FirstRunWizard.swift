import AnixShell
import SwiftUI

/// The required first-run wizard for the local device only.
///
/// Remote hosts and other devices are onboarded separately later. The wizard
/// ends by opening the desktop once the local device setup is ready.
struct FirstRunWizard: View {
    @Environment(AppModel.self) private var model
    @Environment(\.scenePhase) private var scenePhase

    @State private var repositoryMode: RepositoryMode = .create
    @State private var newRepositoryName = "anix-config"
    @State private var cloneURL = ""
    @State private var hostNameDraft = ""

    private enum RepositoryMode: Hashable {
        case create
        case clone
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 22) {
                header
                stepIndicator
                content
                if let error = model.wizardError {
                    errorBanner(error)
                }
            }
            .padding(24)
            .frame(maxWidth: 560, alignment: .leading)
        }
        .frame(maxWidth: .infinity)
        .background(.background)
        .task(id: model.isRecoveryCodeRevealed) {
            guard model.isRecoveryCodeRevealed else { return }
            guard scenePhase == .active else {
                model.hideRecoveryCode()
                return
            }
            try? await Task.sleep(for: .seconds(60))
            guard !Task.isCancelled else { return }
            model.hideRecoveryCode()
        }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active {
                model.hideRecoveryCode()
            }
        }
        .onDisappear {
            model.hideRecoveryCode()
        }
    }

    // MARK: Header

    private var header: some View {
        VStack(alignment: .leading, spacing: 8) {
            Image(systemName: "terminal.fill")
                .font(.system(size: 38, weight: .semibold))
                .foregroundStyle(.tint)
            Text("Set up anix")
                .font(.largeTitle.bold())
            Text("This wizard sets up this device only. Remote hosts are onboarded later.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
    }

    private var stepIndicator: some View {
        HStack(spacing: 6) {
            ForEach(WizardStep.allCases, id: \.self) { step in
                let isCurrent = model.wizardState.step == step
                let isComplete = model.wizardState == .ready
                    || (model.wizardState.step?.rawValue ?? Int.max) > step.rawValue
                Capsule()
                    .fill(
                        isCurrent || isComplete
                            ? Color.accentColor.opacity(isCurrent ? 1 : 0.4)
                            : Color.secondary.opacity(0.2)
                    )
                    .frame(height: 4)
                    .accessibilityLabel(step.title)
                    .accessibilityValue(isCurrent ? "Current step" : isComplete ? "Complete" : "Not started")
            }
        }
    }

    // MARK: Steps

    @ViewBuilder
    private var content: some View {
        switch model.wizardState {
        case .active(.configRepository):
            configRepositoryStep
        case .active(.deviceHostName):
            hostNameStep
        case .active(.deviceKey):
            deviceKeyStep
        case .active(.bootstrap):
            bootstrapStep
        case .ready:
            readyStep
        }
    }

    private var configRepositoryStep: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Choose a config repository")
                .font(.title3.weight(.semibold))
            Text("Create one from the anix template or clone an existing repository. One repository is active at a time, and you can switch later.")
                .font(.subheadline)
                .foregroundStyle(.secondary)

            Picker("Repository source", selection: $repositoryMode) {
                Text("Create").tag(RepositoryMode.create)
                Text("Clone").tag(RepositoryMode.clone)
            }
            .pickerStyle(.segmented)

            if repositoryMode == .create {
                TextField("Repository name", text: $newRepositoryName)
                    .textFieldStyle(.roundedBorder)
                Button("Create Repository") {
                    Task { await model.createConfigRepository(displayName: newRepositoryName) }
                }
                .buttonStyle(.borderedProminent)
                .disabled(newRepositoryName.trimmingCharacters(in: .whitespaces).isEmpty)
            } else {
                TextField("Repository URL", text: $cloneURL)
                    .textFieldStyle(.roundedBorder)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .keyboardType(.URL)
                Button("Clone Repository") {
                    Task { await model.cloneConfigRepository(remote: cloneURL) }
                }
                .buttonStyle(.borderedProminent)
                .disabled(cloneURL.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
    }

    private var hostNameStep: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Name this device")
                .font(.title3.weight(.semibold))
            Text("Every host has a unique a* name. This device joins the inventory as a local iOS host. Committing it to the shared inventory is optional.")
                .font(.subheadline)
                .foregroundStyle(.secondary)

            TextField("Host name", text: $hostNameDraft)
                .textFieldStyle(.roundedBorder)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()

            if let error = model.hostNameError {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(.red)
            }

            Button("Continue") {
                model.deviceHostName = hostNameDraft
                model.confirmDeviceHostName()
            }
            .buttonStyle(.borderedProminent)
            .accessibilityIdentifier("wizard-host-continue")
        }
        .onAppear {
            if hostNameDraft.isEmpty {
                hostNameDraft = model.deviceHostName
            }
        }
    }

    private var deviceKeyStep: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Device age key")
                .font(.title3.weight(.semibold))
            Text("anix keeps the device age key in the Keychain behind biometric access. It decrypts your sops secrets. Keep the recovery code offline.")
                .font(.subheadline)
                .foregroundStyle(.secondary)

            if model.isRecoveryCodeRevealed, let recoveryCode = model.recoveryCode {
                RecoveryCodeCard(code: recoveryCode)
            }

            if model.hasDeviceAgeKey {
                Label("Device key ready", systemImage: "checkmark.circle.fill")
                    .font(.subheadline)
                    .foregroundStyle(.green)
                Button("Continue") {
                    Task { await model.confirmDeviceKey() }
                }
                .buttonStyle(.borderedProminent)
                .accessibilityIdentifier("wizard-continue")
            } else {
                Button("Generate Device Key") {
                    Task { await model.generateDeviceAgeKey() }
                }
                .buttonStyle(.borderedProminent)
                .disabled(model.isGeneratingDeviceAgeKey)
            }
        }
    }

    private var bootstrapStep: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Bootstrap the userland")
                .font(.title3.weight(.semibold))
            Text("anix unpacks the embedded NixOS userland, Nix, and the CLI in the background. Network access is optional for the embedded bootstrap and needed for later package downloads.")
                .font(.subheadline)
                .foregroundStyle(.secondary)

            switch model.bootstrapState {
            case .idle:
                Button("Start Bootstrap") {
                    Task { await model.startBootstrap() }
                }
                .buttonStyle(.borderedProminent)
            case .running(let progress):
                ProgressView(value: progress.fraction) {
                    Text(progress.message)
                } currentValueLabel: {
                    Text("\(Int(progress.fraction * 100))%")
                }
            case .failed(let message):
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.red)
                Button("Retry") {
                    Task { await model.retryBootstrap() }
                }
                .buttonStyle(.borderedProminent)
            case .complete:
                Label("Bootstrap complete", systemImage: "checkmark.circle.fill")
                    .foregroundStyle(.green)
            }
        }
    }

    private var readyStep: some View {
        VStack(alignment: .leading, spacing: 14) {
            Label("Ready", systemImage: "checkmark.seal.fill")
                .font(.title3.weight(.semibold))
                .foregroundStyle(.green)
            Text("The local device is set up. Open the desktop to launch apps and manage hosts.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            Button("Open anix") {
                Task { await model.enterDesktop() }
            }
            .buttonStyle(.borderedProminent)
        }
    }

    private func errorBanner(_ message: String) -> some View {
        Label(message, systemImage: "exclamationmark.triangle.fill")
            .font(.caption)
            .foregroundStyle(.red)
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.red.opacity(0.1), in: RoundedRectangle(cornerRadius: 10))
    }
}

/// Shows a scannable recovery QR plus the read-only payload.
struct RecoveryCodeCard: View {
    let code: RecoveryCode

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            RecoveryQRCodeView(payload: code.payload)
                .frame(width: 180, height: 180)
                .padding(8)
                .background(Color.white, in: RoundedRectangle(cornerRadius: 10))
                .frame(maxWidth: .infinity)

            Text("Recovery QR")
                .font(.headline)
            Text("Scan this code or keep the payload offline. It decrypts your sops secrets.")
                .font(.caption)
                .foregroundStyle(.secondary)
            Text(code.payload)
                .font(.caption.monospaced())
                .textSelection(.disabled)
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.quaternary, in: RoundedRectangle(cornerRadius: 8))
                .accessibilityIdentifier("recovery-code-payload")
        }
        .padding(12)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
        .privacySensitive()
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(arguments: ["-anixFixture"])
    FirstRunWizard()
        .environment(fixtures.makeModel())
}
#endif
