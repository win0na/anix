#if DEBUG
import AnixCore
import Foundation
import Testing
@testable import AnixShell

private struct RouteCall: Equatable, Sendable {
    let route: AnixAudioBridgeRoute
    let inputAvailable: Bool
}

private struct CaptureCall: Equatable, Sendable {
    let hostPCM: Data
    let guestSampleRate: UInt32
    let guestChannels: UInt8
    let guestFormat: AnixAudioBridgeSampleFormat
}

@MainActor
private final class RecordingAudioTransport: AnixSessionAudioTransporting {
    var playbackChunks: [Data]
    var errorToThrow: Error?

    private(set) var routeCalls: [RouteCall] = []
    private(set) var permissionCalls: [AnixAudioBridgeMicPermission] = []
    private(set) var stateCalls: [AnixAudioBridgeSessionState] = []
    private(set) var clearCount = 0
    private(set) var readMaxBytes: [Int] = []
    private(set) var captureCalls: [CaptureCall] = []
    private(set) var callCount = 0

    init(
        playbackChunks: [Data] = [],
        errorToThrow: Error? = nil
    ) {
        self.playbackChunks = playbackChunks
        self.errorToThrow = errorToThrow
    }

    private func recordCall() throws {
        callCount += 1
        if let errorToThrow {
            throw errorToThrow
        }
    }

    func setOutputRoute(
        _ route: AnixAudioBridgeRoute,
        inputAvailable: Bool
    ) throws {
        try recordCall()
        routeCalls.append(RouteCall(route: route, inputAvailable: inputAvailable))
    }

    func setMicrophonePermission(
        _ permission: AnixAudioBridgeMicPermission
    ) throws {
        try recordCall()
        permissionCalls.append(permission)
    }

    func setSessionState(_ state: AnixAudioBridgeSessionState) throws {
        try recordCall()
        stateCalls.append(state)
    }

    func clear() throws {
        try recordCall()
        clearCount += 1
    }

    func readPlayback(maxBytes: Int) throws -> Data {
        try recordCall()
        readMaxBytes.append(maxBytes)
        guard !playbackChunks.isEmpty else { return Data() }
        return playbackChunks.removeFirst()
    }

    func pushCapture(
        hostPCM: Data,
        guestSampleRate: UInt32,
        guestChannels: UInt8,
        guestFormat: AnixAudioBridgeSampleFormat
    ) throws {
        try recordCall()
        captureCalls.append(
            CaptureCall(
                hostPCM: hostPCM,
                guestSampleRate: guestSampleRate,
                guestChannels: guestChannels,
                guestFormat: guestFormat
            )
        )
    }
}

@MainActor
@Suite("Session audio transport router")
struct SessionAudioTransportRouterTests {
    @Test func callsWithoutAttachedTransportThrowClosed() {
        let router = SessionAudioTransportRouter()
        let isAttached = router.isAttached
        #expect(!isAttached)

        #expect(throws: AnixAudioBridgeError.audioClosed) {
            try router.setOutputRoute(.speaker, inputAvailable: false)
        }
        #expect(throws: AnixAudioBridgeError.audioClosed) {
            try router.setMicrophonePermission(.unknown)
        }
        #expect(throws: AnixAudioBridgeError.audioClosed) {
            try router.setSessionState(.active)
        }
        #expect(throws: AnixAudioBridgeError.audioClosed) {
            try router.clear()
        }
        #expect(throws: AnixAudioBridgeError.audioClosed) {
            _ = try router.readPlayback(maxBytes: 128)
        }
        #expect(throws: AnixAudioBridgeError.audioClosed) {
            try router.pushCapture(
                hostPCM: Data([1, 2]),
                guestSampleRate: 48_000,
                guestChannels: 2,
                guestFormat: .s16Le
            )
        }
    }

    @Test func attachedTransportForwardsEveryCall() throws {
        let router = SessionAudioTransportRouter()
        let transport = RecordingAudioTransport(playbackChunks: [Data([1, 2, 3])])
        router.attach(transport)

        let isAttached = router.isAttached
        #expect(isAttached)

        try router.setOutputRoute(.bluetooth, inputAvailable: true)
        try router.setMicrophonePermission(.granted)
        try router.setSessionState(.suspended)
        try router.clear()
        let playback = try router.readPlayback(maxBytes: 64)
        let capture = Data([4, 5, 6, 7])
        try router.pushCapture(
            hostPCM: capture,
            guestSampleRate: 48_000,
            guestChannels: 1,
            guestFormat: .f32Le
        )

        let routeCalls = transport.routeCalls
        let permissionCalls = transport.permissionCalls
        let stateCalls = transport.stateCalls
        let clearCount = transport.clearCount
        let readMaxBytes = transport.readMaxBytes
        let captureCalls = transport.captureCalls
        let callCount = transport.callCount

        #expect(routeCalls == [RouteCall(route: .bluetooth, inputAvailable: true)])
        #expect(permissionCalls == [.granted])
        #expect(stateCalls == [.suspended])
        #expect(clearCount == 1)
        #expect(readMaxBytes == [64])
        #expect(playback == Data([1, 2, 3]))
        #expect(
            captureCalls == [
                CaptureCall(
                    hostPCM: capture,
                    guestSampleRate: 48_000,
                    guestChannels: 1,
                    guestFormat: .f32Le
                )
            ]
        )
        #expect(callCount == 6)
    }

    @Test func detachStopsForwardingAndIsIdempotent() throws {
        let router = SessionAudioTransportRouter()
        let transport = RecordingAudioTransport()
        router.attach(transport)

        try router.clear()
        router.detach()
        router.detach()

        let isAttached = router.isAttached
        let callsAfterDetach = transport.callCount
        #expect(!isAttached)
        #expect(callsAfterDetach == 1)
        #expect(throws: AnixAudioBridgeError.audioClosed) {
            try router.clear()
        }
        let callsAfterRejectedClear = transport.callCount
        #expect(callsAfterRejectedClear == 1)
    }

    @Test func attachingReplacementForwardsOnlyToNewTransport() throws {
        let router = SessionAudioTransportRouter()
        let first = RecordingAudioTransport(playbackChunks: [Data([9])])
        let second = RecordingAudioTransport(playbackChunks: [Data([8])])
        router.attach(first)
        router.attach(second)

        try router.setOutputRoute(.headphones, inputAvailable: false)
        try router.setMicrophonePermission(.denied)
        try router.setSessionState(.active)
        try router.clear()
        let playback = try router.readPlayback(maxBytes: 16)
        try router.pushCapture(
            hostPCM: Data([0]),
            guestSampleRate: 48_000,
            guestChannels: 2,
            guestFormat: .u8
        )

        let firstCalls = first.callCount
        let secondCalls = second.callCount
        let secondRoutes = second.routeCalls
        let playbackResult = playback

        #expect(firstCalls == 0)
        #expect(secondCalls == 6)
        #expect(secondRoutes == [RouteCall(route: .headphones, inputAvailable: false)])
        #expect(playbackResult == Data([8]))
    }

    @Test func transportErrorsBubbleThroughRouter() {
        let router = SessionAudioTransportRouter()
        let transport = RecordingAudioTransport(
            errorToThrow: AnixAudioBridgeError.audioInputUnavailable
        )
        router.attach(transport)

        #expect(throws: AnixAudioBridgeError.audioInputUnavailable) {
            _ = try router.readPlayback(maxBytes: 32)
        }
        #expect(throws: AnixAudioBridgeError.audioInputUnavailable) {
            try router.clear()
        }
    }
}
#endif
