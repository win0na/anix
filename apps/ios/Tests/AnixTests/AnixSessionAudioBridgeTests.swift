import Foundation
import Testing
@testable import AnixCore

@Suite("Anix session audio bridge")
struct AnixSessionAudioBridgeTests {
    @Test func routeRawValuesMatchFFI() {
        #expect(AnixAudioBridgeRoute.speaker.rawValue == 0)
        #expect(AnixAudioBridgeRoute.headphones.rawValue == 1)
        #expect(AnixAudioBridgeRoute.bluetooth.rawValue == 2)
        #expect(AnixAudioBridgeRoute.airPlay.rawValue == 3)
        #expect(AnixAudioBridgeRoute.unknown.rawValue == 4)
    }

    @Test func microphonePermissionRawValuesMatchFFI() {
        #expect(AnixAudioBridgeMicPermission.unknown.rawValue == 0)
        #expect(AnixAudioBridgeMicPermission.granted.rawValue == 1)
        #expect(AnixAudioBridgeMicPermission.denied.rawValue == 2)
    }

    @Test func sessionStateRawValuesMatchFFI() {
        #expect(AnixAudioBridgeSessionState.active.rawValue == 0)
        #expect(AnixAudioBridgeSessionState.interrupted.rawValue == 1)
        #expect(AnixAudioBridgeSessionState.suspended.rawValue == 2)
        #expect(AnixAudioBridgeSessionState.stopped.rawValue == 3)
    }

    @Test func sampleFormatRawValuesMatchFFI() {
        #expect(AnixAudioBridgeSampleFormat.u8.rawValue == 0)
        #expect(AnixAudioBridgeSampleFormat.s16Le.rawValue == 1)
        #expect(AnixAudioBridgeSampleFormat.s32Le.rawValue == 2)
        #expect(AnixAudioBridgeSampleFormat.f32Le.rawValue == 3)
    }

    @Test func successStatusIsNotAnError() {
        #expect(AnixAudioBridgeError.from(status: 0) == nil)
        #expect(AnixAudioBridgeError.message(forStatus: 0) == "No error.")
    }

    @Test func statusCodesMapToBridgeErrors() {
        #expect(AnixAudioBridgeError.from(status: 3) == .invalidArgument)
        #expect(AnixAudioBridgeError.from(status: 8) == .audioInvalidFormat)
        #expect(AnixAudioBridgeError.from(status: 9) == .audioFull)
        #expect(AnixAudioBridgeError.from(status: 10) == .audioClosed)
        #expect(AnixAudioBridgeError.from(status: 11) == .audioPermissionDenied)
        #expect(AnixAudioBridgeError.from(status: 12) == .audioInputUnavailable)
        #expect(AnixAudioBridgeError.from(status: 13) == .audioInvalidTransition)
    }

    @Test func unknownStatusesCarryTheirCode() {
        #expect(AnixAudioBridgeError.from(status: 1) == .unexpectedStatus(1))
        #expect(AnixAudioBridgeError.from(status: 42) == .unexpectedStatus(42))
        #expect(AnixAudioBridgeError.from(status: -7) == .unexpectedStatus(-7))
    }

    @Test func mappedErrorsUseDocumentedMessages() {
        #expect(
            AnixAudioBridgeError.invalidArgument.errorDescription
                == "The audio bridge rejected an invalid argument."
        )
        #expect(
            AnixAudioBridgeError.audioInvalidFormat.errorDescription
                == "The PCM format is invalid or the data is not a whole number of frames."
        )
        #expect(AnixAudioBridgeError.audioFull.errorDescription == "The audio queue is full.")
        #expect(AnixAudioBridgeError.audioClosed.errorDescription == "The audio bridge is closed.")
        #expect(
            AnixAudioBridgeError.audioPermissionDenied.errorDescription
                == "Microphone permission has not been granted."
        )
        #expect(
            AnixAudioBridgeError.audioInputUnavailable.errorDescription
                == "No audio input is available on the current route."
        )
        #expect(
            AnixAudioBridgeError.audioInvalidTransition.errorDescription
                == "The requested audio session state transition is not allowed."
        )
        #expect(
            AnixAudioBridgeError.unexpectedStatus(42).errorDescription
                == "The audio bridge failed with status 42."
        )
        #expect(
            AnixAudioBridgeError.invalidPlaybackCapacity(-1).errorDescription
                == "Playback byte count -1 is invalid."
        )
        #expect(
            AnixAudioBridgeError.invalidPlaybackLength(7).errorDescription
                == "Playback read returned an invalid length 7."
        )
    }

    @Test func messageHelperMatchesMappedErrors() {
        #expect(
            AnixAudioBridgeError.message(forStatus: 3)
                == AnixAudioBridgeError.invalidArgument.errorDescription
        )
        #expect(
            AnixAudioBridgeError.message(forStatus: 8)
                == AnixAudioBridgeError.audioInvalidFormat.errorDescription
        )
        #expect(
            AnixAudioBridgeError.message(forStatus: 9)
                == AnixAudioBridgeError.audioFull.errorDescription
        )
        #expect(
            AnixAudioBridgeError.message(forStatus: 10)
                == AnixAudioBridgeError.audioClosed.errorDescription
        )
        #expect(
            AnixAudioBridgeError.message(forStatus: 11)
                == AnixAudioBridgeError.audioPermissionDenied.errorDescription
        )
        #expect(
            AnixAudioBridgeError.message(forStatus: 12)
                == AnixAudioBridgeError.audioInputUnavailable.errorDescription
        )
        #expect(
            AnixAudioBridgeError.message(forStatus: 13)
                == AnixAudioBridgeError.audioInvalidTransition.errorDescription
        )
        #expect(
            AnixAudioBridgeError.message(forStatus: 42)
                == AnixAudioBridgeError.unexpectedStatus(42).errorDescription
        )
    }

    @Test func mappedErrorsCompareByCaseAndAssociatedValue() {
        #expect(AnixAudioBridgeError.audioFull == .audioFull)
        #expect(AnixAudioBridgeError.audioFull != .audioClosed)
        #expect(AnixAudioBridgeError.unexpectedStatus(42) == .unexpectedStatus(42))
        #expect(AnixAudioBridgeError.unexpectedStatus(42) != .unexpectedStatus(43))
    }

    @Test func mappedErrorMessagesAreDistinct() {
        let errors: [AnixAudioBridgeError] = [
            .invalidArgument,
            .audioInvalidFormat,
            .audioFull,
            .audioClosed,
            .audioPermissionDenied,
            .audioInputUnavailable,
            .audioInvalidTransition,
        ]
        let messages = errors.compactMap(\.errorDescription)
        #expect(messages.count == errors.count)
        #expect(Set(messages).count == errors.count)
    }

    @Test func checkThrowsMappedError() {
        #expect(throws: AnixAudioBridgeError.audioFull) {
            try AnixAudioBridgeError.check(9)
        }
    }
}
