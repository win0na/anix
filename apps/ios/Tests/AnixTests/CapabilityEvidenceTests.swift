import AnixShell
import Testing

@Suite("Capability evidence")
struct CapabilityEvidenceTests {
    private static let allAvailableKinds: Set<CapabilityKind> = [
        .gpuAcceleration,
        .multipleScenes,
        .microphoneCapture,
        .iCloudBackup,
        .notifications,
        .externalDisplay,
        .faceID,
        .appIntentsShortcuts,
        .widgets,
        .liveActivities,
        .urlQRHandling,
        .fileProvider,
    ]

    private func fullyEnabledEvidence(
        microphonePermission: GuestAudioCapturePermission = .granted
    ) -> CapabilityEvidence {
        CapabilityEvidence(
            hasAudioInput: true,
            microphonePermission: microphonePermission,
            hasMetalDevice: true,
            supportsMultipleScenes: true,
            hasICloudIdentity: true,
            notificationAuthorization: .authorized,
            hasExternalDisplay: true,
            hasFaceIDUsageDescription: true,
            hasBiometrics: true,
            hasAppIntentsMetadata: true,
            hasWidgetExtension: true,
            declaresLiveActivities: true,
            liveActivitiesEnabled: true,
            hasAnixURLScheme: true,
            hasFileProviderExtension: true
        )
    }

