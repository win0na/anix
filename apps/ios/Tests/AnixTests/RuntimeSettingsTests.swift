#if DEBUG
import Foundation
import Testing
@testable import AnixShell

private struct StubCapabilityProbe: CapabilityProbing {
    let statuses: [CapabilityKind: CapabilityStatus]

    func probe() async -> [CapabilityKind: CapabilityStatus] {
        statuses
    }
}

private func allAvailableStatuses(
    overrides: [CapabilityKind: CapabilityStatus] = [:]
) -> [CapabilityKind: CapabilityStatus] {
    var statuses: [CapabilityKind: CapabilityStatus] = [:]
    for kind in CapabilityKind.allCases {
        statuses[kind] = .available
    }
    for (kind, status) in overrides {
        statuses[kind] = status
    }
    return statuses
}

@MainActor
@Suite("Runtime settings")
struct RuntimeSettingsTests {
    private func makeModel(
        settings: RuntimeSettings = .defaults,
        behavior: FixtureRuntimeSettingsBehavior = FixtureRuntimeSettingsBehavior(),
        profile: FixtureCapabilityProfile = .freeSideload
    ) async -> (RuntimeSettingsModel, FixtureRuntimeSettingsService) {
        let service = FixtureRuntimeSettingsService(settings: settings, behavior: behavior)
        let model = RuntimeSettingsModel(
            service: service,
            capabilities: FixtureCapabilityProbe(profile: profile)
        )
        await model.load()
        return (model, service)
    }

    private func makeModel(
        service: FixtureRuntimeSettingsService,
        capabilities: any CapabilityProbing
    ) async -> RuntimeSettingsModel {
        let model = RuntimeSettingsModel(service: service, capabilities: capabilities)
        await model.load()
        return model
    }

    // MARK: Defaults and loading

