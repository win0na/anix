import AnixCore
import Foundation

/// Routes guest audio calls to the transport attached for the active runtime
/// session.
///
/// The pump can keep one router reference across runtime start and stop. Calls
/// made while no session is attached fail with
/// ``AnixAudioBridgeError/audioClosed`` instead of reaching a stale session.
@MainActor
public final class SessionAudioTransportRouter: AnixSessionAudioTransporting {
    private var transport: (any AnixSessionAudioTransporting)?

    public init() {}

    /// Whether a session transport is currently attached.
    public var isAttached: Bool {
        transport != nil
    }

    /// Routes subsequent calls to `transport`, replacing any previous one.
    public func attach(_ transport: any AnixSessionAudioTransporting) {
        self.transport = transport
    }

    /// Stops forwarding calls until another transport is attached.
    public func detach() {
        transport = nil
    }

    public func setOutputRoute(
        _ route: AnixAudioBridgeRoute,
        inputAvailable: Bool
    ) throws {
        try activeTransport().setOutputRoute(route, inputAvailable: inputAvailable)
    }

    public func setMicrophonePermission(
        _ permission: AnixAudioBridgeMicPermission
    ) throws {
        try activeTransport().setMicrophonePermission(permission)
    }

    public func setSessionState(_ state: AnixAudioBridgeSessionState) throws {
        try activeTransport().setSessionState(state)
    }

    public func clear() throws {
        try activeTransport().clear()
    }

    public func readPlayback(maxBytes: Int) throws -> Data {
        try activeTransport().readPlayback(maxBytes: maxBytes)
    }

    public func pushCapture(
        hostPCM: Data,
        guestSampleRate: UInt32,
        guestChannels: UInt8,
        guestFormat: AnixAudioBridgeSampleFormat
    ) throws {
        try activeTransport().pushCapture(
            hostPCM: hostPCM,
            guestSampleRate: guestSampleRate,
            guestChannels: guestChannels,
            guestFormat: guestFormat
        )
    }

    private func activeTransport() throws -> any AnixSessionAudioTransporting {
        guard let transport else {
            throw AnixAudioBridgeError.audioClosed
        }
        return transport
    }
}