    @Test func resolverCoversEveryCapabilityKindExactly() {
        let evidence = CapabilityEvidence()
        let statuses = CapabilityStatusResolver.statuses(for: evidence)

        #expect(statuses.count == CapabilityKind.allCases.count)
        #expect(statuses.count == 18)
        for kind in CapabilityKind.allCases {
            #expect(statuses[kind] != nil)
        }
        #expect(
            statuses == CapabilityStatusResolver.statuses(for: evidence)
        )
    }

    @Test func defaultEvidenceIsConservative() {
        let statuses = CapabilityStatusResolver.statuses(for: CapabilityEvidence())

        #expect(statuses[.jit] == .degraded(fallback: "Interpreter"))
        #expect(
            statuses[.gpuAcceleration]
                == .degraded(fallback: "Software rendering (llvmpipe)")
        )
        #expect(statuses[.multipleScenes] == .degraded(fallback: "Single window only"))
        #expect(statuses[.backgroundKeepAlive] == .degraded(fallback: "Paused on Suspend"))
        #expect(
            statuses[.microphoneCapture]
                == .unavailable(reason: "No audio input is available.")
        )
        #expect(statuses[.iCloudBackup] == .degraded(fallback: "Local backup only"))
        #expect(statuses[.notifications] == .available)
        #expect(statuses[.externalDisplay] == .degraded(fallback: "Mirrored display only"))
        #expect(
            statuses[.localNetwork]
                == .degraded(fallback: "Loopback-only guest networking")
        )
        #expect(
            statuses[.faceID]
                == .unavailable(reason: "Face ID usage is not declared in Info.plist.")
        )
        #expect(
            statuses[.appIntentsShortcuts]
                == .unavailable(reason: "App Intents metadata is not bundled.")
        )
        #expect(
            statuses[.widgets]
                == .unavailable(reason: "The WidgetKit extension is not embedded.")
        )
        #expect(
            statuses[.liveActivities]
                == .unavailable(
                    reason: "Live Activities are not declared in Info.plist."
                )
        )
        #expect(
            statuses[.urlQRHandling]
                == .degraded(fallback: "In-app QR recovery only")
        )
        #expect(
            statuses[.cloudKit]
                == .unavailable(
                    reason: "CloudKit requires a paid developer profile. Local storage remains available."
                )
        )
        #expect(statuses[.appGroups] == .degraded(fallback: "App container only"))
        #expect(
            statuses[.fileProvider]
                == .degraded(fallback: "Document picker bookmarks")
        )
        #expect(statuses[.associatedDomains] == .degraded(fallback: "Manual URL entry"))
    }

    @Test func fullyEnabledEvidencePromotesOnlyPublicRuntimeCapabilities() {
        for permission in [GuestAudioCapturePermission.granted, .unknown] {
            let statuses = CapabilityStatusResolver.statuses(
                for: fullyEnabledEvidence(microphonePermission: permission)
            )
            var availableKinds: Set<CapabilityKind> = []
            for (kind, status) in statuses where status == .available {
                availableKinds.insert(kind)
            }
            #expect(availableKinds == Self.allAvailableKinds)
        }
    }

    @Test func entitlementBackedCapabilitiesIgnoreRuntimeEvidence() {
        let statuses = CapabilityStatusResolver.statuses(
            for: fullyEnabledEvidence()
        )

        #expect(statuses[.jit] == .degraded(fallback: "Interpreter"))
        #expect(
            statuses[.backgroundKeepAlive]
                == .degraded(fallback: "Paused on Suspend")
        )
        #expect(
            statuses[.localNetwork]
                == .degraded(fallback: "Loopback-only guest networking")
        )
        #expect(
            statuses[.cloudKit]
                == .unavailable(
                    reason: "CloudKit requires a paid developer profile. Local storage remains available."
                )
        )
        #expect(statuses[.appGroups] == .degraded(fallback: "App container only"))
        #expect(statuses[.associatedDomains] == .degraded(fallback: "Manual URL entry"))
    }

    @Test func microphoneMatrix() {
        for permission in GuestAudioCapturePermission.allCases {
            let withoutInput = CapabilityStatusResolver.statuses(
                for: CapabilityEvidence(
                    hasAudioInput: false,
                    microphonePermission: permission
                )
            )
            #expect(
                withoutInput[.microphoneCapture]
                    == .unavailable(reason: "No audio input is available.")
            )
        }

        let denied = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(
                hasAudioInput: true,
                microphonePermission: .denied
            )
        )
        #expect(
            denied[.microphoneCapture]
                == .unavailable(reason: "Microphone access is denied.")
        )

        let undetermined = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(
                hasAudioInput: true,
                microphonePermission: .unknown
            )
        )
        #expect(undetermined[.microphoneCapture] == .available)

        let granted = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(
                hasAudioInput: true,
                microphonePermission: .granted
            )
        )
        #expect(granted[.microphoneCapture] == .available)
    }

    @Test func notificationAuthorizationMatrix() {
        let denied = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(notificationAuthorization: .denied)
        )
        #expect(
            denied[.notifications]
                == .unavailable(reason: "Notification permission is denied.")
        )

        let authorized = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(notificationAuthorization: .authorized)
        )
        #expect(authorized[.notifications] == .available)

        let notDetermined = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(notificationAuthorization: .notDetermined)
        )
        #expect(notDetermined[.notifications] == .available)
    }

    @Test func faceIDMatrix() {
        let missingUsageDescription = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(
                hasFaceIDUsageDescription: false,
                hasBiometrics: true
            )
        )
        #expect(
            missingUsageDescription[.faceID]
                == .unavailable(reason: "Face ID usage is not declared in Info.plist.")
        )

        let missingBiometrics = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(
                hasFaceIDUsageDescription: true,
                hasBiometrics: false
            )
        )
        #expect(
            missingBiometrics[.faceID]
                == .unavailable(
                    reason: "Face ID or biometrics are not available on this device."
                )
        )

        let available = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(
                hasFaceIDUsageDescription: true,
                hasBiometrics: true
            )
        )
        #expect(available[.faceID] == .available)
    }

    @Test func liveActivityMatrix() {
        let declaredButDisabled = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(
                declaresLiveActivities: true,
                liveActivitiesEnabled: false
            )
        )
        #expect(
            declaredButDisabled[.liveActivities]
                == .unavailable(reason: "Live Activities are disabled.")
        )

        let undeclaredButEnabled = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(
                declaresLiveActivities: false,
                liveActivitiesEnabled: true
            )
        )
        #expect(
            undeclaredButEnabled[.liveActivities]
                == .unavailable(
                    reason: "Live Activities are not declared in Info.plist."
                )
        )

        let available = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(
                declaresLiveActivities: true,
                liveActivitiesEnabled: true
            )
        )
        #expect(available[.liveActivities] == .available)
    }

    @Test func simulatorEvidenceFallsBackToSoftwareRendering() {
        let statuses = CapabilityStatusResolver.statuses(
            for: CapabilityEvidence(hasMetalDevice: false)
        )
        #expect(
            statuses[.gpuAcceleration]
                == .degraded(fallback: "Software rendering (llvmpipe)")
        )
    }
}