    @Test func runtimeSettingsDefaultsAndRangesAreSafe() {
        let defaults = RuntimeSettings.defaults
        #expect(RuntimeSettings.memoryOptions.contains(defaults.guestMemoryMB))
        #expect(RuntimeSettings.cpuRange.contains(defaults.guestCPUCount))
        #expect(defaults.gpuBackend == .auto)
        #expect(!defaults.enableJIT)
        #expect(!defaults.audioCaptureEnabled)
        #expect(defaults.keepAliveMode == .pausedOnSuspend)
        #expect(GPUBackend.allCases == [.auto, .virgl, .venus, .software])
        #expect(KeepAliveMode.allCases == [
            .pausedOnSuspend,
            .optInAudio,
            .allowedBackground,
        ])
        #expect(CapabilityKind.allCases.count == 18)
    }

    @Test func startsIdleWithoutLoadingOrResetting() async {
        let service = FixtureRuntimeSettingsService(
            settings: RuntimeSettings(guestMemoryMB: 8192)
        )
        let model = RuntimeSettingsModel(
            service: service,
            capabilities: FixtureCapabilityProbe()
        )

        #expect(model.loadState == .idle)
        #expect(model.savedSettings == .defaults)
        #expect(model.draftSettings == .defaults)
        #expect(!model.isDirty)
        #expect(!model.isSaving)
        #expect(!model.isResetting)

        let loads = await service.loadCount
        let resets = await service.resetCount
        let saves = await service.saveRequests
        #expect(loads == 0)
        #expect(resets == 0)
        #expect(saves.isEmpty)
    }

    @Test func loadsSavedSettingsIntoDraftAndProbesCapabilities() async {
        let settings = RuntimeSettings(
            guestMemoryMB: 8192,
            guestCPUCount: 4,
            gpuBackend: .venus,
            enableJIT: true,
            audioPlaybackEnabled: false,
            audioCaptureEnabled: true,
            keepAliveMode: .allowedBackground
        )
        let (model, service) = await makeModel(
            settings: settings,
            profile: .developerSigned
        )

        #expect(model.loadState == .loaded)
        #expect(!model.isLoading)
        #expect(model.savedSettings == settings)
        #expect(model.draftSettings == settings)
        #expect(!model.isDirty)
        #expect(model.errorMessage == nil)
        #expect(model.validationErrors.isEmpty)
        #expect(model.capabilityStatuses.count == CapabilityKind.allCases.count)
        #expect(model.capabilityStatus(for: .jit) == .available)
        #expect(model.canEnableJIT)
        #expect(model.canEnableAudioCapture)

        let loads = await service.loadCount
        #expect(loads == 1)
        let saves = await service.saveRequests
        #expect(saves.isEmpty)
        let resets = await service.resetCount
        #expect(resets == 0)
    }

    @Test func loadFailureSurfacesErrorAndKeepsDefaults() async {
        let service = FixtureRuntimeSettingsService(
            settings: RuntimeSettings(guestMemoryMB: 8192),
            behavior: FixtureRuntimeSettingsBehavior(failsLoad: true)
        )
        let model = RuntimeSettingsModel(
            service: service,
            capabilities: FixtureCapabilityProbe()
        )

        await model.load()

        #expect(model.loadState.errorMessage != nil)
        #expect(!model.isLoading)
        #expect(model.errorMessage != nil)
        #expect(model.savedSettings == .defaults)
        #expect(model.draftSettings == .defaults)
        #expect(!model.isDirty)
        #expect(model.capabilityStatuses.count == CapabilityKind.allCases.count)
        let loads = await service.loadCount
        #expect(loads == 1)
    }

    // MARK: Dirty tracking and validation

    @Test func draftEditsTrackDirtyStateAndCanBeDiscarded() async {
        let (model, _) = await makeModel()
        #expect(!model.isDirty)

        model.draftSettings.guestMemoryMB = 8192
        #expect(model.isDirty)

        model.draftSettings.guestMemoryMB = RuntimeSettings.defaults.guestMemoryMB
        #expect(!model.isDirty)

        model.draftSettings.guestCPUCount = 4
        #expect(model.isDirty)
        model.discardChanges()
        #expect(model.draftSettings == model.savedSettings)
        #expect(!model.isDirty)
        #expect(model.errorMessage == nil)
    }

    @Test func validationRejectsMemoryOutsideRange() async {
        let (model, _) = await makeModel()

        model.draftSettings.guestMemoryMB = RuntimeSettings.minMemoryMB - 1
        #expect(model.validationErrors.contains { $0.contains("Guest memory") })

        model.draftSettings.guestMemoryMB = RuntimeSettings.maxMemoryMB + 1
        #expect(model.validationErrors.contains { $0.contains("Guest memory") })

        model.draftSettings.guestMemoryMB = RuntimeSettings.minMemoryMB
        #expect(model.validationErrors.isEmpty)

        model.draftSettings.guestMemoryMB = RuntimeSettings.maxMemoryMB
        #expect(model.validationErrors.isEmpty)
    }

    @Test func validationRejectsCPUCountOutsideRange() async {
        let (model, _) = await makeModel()

        model.draftSettings.guestCPUCount = RuntimeSettings.minCPUCount - 1
        #expect(model.validationErrors.contains { $0.contains("Guest CPUs") })

        model.draftSettings.guestCPUCount = RuntimeSettings.maxCPUCount + 1
        #expect(model.validationErrors.contains { $0.contains("Guest CPUs") })

        model.draftSettings.guestCPUCount = RuntimeSettings.minCPUCount
        #expect(model.validationErrors.isEmpty)

        model.draftSettings.guestCPUCount = RuntimeSettings.maxCPUCount
        #expect(model.validationErrors.isEmpty)
    }

    @Test func freeSideloadValidationBlocksJITAndAudioCapture() async {
        let (model, service) = await makeModel()

        model.draftSettings.enableJIT = true
        #expect(model.validationErrors.contains { $0.contains("JIT") })
        let jitSaved = await model.save()
        #expect(!jitSaved)
        #expect(model.errorMessage != nil)
        #expect(model.isDirty)
        let jitRequests = await service.saveRequests
        #expect(jitRequests.isEmpty)

        model.discardChanges()
        #expect(!model.isDirty)
        #expect(model.errorMessage == nil)

        model.draftSettings.audioCaptureEnabled = true
        #expect(model.validationErrors.contains { $0.contains("Microphone capture") })
        let captureSaved = await model.save()
        #expect(!captureSaved)
        let captureRequests = await service.saveRequests
        #expect(captureRequests.isEmpty)
    }

    @Test func unavailableCapabilitiesBlockJITCaptureAndBackgroundKeepAlive() async {
        let service = FixtureRuntimeSettingsService()
        let model = await makeModel(
            service: service,
            capabilities: UnavailableCapabilityProbe()
        )

        model.draftSettings.enableJIT = true
        #expect(model.validationErrors.contains { $0.contains("JIT") })

        model.draftSettings.enableJIT = false
        model.draftSettings.audioCaptureEnabled = true
        #expect(model.validationErrors.contains { $0.contains("Microphone capture") })

        model.draftSettings.audioCaptureEnabled = false
        model.draftSettings.keepAliveMode = .optInAudio
        #expect(model.validationErrors.contains { $0.contains("Background keep alive") })

        model.draftSettings.keepAliveMode = .pausedOnSuspend
        #expect(model.validationErrors.isEmpty)
    }

    @Test func developerSignedAllowsJITCaptureAndBackgroundKeepAlive() async {
        let (model, service) = await makeModel(profile: .developerSigned)

        model.draftSettings.enableJIT = true
        model.draftSettings.audioCaptureEnabled = true
        model.draftSettings.keepAliveMode = .allowedBackground
        model.draftSettings.gpuBackend = .venus
        #expect(model.validationErrors.isEmpty)

        let saved = await model.save()
        #expect(saved)
        #expect(!model.isDirty)
        #expect(!model.isSaving)
        #expect(model.errorMessage == nil)
        #expect(model.savedSettings.enableJIT)
        #expect(model.savedSettings.audioCaptureEnabled)
        #expect(model.savedSettings.keepAliveMode == .allowedBackground)
        #expect(model.savedSettings.gpuBackend == .venus)

        let requests = await service.saveRequests
        #expect(requests == [model.savedSettings])
    }

    @Test func missingCapabilityStatusDefaultsToUnavailable() async {
        let model = await makeModel(
            service: FixtureRuntimeSettingsService(),
            capabilities: StubCapabilityProbe(statuses: [:])
        )

        let status = model.capabilityStatus(for: .jit)
        #expect(status.isUnavailable)
        #expect(status.unavailableReason?.contains("JIT Compilation") == true)
    }

    // MARK: Background keep alive

    @Test func degradedBackgroundKeepAliveFallsBackToPausedOnSuspend() async {
        let (model, service) = await makeModel(profile: .freeSideload)

        #expect(model.keepAliveCapabilityStatus.isDegraded)
        model.draftSettings.keepAliveMode = .optInAudio
        #expect(model.validationErrors.isEmpty)
        #expect(model.effectiveKeepAliveMode == .pausedOnSuspend)
        let keepAliveFallback = model.keepAliveFallbackExplanation ?? ""
        #expect(keepAliveFallback.contains("Pause on Suspend"))

        let saved = await model.save()
        #expect(saved)
        #expect(model.savedSettings.keepAliveMode == .pausedOnSuspend)
        #expect(model.draftSettings.keepAliveMode == .pausedOnSuspend)
        #expect(model.keepAliveFallbackExplanation == nil)

        let requests = await service.saveRequests
        #expect(requests.last?.keepAliveMode == .pausedOnSuspend)
    }

    @Test func unavailableBackgroundKeepAliveBlocksNonPausedModes() async {
        let probe = StubCapabilityProbe(
            statuses: allAvailableStatuses(overrides: [
                .backgroundKeepAlive: .unavailable(
                    reason: "Background execution is disabled."
                ),
            ])
        )
        let service = FixtureRuntimeSettingsService()
        let model = await makeModel(service: service, capabilities: probe)

        model.draftSettings.keepAliveMode = .allowedBackground
        #expect(model.validationErrors.contains { $0.contains("Background keep alive") })
        let saved = await model.save()
        #expect(!saved)
        let requests = await service.saveRequests
        #expect(requests.isEmpty)

        model.draftSettings.keepAliveMode = .pausedOnSuspend
        #expect(model.validationErrors.isEmpty)
        let retried = await model.save()
        #expect(retried)
    }

    // MARK: GPU fallback

    @Test func degradedGPUFallsBackToSoftwareOnSave() async {
        let (model, service) = await makeModel(profile: .freeSideload)

        #expect(model.gpuCapabilityStatus.isDegraded)
        #expect(model.draftSettings.gpuBackend == .auto)
        #expect(model.effectiveGPUBackend == .software)
        #expect(model.gpuFallbackExplanation?.contains("software rendering") == true)

        model.draftSettings.gpuBackend = .venus
        #expect(model.effectiveGPUBackend == .software)
        #expect(model.gpuFallbackExplanation?.contains("software rendering") == true)

        let saved = await model.save()
        #expect(saved)
        #expect(model.savedSettings.gpuBackend == .software)
        #expect(model.draftSettings.gpuBackend == .software)
        #expect(model.gpuFallbackExplanation == nil)

        let requests = await service.saveRequests
        #expect(requests.last?.gpuBackend == .software)
    }

    @Test func explicitSoftwareGPUBackendHasNoFallbackNotice() async {
        let (model, _) = await makeModel(profile: .freeSideload)
        model.draftSettings.gpuBackend = .software

        #expect(model.effectiveGPUBackend == .software)
        #expect(model.gpuFallbackExplanation == nil)
        #expect(model.validationErrors.isEmpty)
    }

    @Test func availableGPUPersistsSelectedBackend() async {
        let (model, service) = await makeModel(profile: .developerSigned)
        model.draftSettings.gpuBackend = .virgl

        #expect(model.effectiveGPUBackend == .virgl)
        #expect(model.gpuFallbackExplanation == nil)

        let saved = await model.save()
        #expect(saved)
        #expect(model.savedSettings.gpuBackend == .virgl)

        let requests = await service.saveRequests
        #expect(requests.last?.gpuBackend == .virgl)
    }

    @Test func unavailableGPUFallsBackToSoftware() async {
        let probe = StubCapabilityProbe(
            statuses: allAvailableStatuses(overrides: [
                .gpuAcceleration: .unavailable(reason: "GPU acceleration is not supported."),
            ])
        )
        let service = FixtureRuntimeSettingsService(
            settings: RuntimeSettings(gpuBackend: .virgl)
        )
        let model = await makeModel(service: service, capabilities: probe)

        #expect(model.effectiveGPUBackend == .software)
        #expect(model.gpuFallbackExplanation?.contains("not supported") == true)

        let saved = await model.save()
        #expect(saved)
        #expect(model.savedSettings.gpuBackend == .software)
    }

    // MARK: Saving and resetting

    @Test func savePersistsNormalizedDraftAndClearsDirtyState() async {
        let (model, service) = await makeModel(profile: .freeSideload)
        model.draftSettings.guestMemoryMB = 8192
        model.draftSettings.guestCPUCount = 4
        model.draftSettings.gpuBackend = .virgl
        model.draftSettings.audioPlaybackEnabled = false
        model.draftSettings.keepAliveMode = .optInAudio

        #expect(model.isDirty)
        #expect(model.validationErrors.isEmpty)

        let saved = await model.save()
        #expect(saved)
        #expect(!model.isDirty)
        #expect(!model.isSaving)
        #expect(model.errorMessage == nil)
        #expect(model.savedSettings.guestMemoryMB == 8192)
        #expect(model.savedSettings.guestCPUCount == 4)
        #expect(model.savedSettings.gpuBackend == .software)
        #expect(!model.savedSettings.audioPlaybackEnabled)
        #expect(!model.savedSettings.audioCaptureEnabled)
        #expect(!model.savedSettings.enableJIT)
        #expect(model.savedSettings.keepAliveMode == .pausedOnSuspend)
        #expect(model.draftSettings == model.savedSettings)

        let requests = await service.saveRequests
        #expect(requests == [model.savedSettings])
        let current = await service.currentSettings
        #expect(current == model.savedSettings)
    }

    @Test func saveFailureKeepsDraftAndReportsError() async {
        let initial = RuntimeSettings(guestMemoryMB: 4096)
        let (model, service) = await makeModel(
            settings: initial,
            behavior: FixtureRuntimeSettingsBehavior(failsSave: true),
            profile: .developerSigned
        )
        model.draftSettings.guestMemoryMB = 8192

        let saved = await model.save()
        #expect(!saved)
        #expect(!model.isSaving)
        #expect(model.errorMessage?.contains("could not be saved") == true)
        #expect(model.savedSettings == initial)
        #expect(model.draftSettings.guestMemoryMB == 8192)
        #expect(model.isDirty)

        let requests = await service.saveRequests
        #expect(requests.count == 1)
        let current = await service.currentSettings
        #expect(current == initial)
    }

    @Test func resetRestoresDefaultsOnlyWhenCalledExplicitly() async {
        let initial = RuntimeSettings(
            guestMemoryMB: 8192,
            guestCPUCount: 4,
            gpuBackend: .venus,
            enableJIT: true,
            audioPlaybackEnabled: false,
            audioCaptureEnabled: true,
            keepAliveMode: .optInAudio
        )
        let (model, service) = await makeModel(
            settings: initial,
            profile: .developerSigned
        )

        #expect(model.savedSettings == initial)
        var resets = await service.resetCount
        #expect(resets == 0)

        model.draftSettings.guestCPUCount = 1
        #expect(model.isDirty)
        resets = await service.resetCount
        #expect(resets == 0)

        let reset = await model.resetToDefaults()
        #expect(reset)
        #expect(model.savedSettings == .defaults)
        #expect(model.draftSettings == .defaults)
        #expect(!model.isDirty)
        #expect(!model.isResetting)
        #expect(model.errorMessage == nil)

        resets = await service.resetCount
        #expect(resets == 1)
        let current = await service.currentSettings
        #expect(current == .defaults)
    }

    @Test func resetFailureKeepsSettingsAndReportsError() async {
        let initial = RuntimeSettings(guestMemoryMB: 8192)
        let (model, service) = await makeModel(
            settings: initial,
            behavior: FixtureRuntimeSettingsBehavior(failsReset: true),
            profile: .developerSigned
        )
        model.draftSettings.guestCPUCount = 4

        let reset = await model.resetToDefaults()
        #expect(!reset)
        #expect(!model.isResetting)
        #expect(model.errorMessage?.contains("could not be reset") == true)
        #expect(model.savedSettings == initial)
        #expect(model.draftSettings.guestCPUCount == 4)
        #expect(model.isDirty)

        let resets = await service.resetCount
        #expect(resets == 1)
        let current = await service.currentSettings
        #expect(current == initial)
    }

    // MARK: Unavailable implementations and capability display

    @Test func unavailableServicesSurfaceErrors() async {
        let probe = UnavailableCapabilityProbe()
        let statuses = await probe.probe()
        #expect(statuses.count == CapabilityKind.allCases.count)
        for kind in CapabilityKind.allCases {
            #expect(statuses[kind]?.isUnavailable == true)
            #expect(statuses[kind]?.unavailableReason != nil)
        }

        let model = RuntimeSettingsModel(
            service: UnavailableRuntimeSettingsService(),
            capabilities: probe
        )
        await model.load()
        #expect(model.loadState.errorMessage != nil)
        #expect(!model.isLoading)
        #expect(model.errorMessage?.contains("not linked") == true)
        #expect(model.capabilityStatus(for: .jit).isUnavailable)

        let saved = await model.save()
        #expect(!saved)
        #expect(!model.isSaving)
        #expect(model.errorMessage?.contains("not linked") == true)

        let reset = await model.resetToDefaults()
        #expect(!reset)
        #expect(!model.isResetting)
        #expect(model.errorMessage?.contains("not linked") == true)
    }

    @Test func capabilityStatusExposesDisplayTitlesAndFallbackExplanations() {
        let available = CapabilityStatus.available
        let degraded = CapabilityStatus.degraded(fallback: "Software rendering")
        let unavailable = CapabilityStatus.unavailable(reason: "No entitlement")

        #expect(available.displayTitle == "Available")
        #expect(available.isAvailable)
        #expect(available.fallbackExplanation == nil)
        #expect(available.unavailableReason == nil)

        #expect(degraded.displayTitle == "Degraded")
        #expect(degraded.isDegraded)
        #expect(degraded.fallback == "Software rendering")
        #expect(degraded.fallbackExplanation == "Fallback: Software rendering.")
        #expect(degraded.detailText.contains("Software rendering"))

        #expect(unavailable.displayTitle == "Unavailable")
        #expect(unavailable.isUnavailable)
        #expect(unavailable.unavailableReason == "No entitlement")
        #expect(unavailable.detailText == "No entitlement")
        #expect(unavailable.fallbackExplanation == nil)
    }

    // MARK: Fixtures and wiring

    @Test func fixtureProfilesAreDeterministicAndDistinct() async {
        let freeA = await FixtureCapabilityProbe(profile: .freeSideload).probe()
        let freeB = await FixtureCapabilityProbe(profile: .freeSideload).probe()
        let signed = await FixtureCapabilityProbe(profile: .developerSigned).probe()

        #expect(FixtureCapabilityProfile.allCases.count == 2)
        #expect(freeA == freeB)
        #expect(freeA != signed)
        #expect(freeA.count == CapabilityKind.allCases.count)
        #expect(signed.values.allSatisfy { $0.isAvailable })

        #expect(freeA[.jit]?.isUnavailable == true)
        let jitReason = freeA[.jit]?.unavailableReason ?? ""
        #expect(jitReason.localizedCaseInsensitiveContains("developer-signed"))
        #expect(freeA[.gpuAcceleration]?.isDegraded == true)
        let gpuFallback = freeA[.gpuAcceleration]?.fallback ?? ""
        #expect(gpuFallback.localizedCaseInsensitiveContains("software"))
        #expect(freeA[.iCloudBackup]?.isUnavailable == true)
        let backupReason = freeA[.iCloudBackup]?.unavailableReason ?? ""
        #expect(backupReason.localizedCaseInsensitiveContains("local backup"))
        #expect(freeA[.backgroundKeepAlive]?.isDegraded == true)
        #expect(freeA[.microphoneCapture]?.isUnavailable == true)
        #expect(freeA[.localNetwork] == .available)
        #expect(freeA[.faceID] == .available)
        #expect(freeA[.appIntentsShortcuts] == .available)
        #expect(freeA[.widgets] == .available)
        #expect(freeA[.liveActivities] == .available)
        #expect(freeA[.urlQRHandling] == .available)
        #expect(freeA[.cloudKit]?.isUnavailable == true)
        let cloudKitReason = freeA[.cloudKit]?.unavailableReason ?? ""
        #expect(cloudKitReason.localizedCaseInsensitiveContains("local storage"))
        #expect(freeA[.appGroups]?.fallback == "App container only")
        #expect(freeA[.fileProvider]?.fallback == "Document picker bookmarks")
        #expect(freeA[.associatedDomains]?.fallback == "Manual URL entry")
        #expect(signed[.jit] == .available)
        #expect(signed[.cloudKit] == .available)
        #expect(signed[.appGroups] == .available)
        #expect(signed[.associatedDomains] == .available)
    }

    @Test func fixtureSettingsServiceRecordsSavesAndResets() async throws {
        let initial = RuntimeSettings(guestMemoryMB: 8192, guestCPUCount: 4)
        let service = FixtureRuntimeSettingsService(settings: initial)

        let first = try await service.loadSettings()
        let second = try await service.loadSettings()
        #expect(first == initial)
        #expect(second == initial)

        let updated = RuntimeSettings(guestMemoryMB: 2048, guestCPUCount: 1)
        try await service.saveSettings(updated)
        let currentAfterSave = await service.currentSettings
        #expect(currentAfterSave == updated)
        let requests = await service.saveRequests
        #expect(requests == [updated])

        let reset = try await service.resetSettings()
        #expect(reset == .defaults)
        let currentAfterReset = await service.currentSettings
        #expect(currentAfterReset == .defaults)
        let resets = await service.resetCount
        #expect(resets == 1)
        let loads = await service.loadCount
        #expect(loads == 2)
    }

    @Test func fixtureContainerWiresRuntimeSettingsAndCapabilityProfiles() async {
        let freeFixtures = FixtureContainer(
            arguments: ["-anixFixture", "-anixSkipBootstrap"]
        )
        #expect(freeFixtures.capabilities.profile == .freeSideload)
        let freeModel = freeFixtures.makeModel()
        let freeSettingsModel = RuntimeSettingsModel(
            service: freeModel.runtimeSettings,
            capabilities: freeModel.capabilities
        )
        await freeSettingsModel.load()
        #expect(freeSettingsModel.capabilityStatus(for: .jit).isUnavailable)

        freeSettingsModel.draftSettings.guestMemoryMB = 8192
        let saved = await freeSettingsModel.save()
        #expect(saved)
        let savedSettings = await freeFixtures.runtimeSettings.currentSettings
        #expect(savedSettings.guestMemoryMB == 8192)
        #expect(savedSettings.gpuBackend == .software)

        let signedFixtures = FixtureContainer(arguments: [
            "-anixFixture",
            "-anixFixtureDeveloperSigned",
        ])
        #expect(signedFixtures.capabilities.profile == .developerSigned)
        let signedModel = signedFixtures.makeModel()
        let signedStatuses = await signedModel.capabilities.probe()
        #expect(signedStatuses[.jit] == .available)
    }

    @Test func developerSignedFixtureLaunchArgumentSelectsFixtures() {
        let options = LaunchOptions(arguments: ["anix", "-anixFixtureDeveloperSigned"])
        #expect(options.fixtureDeveloperSigned)
        #expect(options.useFixtures)
        #expect(!LaunchOptions(arguments: ["anix"]).fixtureDeveloperSigned)
    }

    @Test func appModelDefaultsToUnavailableRuntimeSettingsServices() async {
        let appModel = AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer()
        )
        let settingsModel = RuntimeSettingsModel(
            service: appModel.runtimeSettings,
            capabilities: appModel.capabilities
        )

        await settingsModel.load()
        #expect(settingsModel.loadState.errorMessage != nil)
        #expect(settingsModel.capabilityStatus(for: .jit).isUnavailable)
    }
}
#endif
