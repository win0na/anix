import AnixShell
import SwiftUI

/// Requests biometric approval for a bound broker capability and redeems it.
struct SecretBrokerView: View {
    @Environment(AppModel.self) private var model

    @State private var action: BrokerAction = .ageDecrypt
    @State private var hostName = ""
    @State private var callerPeer = "guest:root"
    @State private var argumentKey = "file"
    @State private var argumentValue = ""
    @State private var reason = "Decrypt the host secret for activation"
    @State private var isApproving = false
    @State private var didPrepare = false
    @State private var issuedRequest: BrokerAuthorizationRequest?
    @State private var capability: BrokerCapability?
    @State private var redemption: BrokerRedemption?

    var body: some View {
        Form {
            Section("Request") {
                Picker("Action", selection: $action) {
                    ForEach(BrokerAction.allCases, id: \.rawValue) { action in
                        Text(action.displayName).tag(action)
                    }
                }
                .accessibilityIdentifier("broker-action")

                TextField("Host", text: $hostName)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .accessibilityIdentifier("broker-host")

                TextField("Caller peer", text: $callerPeer)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .accessibilityIdentifier("broker-caller")

                TextField("Reason", text: $reason)
                    .accessibilityIdentifier("broker-reason")

                TextField("Argument key", text: $argumentKey)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .accessibilityIdentifier("broker-argument-key")

                TextField("Argument value", text: $argumentValue)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .accessibilityIdentifier("broker-argument-value")
            }

            Section("Approval") {
                Button {
                    Task { await approve() }
                } label: {
                    Label("Approve with Biometrics", systemImage: "faceid")
                }
                .disabled(isApproving || hostName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .accessibilityIdentifier("broker-approve")

                if let error = model.brokerApprovalError {
                    Label(error, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.red)
                        .accessibilityIdentifier("broker-error")
                }
            }

            if let capability, let issuedRequest {
                Section("Capability") {
                    LabeledContent("Action", value: issuedRequest.action.displayName)
                    LabeledContent("Host", value: issuedRequest.hostName)
                    Text(capability.token)
                        .font(.caption.monospaced())
                        .textSelection(.enabled)
                        .privacySensitive()
                        .accessibilityIdentifier("broker-capability-token")
                    LabeledContent(
                        "Expires",
                        value: capability.expiresAt.formatted(date: .omitted, time: .standard)
                    )

                    Button("Redeem Once", systemImage: "checkmark.seal") {
                        redemption = model.redeemBrokerCapability(
                            capability.token,
                            for: issuedRequest
                        )
                    }
                    .accessibilityIdentifier("broker-redeem")

                    Button("Revoke", systemImage: "xmark.seal", role: .destructive) {
                        model.revokeBrokerCapability(capability.token)
                        self.capability = nil
                        self.issuedRequest = nil
                        redemption = nil
                    }
                    .accessibilityIdentifier("broker-revoke")

                    if let redemption {
                        Text(message(for: redemption))
                            .font(.caption)
                            .foregroundStyle(
                                redemption == .authorized ? Color.green : Color.secondary
                            )
                            .accessibilityIdentifier("broker-redemption")
                    }
                }
            }
        }
        .navigationTitle("Secret Broker")
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("secret-broker-view")
        .task {
            guard !didPrepare else { return }
            let host = model.activeHost?.name ?? "aphone"
            hostName = host
            argumentValue = "secrets/\(host).yaml"
            didPrepare = true
        }
    }

    private var draftRequest: BrokerAuthorizationRequest {
        var arguments: [String: String] = [:]
        let key = argumentKey.trimmingCharacters(in: .whitespacesAndNewlines)
        if !key.isEmpty {
            arguments[key] = argumentValue
        }
        return BrokerAuthorizationRequest(
            action: action,
            hostName: hostName,
            callerPeer: callerPeer,
            arguments: arguments,
            reason: reason
        )
    }

    private func approve() async {
        isApproving = true
        defer { isApproving = false }
        let request = draftRequest
        if let newCapability = await model.approveBrokerRequest(request) {
            issuedRequest = request
            capability = newCapability
            redemption = nil
        }
    }

    private func message(for redemption: BrokerRedemption) -> String {
        switch redemption {
        case .authorized: "Authorized. The capability is consumed."
        case .invalid: "The capability is invalid."
        case .mismatch: "The request does not match the capability."
        case .expired: "The capability expired."
        case .replayed: "The capability was already used."
        }
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(arguments: ["-anixFixture", "-anixSkipBootstrap"])
    NavigationStack {
        SecretBrokerView()
            .environment(fixtures.makeModel())
    }
}
#endif
