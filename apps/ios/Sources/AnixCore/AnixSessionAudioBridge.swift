import Foundation

/// The host output route reported to the session audio bridge.
///
/// Values match `AnixAudioOutputRoute` in `anix_ios.h`.
public enum AnixAudioBridgeRoute: Int32, Sendable, Equatable {
    case speaker = 0
    case headphones = 1
    case bluetooth = 2
    case airPlay = 3
    case unknown = 4
}

/// The host microphone permission reported to the session audio bridge.
///
/// Values match `AnixAudioMicPermission` in `anix_ios.h`.
public enum AnixAudioBridgeMicPermission: Int32, Sendable, Equatable {
    case unknown = 0
    case granted = 1
    case denied = 2
}

/// The audio session lifecycle state requested from the bridge.
///
/// Values match `AnixAudioSessionState` in `anix_ios.h`.
public enum AnixAudioBridgeSessionState: Int32, Sendable, Equatable {
    case active = 0
    case interrupted = 1
    case suspended = 2
    case stopped = 3
}

/// The guest PCM sample format accepted by the bridge.
///
/// Values match `AnixAudioSampleFormat` in `anix_ios.h`.
public enum AnixAudioBridgeSampleFormat: Int32, Sendable, Equatable {
    case u8 = 0
    case s16Le = 1
    case s32Le = 2
    case f32Le = 3
}

/// The host-side audio transport that the audio pump drives.
@MainActor
public protocol AnixSessionAudioTransporting: AnyObject, Sendable {
    func setOutputRoute(_ route: AnixAudioBridgeRoute, inputAvailable: Bool) throws
    func setMicrophonePermission(_ permission: AnixAudioBridgeMicPermission) throws
    func setSessionState(_ state: AnixAudioBridgeSessionState) throws
    func clear() throws
    func readPlayback(maxBytes: Int) throws -> Data

    /// Submits host microphone PCM (48 kHz stereo float32 little-endian) for
    /// conversion to the guest format.
    func pushCapture(
        hostPCM: Data,
        guestSampleRate: UInt32,
        guestChannels: UInt8,
        guestFormat: AnixAudioBridgeSampleFormat
    ) throws
}

/// An error returned by the session audio bridge.
public enum AnixAudioBridgeError: Error, Equatable, Sendable, LocalizedError {
    case invalidArgument
    case audioInvalidFormat
    case audioFull
    case audioClosed
    case audioPermissionDenied
    case audioInputUnavailable
    case audioInvalidTransition
    case unexpectedStatus(Int32)
    case invalidPlaybackCapacity(Int)
    case invalidPlaybackLength(Int)

    public var errorDescription: String? {
        switch self {
        case .invalidArgument:
            "The audio bridge rejected an invalid argument."
        case .audioInvalidFormat:
            "The PCM format is invalid or the data is not a whole number of frames."
        case .audioFull:
            "The audio queue is full."
        case .audioClosed:
            "The audio bridge is closed."
        case .audioPermissionDenied:
            "Microphone permission has not been granted."
        case .audioInputUnavailable:
            "No audio input is available on the current route."
        case .audioInvalidTransition:
            "The requested audio session state transition is not allowed."
        case .unexpectedStatus(let status):
            "The audio bridge failed with status \(status)."
        case .invalidPlaybackCapacity(let bytes):
            "Playback byte count \(bytes) is invalid."
        case .invalidPlaybackLength(let length):
            "Playback read returned an invalid length \(length)."
        }
    }

    /// Maps an `AnixStatus` raw value to a bridge error. Returns `nil` for 0.
    public static func from(status: Int32) -> AnixAudioBridgeError? {
        switch status {
        case 0:
            nil
        case 3:
            .invalidArgument
        case 8:
            .audioInvalidFormat
        case 9:
            .audioFull
        case 10:
            .audioClosed
        case 11:
            .audioPermissionDenied
        case 12:
            .audioInputUnavailable
        case 13:
            .audioInvalidTransition
        default:
            .unexpectedStatus(status)
        }
    }

    /// Throws the mapped error when status is not 0.
    public static func check(_ status: Int32) throws {
        if let error = from(status: status) {
            throw error
        }
    }

    /// The message for a status code, with a generic message for unknown codes.
    public static func message(forStatus status: Int32) -> String {
        from(status: status)?.errorDescription ?? "No error."
    }
}

#if ANIX_IOS_FFI
/// Drives the anix-ios session audio FFI through the C shim.
@MainActor
public final class AnixSessionAudioBridge: AnixSessionAudioTransporting {
    /// The largest playback read accepted by the bridge.
    public static let maxPlaybackBytes = 1_048_576

    private let session: UnsafeMutableRawPointer

    public init(session: UnsafeMutableRawPointer) {
        self.session = session
    }

    public func setOutputRoute(_ route: AnixAudioBridgeRoute, inputAvailable: Bool) throws {
        try AnixAudioBridgeError.check(
            anix_shim_audio_set_route(session, route.rawValue, inputAvailable)
        )
    }

    public func setMicrophonePermission(_ permission: AnixAudioBridgeMicPermission) throws {
        try AnixAudioBridgeError.check(
            anix_shim_audio_set_mic_permission(session, permission.rawValue)
        )
    }

    public func setSessionState(_ state: AnixAudioBridgeSessionState) throws {
        try AnixAudioBridgeError.check(
            anix_shim_audio_set_session_state(session, state.rawValue)
        )
    }

    public func clear() throws {
        try AnixAudioBridgeError.check(anix_shim_audio_clear(session))
    }

    public func readPlayback(maxBytes: Int) throws -> Data {
        guard maxBytes >= 0 else {
            throw AnixAudioBridgeError.invalidPlaybackCapacity(maxBytes)
        }
        let capacity = min(maxBytes, Self.maxPlaybackBytes)
        guard capacity > 0 else {
            return Data()
        }
        var bytes = [UInt8](repeating: 0, count: capacity)
        var outRead = 0
        let status = bytes.withUnsafeMutableBufferPointer { buffer in
            anix_shim_audio_read_playback(session, buffer.baseAddress, capacity, &outRead)
        }
        try AnixAudioBridgeError.check(status)
        guard outRead >= 0, outRead <= capacity else {
            throw AnixAudioBridgeError.invalidPlaybackLength(outRead)
        }
        return Data(bytes.prefix(outRead))
    }

    public func pushCapture(
        hostPCM: Data,
        guestSampleRate: UInt32,
        guestChannels: UInt8,
        guestFormat: AnixAudioBridgeSampleFormat
    ) throws {
        let status: Int32
        if hostPCM.isEmpty {
            status = anix_shim_audio_push_capture(
                session,
                guestSampleRate,
                guestChannels,
                guestFormat.rawValue,
                nil,
                0
            )
        } else {
            status = hostPCM.withUnsafeBytes { rawBuffer in
                anix_shim_audio_push_capture(
                    session,
                    guestSampleRate,
                    guestChannels,
                    guestFormat.rawValue,
                    rawBuffer.bindMemory(to: UInt8.self).baseAddress,
                    rawBuffer.count
                )
            }
        }
        try AnixAudioBridgeError.check(status)
    }
}
#endif
