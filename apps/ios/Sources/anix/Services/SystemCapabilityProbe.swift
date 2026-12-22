@preconcurrency import ActivityKit
import AnixShell
@preconcurrency import AVFoundation
import Foundation
import LocalAuthentication
import Metal
import UIKit
import UserNotifications

/// Probes host capabilities used by the runtime settings panel.
///
/// Every input comes from public iOS APIs and Info.plist or bundle metadata.
/// The probe never requests permissions, performs network or CloudKit calls,
/// or queries private entitlement APIs. Missing metadata is treated as
/// unavailable or degraded instead of crashing.
struct SystemCapabilityProbe: CapabilityProbing {
    init() {}

    nonisolated func probe() async -> [CapabilityKind: CapabilityStatus] {
        var initial = Self.bundleEvidence()
        initial.hasICloudIdentity = FileManager.default.ubiquityIdentityToken != nil
        initial.notificationAuthorization = await Self.notificationAuthorization()
        let baseEvidence = initial

        let evidence = await MainActor.run {
            var runtime = baseEvidence
            runtime.hasAudioInput = AVAudioSession.sharedInstance().isInputAvailable
            runtime.microphonePermission = Self.microphonePermission()
            #if targetEnvironment(simulator)
            runtime.hasMetalDevice = false
            #else
            runtime.hasMetalDevice = MTLCreateSystemDefaultDevice() != nil
            #endif
            runtime.supportsMultipleScenes = UIApplication.shared.supportsMultipleScenes
            runtime.hasExternalDisplay = UIScreen.screens.count > 1
            runtime.liveActivitiesEnabled = ActivityAuthorizationInfo().areActivitiesEnabled
            runtime.hasBiometrics = Self.hasBiometrics(
                hasFaceIDUsageDescription: runtime.hasFaceIDUsageDescription
            )
            return runtime
        }

        return CapabilityStatusResolver.statuses(for: evidence)
    }

    // MARK: - Bundle evidence

    private nonisolated static func bundleEvidence() -> CapabilityEvidence {
        let bundle = Bundle.main
        let info = bundle.infoDictionary ?? [:]
        var evidence = CapabilityEvidence()
        evidence.hasFaceIDUsageDescription = hasFaceIDUsageDescription(in: info)
        evidence.declaresLiveActivities = (info["NSSupportsLiveActivities"] as? Bool) == true
        evidence.hasAnixURLScheme = hasURLScheme("anix", in: info)
        evidence.hasAppIntentsMetadata = FileManager.default.fileExists(
            atPath: bundle.bundleURL.appendingPathComponent("Metadata.appintents").path
        )
        let extensionIdentifiers = embeddedExtensionIdentifiers(in: bundle)
        evidence.hasWidgetExtension = extensionIdentifiers.contains(
            "com.apple.widgetkit-extension"
        )
        evidence.hasFileProviderExtension = extensionIdentifiers.contains { identifier in
            identifier.hasPrefix("com.apple.fileprovider")
        }
        return evidence
    }

    private nonisolated static func hasFaceIDUsageDescription(
        in info: [String: Any]
    ) -> Bool {
        guard let description = info["NSFaceIDUsageDescription"] as? String else {
            return false
        }
        return !description.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private nonisolated static func hasURLScheme(
        _ scheme: String,
        in info: [String: Any]
    ) -> Bool {
        guard let urlTypes = info["CFBundleURLTypes"] as? [[String: Any]] else {
            return false
        }
        return urlTypes.contains { urlType in
            guard let schemes = urlType["CFBundleURLSchemes"] as? [String] else {
                return false
            }
            return schemes.contains(scheme)
        }
    }

    private nonisolated static func embeddedExtensionIdentifiers(
        in bundle: Bundle
    ) -> [String] {
        guard let pluginsURL = bundle.builtInPlugInsURL else { return [] }
        let pluginURLs =
            (try? FileManager.default.contentsOfDirectory(
                at: pluginsURL,
                includingPropertiesForKeys: nil,
                options: [.skipsHiddenFiles]
            )) ?? []
        var identifiers: [String] = []
        for url in pluginURLs where url.pathExtension == "appex" {
            guard let pluginBundle = Bundle(url: url) else { continue }
            let extensionInfo = pluginBundle.infoDictionary?["NSExtension"] as? [String: Any]
            if let identifier =
                extensionInfo?["NSExtensionPointIdentifier"] as? String
            {
                identifiers.append(identifier)
            }
        }
        return identifiers
    }

    // MARK: - Runtime evidence

    @MainActor
    private static func microphonePermission() -> GuestAudioCapturePermission {
        switch AVAudioApplication.shared.recordPermission {
        case .granted:
            return .granted
        case .denied:
            return .denied
        case .undetermined:
            return .unknown
        @unknown default:
            return .unknown
        }
    }

    @MainActor
    private static func hasBiometrics(hasFaceIDUsageDescription: Bool) -> Bool {
        guard hasFaceIDUsageDescription else { return false }
        let context = LAContext()
        return context.canEvaluatePolicy(
            .deviceOwnerAuthenticationWithBiometrics,
            error: nil
        )
    }

    @MainActor
    private static func notificationAuthorization() async -> NotificationAuthorization {
        let settings = await UNUserNotificationCenter.current().notificationSettings()
        switch settings.authorizationStatus {
        case .authorized, .provisional, .ephemeral:
            return .authorized
        case .denied:
            return .denied
        case .notDetermined:
            return .notDetermined
        @unknown default:
            return .denied
        }
    }
}
