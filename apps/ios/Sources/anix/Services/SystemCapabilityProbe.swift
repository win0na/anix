import AnixShell
@preconcurrency import AVFoundation
import Foundation

/// Probes host capabilities used by the runtime settings panel.
///
/// Features without a probe yet report a documented unavailable status.
/// Microphone capture follows the shared audio session input availability.
struct SystemCapabilityProbe: CapabilityProbing {
    init() {}

    nonisolated func probe() async -> [CapabilityKind: CapabilityStatus] {
        await MainActor.run {
            var statuses: [CapabilityKind: CapabilityStatus] = [:]
            for kind in CapabilityKind.allCases {
                statuses[kind] = .unavailable(
                    reason: "Capability probing is not linked for this feature yet."
                )
            }
            if AVAudioSession.sharedInstance().isInputAvailable {
                statuses[.microphoneCapture] = .available
            } else {
                statuses[.microphoneCapture] = .unavailable(
                    reason: "No audio input is available."
                )
            }
            return statuses
        }
    }
}
