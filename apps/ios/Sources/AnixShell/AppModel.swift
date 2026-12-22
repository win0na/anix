import AnixCore
import Foundation
import Observation

/// The app's single source of truth across scenes.
///
/// The model outlives individual window scenes: the desktop scene, each guest
/// window scene, and future external-display scenes share one instance. All
/// side effects go through injected protocols so unit tests and debug launch
/// arguments can substitute deterministic fixtures; the real implementations
/// live in the `anix-ios` crate.
@MainActor
@Observable
public final class AppModel {
    // MARK: Injected services

    private let runtime: any RuntimeControlling
    private let bootstrap: any BootstrapServicing
    private let secrets: any SecretsBrokering
    private let configRepositoryStore: any ConfigRepoStoring
    private let inventory: any HostInventoryLoading
    private let clock: any Clock
    private let biometrics: any BiometricAuthorizing
    public let fileBrowser: any FileBrowserServicing
    public let terminal: any TerminalSessionServicing
    public let hostHub: any HostHubServicing
    public let hostProvisioning: any HostProvisioningServicing
    public let hostCreation: any HostCreationServicing
    public let secretMigration: any SecretMigrationServicing
    public let secretLifecycle: any SecretLifecycleServicing
    public let sopsRecipients: any SopsRecipientServicing
    public let runtimeSettings: any RuntimeSettingsServicing
    public let capabilities: any CapabilityProbing
    public let accountDefaults: any AccountDefaultsStoring
    public let backups: any BackupServicing
    public let driveBookmarks: any DriveBookmarkServicing
    public let clipboard: any ClipboardServicing
    public let notifications: any NotificationServicing
    private let widgetSnapshots: any WidgetSnapshotStoring
    private let widgetTimelineReloader: any WidgetTimelineReloading
    private let liveActivities: any LiveActivityServicing
    public let mediaSession: any MediaSessionServicing
    private let backgroundKeepAlive: any BackgroundKeepAliveServicing
    public let guestAudio: any GuestAudioServicing
    public let guestAudioTransport: (any AnixSessionAudioTransporting)?

    // MARK: Launch and first-run state

    public private(set) var launchPhase: LaunchPhase = .launching
    public private(set) var wizardState: WizardState = .active(.configRepository)
    public private(set) var wizardError: String?
    public private(set) var configRepositoryError: String?
    public private(set) var hostNameError: String?
    public private(set) var bootstrapState: BootstrapState = .idle
    public private(set) var bootstrapLiveActivityError: String?
    public private(set) var activeRepository: ConfigRepositorySummary?
    public private(set) var configRepositories: [ConfigRepositorySummary] = []
    public private(set) var hasDeviceAgeKey = false
    public private(set) var recoveryCode: RecoveryCode?
    public private(set) var isGeneratingDeviceAgeKey = false
    public private(set) var secretsError: String?
    public private(set) var isRecoveryCodeRevealed = false
    public private(set) var sopsRecipientList: [SopsRecipient] = []
    public private(set) var sopsRecipientError: String?
    public private(set) var auditTrail = AuditTrail()
    public private(set) var brokerAuthorizer = SecretBrokerAuthorizer()
    public private(set) var brokerApprovalError: String?

    /// The local device host name being edited in the wizard.
    public var deviceHostName: String

    public let deviceKind: DeviceKind
    public let biometricsEnabled: Bool

    // MARK: Runtime, hosts, and status

    public private(set) var runtimeState: RuntimeState = .unavailable
    public private(set) var hosts: [HostSummary] = []
    public private(set) var hostsState: LoadState = .idle
    public private(set) var hostCreationError: String?
    public private(set) var pendingSecretMigrationRequest: SecretMigrationRequest?
    public private(set) var secretMigrationReceipt: SecretMigrationReceipt?
    public private(set) var secretMigrationError: String?
    public private(set) var secretMigrationDiscoveryError: String?
    public private(set) var secretLifecyclePlan: SecretLifecyclePlan?
    public private(set) var secretLifecycleReceipt: SecretLifecycleReceipt?
    public private(set) var secretLifecycleError: String?
    public private(set) var backupReceipts: [BackupReceipt] = []
    public private(set) var latestBackupReceipt: BackupReceipt?
    public private(set) var backupError: String?
    public private(set) var isBackingUp = false
    public var activeHostID: HostSummary.ID?
    public var pendingHostManagerHostID: HostSummary.ID?
    public var pendingHostManagerHostName: String?
    public private(set) var systemStatus: SystemStatus
    public private(set) var currentTime: Date
    public private(set) var lastCheckpointAt: Date?
    public private(set) var fileLocksReleased = false
    public private(set) var backgroundKeepAlivePhase: BackgroundKeepAlivePhase = .inactive
    private var isStartingBackgroundKeepAlive = false
    private var backgroundKeepAliveGeneration = 0
    private var isCheckpointingForBackground = false

    /// The failure message when the background keep alive task failed to start.
    public var backgroundKeepAliveError: String? {
        backgroundKeepAlivePhase.errorMessage
    }

    // MARK: Guest audio

    /// The latest published guest audio bridge state.
    public private(set) var guestAudioState: GuestAudioState
    private var guestAudioPump: GuestAudioPump?
    private var appliedGuestAudioPlayback: Bool?
    private var appliedGuestAudioCapture: Bool?
    private var isConfiguringGuestAudio = false
    private var needsGuestAudioConfiguration = false
    private var pendingGuestAudioForce = false

    // MARK: Workspaces

    public private(set) var workspaces: [Workspace]
    public private(set) var activeWorkspaceID: WorkspaceID
    public private(set) var apps: [AppDescriptor]

    // MARK: Scene lifecycle bookkeeping

    private var scenePhases: [String: AppLifecyclePhase] = [:]
    private var appliedPhase: AppLifecyclePhase?
    private var isBootstrapLiveActivityActive = false

    // MARK: Init

    public init(
        runtime: any RuntimeControlling,
        bootstrap: any BootstrapServicing,
        secrets: any SecretsBrokering,
        configRepository: any ConfigRepoStoring,
        inventory: any HostInventoryLoading,
        clock: any Clock,
        biometrics: any BiometricAuthorizing,
        deviceKind: DeviceKind = .pad,
        launchAtDesktop: Bool = false,
        systemStatus: SystemStatus = SystemStatus(),
        apps: [AppDescriptor] = AppDescriptor.defaultCatalog,
        biometricsEnabled: Bool = true,
        fileBrowser: any FileBrowserServicing = UnavailableFileBrowserService(),
        terminal: any TerminalSessionServicing = UnavailableTerminalService(),
        hostHub: any HostHubServicing = UnavailableHostHubService(),
        hostProvisioning: any HostProvisioningServicing = UnavailableHostProvisioningService(),
        hostCreation: any HostCreationServicing = UnavailableHostCreationService(),
        secretMigration: any SecretMigrationServicing = UnavailableSecretMigrationService(),
        secretLifecycle: any SecretLifecycleServicing = UnavailableSecretLifecycleService(),
        sopsRecipients: any SopsRecipientServicing = UnavailableSopsRecipientService(),
        runtimeSettings: any RuntimeSettingsServicing = UnavailableRuntimeSettingsService(),
        capabilities: any CapabilityProbing = UnavailableCapabilityProbe(),
        accountDefaults: any AccountDefaultsStoring = UnavailableAccountDefaultsStore(),
        backups: any BackupServicing = UnavailableBackupService(),
        driveBookmarks: any DriveBookmarkServicing = UnavailableDriveBookmarkService(),
        clipboard: any ClipboardServicing = UnavailableClipboardService(),
        notifications: any NotificationServicing = UnavailableNotificationService(),
        widgetSnapshots: any WidgetSnapshotStoring = UnavailableWidgetSnapshotStore(),
        widgetTimelineReloader: any WidgetTimelineReloading = UnavailableWidgetTimelineReloader(),
        liveActivities: any LiveActivityServicing = UnavailableLiveActivityService(),
        mediaSession: any MediaSessionServicing = UnavailableMediaSessionService(),
        backgroundKeepAlive: any BackgroundKeepAliveServicing = UnavailableBackgroundKeepAliveService(),
        guestAudio: any GuestAudioServicing = UnavailableGuestAudioService(),
        guestAudioTransport: (any AnixSessionAudioTransporting)? = nil
    ) {
        self.runtime = runtime
        self.bootstrap = bootstrap
        self.secrets = secrets
        self.configRepositoryStore = configRepository
        self.inventory = inventory
        self.clock = clock
        self.biometrics = biometrics
        self.fileBrowser = fileBrowser
        self.terminal = terminal
        self.hostHub = hostHub
        self.hostProvisioning = hostProvisioning
        self.hostCreation = hostCreation
        self.secretMigration = secretMigration
        self.secretLifecycle = secretLifecycle
        self.sopsRecipients = sopsRecipients
        self.runtimeSettings = runtimeSettings
        self.capabilities = capabilities
        self.accountDefaults = accountDefaults
        self.backups = backups
        self.driveBookmarks = driveBookmarks
        self.clipboard = clipboard
        self.notifications = notifications
        self.widgetSnapshots = widgetSnapshots
        self.widgetTimelineReloader = widgetTimelineReloader
        self.liveActivities = liveActivities
        self.mediaSession = mediaSession
        self.backgroundKeepAlive = backgroundKeepAlive
        self.guestAudio = guestAudio
        self.guestAudioTransport = guestAudioTransport
        self.guestAudioState = guestAudio.state
        self.deviceKind = deviceKind
        self.biometricsEnabled = biometricsEnabled
        self.deviceHostName = deviceKind.defaultHostName
        self.systemStatus = systemStatus
        self.currentTime = clock.now
        self.apps = apps

        let workspace = Workspace(name: "Main")
        self.workspaces = [workspace]
        self.activeWorkspaceID = workspace.id

        if launchAtDesktop {
            self.launchPhase = .desktop
            self.wizardState = .ready
            self.bootstrapState = .complete
        }

        self.nowPlaying = mediaSession.currentNowPlaying().map(MediaSessionPolicy.normalize)
        mediaSession.setRemoteCommandHandler { [weak self] command in
            self?.receiveMediaRemoteCommand(command)
        }
        backgroundKeepAlive.setEventHandler { [weak self] event in
            guard let self else { return }
            await self.handleBackgroundKeepAliveEvent(event)
        }
        if let reporter = runtime as? any RuntimeStateReporting {
            reporter.onStateChange = { [weak self] _ in
                await self?.handleRuntimeStateChange()
            }
        }
    }

    // MARK: Derived state

    public var activeWorkspace: Workspace? {
        workspaces.first { $0.id == activeWorkspaceID }
    }

    public var activeHost: HostSummary? {
        guard let activeHostID else { return nil }
        return hosts.first { $0.id == activeHostID }
    }

    public var activeWindowTitle: String? {
        activeWorkspace?.windows.first { $0.isActive && $0.isRunning }?.title
    }

    public var runningAppIDs: Set<String> {
        Set(workspaces.flatMap(\.windows).filter(\.isRunning).map(\.appID))
    }

    public var pinnedApps: [AppDescriptor] {
        apps.filter(\.isPinned)
    }

    public func window(_ id: GuestWindowID) -> GuestWindow? {
        workspaces.flatMap(\.windows).first { $0.id == id }
    }

    // MARK: Audit

    /// Records one redacted action in the bounded local audit trail.
    public func recordAudit(
        _ action: AuditAction,
        hostName: String = "",
        details: [String: String] = [:]
    ) {
        auditTrail.record(
            AuditEvent(
                timestamp: clock.now,
                action: action,
                hostName: hostName,
                details: details
            )
        )
    }

    // MARK: Launch

    /// Runs once when the root view appears.
    public func handleAppear() async {
        switch launchPhase {
        case .launching:
            await prepare()
        case .desktop:
            activeRepository = await configRepositoryStore.activeRepository()
            configRepositories = await configRepositoryStore.repositories()
            hasDeviceAgeKey = await secrets.deviceAgeKeyState() == .present
            await refreshSopsRecipients()
            await refreshHosts()
            await refreshRuntimeStatus()
            await refreshBackgroundKeepAlive()
        case .wizard:
            break
        }
    }

    /// Resumes the wizard at the first incomplete step.
    public func prepare() async {
        guard launchPhase == .launching else { return }
        activeRepository = await configRepositoryStore.activeRepository()
        configRepositories = await configRepositoryStore.repositories()
        hasDeviceAgeKey = await secrets.deviceAgeKeyState() == .present
        launchPhase = .wizard

        if activeRepository != nil && hasDeviceAgeKey {
            wizardState = .active(.bootstrap)
            await startBootstrap()
        } else if activeRepository != nil {
            wizardState = .active(.deviceHostName)
        } else {
            wizardState = .active(.configRepository)
        }
        publishWidgetSnapshot()
    }

    // MARK: Wizard: config repository

    public func createConfigRepository(displayName: String) async {
        let trimmed = displayName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            wizardError = "Enter a repository name."
            return
        }
        await chooseRepository {
            try await self.configRepositoryStore.createRepository(displayName: trimmed)
        }
    }

    public func cloneConfigRepository(remote: String) async {
        let trimmed = remote.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            wizardError = "Enter a repository URL."
            return
        }
        await chooseRepository {
            try await self.configRepositoryStore.cloneRepository(remote: trimmed)
        }
    }

    /// Switches the active config repository outside the wizard.
    public func selectConfigRepository(_ repository: ConfigRepositorySummary) async {
        do {
            try await configRepositoryStore.selectRepository(id: repository.id)
            activeRepository = repository
            wizardError = nil
            configRepositoryError = nil
            recordAudit(
                .repositorySwitched,
                details: [
                    "repository": repository.displayName,
                    "location": repository.location,
                ]
            )
            publishWidgetSnapshot()
        } catch {
            wizardError = error.localizedDescription
            configRepositoryError = error.localizedDescription
        }
    }

    /// Reloads the checkouts available for switching in Settings.
    public func refreshConfigRepositories() async {
        configRepositories = await configRepositoryStore.repositories()
    }

    /// Creates a new config repository from Settings without advancing the wizard.
    public func createAdditionalConfigRepository(displayName: String) async {
        let trimmed = displayName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            configRepositoryError = "Enter a repository name."
            return
        }
        await addConfigRepository {
            try await self.configRepositoryStore.createRepository(displayName: trimmed)
        }
    }

    /// Clones a config repository from Settings without advancing the wizard.
    public func cloneAdditionalConfigRepository(remote: String) async {
        let trimmed = remote.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            configRepositoryError = "Enter a repository URL."
            return
        }
        await addConfigRepository {
            try await self.configRepositoryStore.cloneRepository(remote: trimmed)
        }
    }

    private func addConfigRepository(
        _ operation: () async throws -> ConfigRepositorySummary
    ) async {
        configRepositoryError = nil
        do {
            let repository = try await operation()
            try await configRepositoryStore.selectRepository(id: repository.id)
            activeRepository = repository
            configRepositories = await configRepositoryStore.repositories()
            publishWidgetSnapshot()
        } catch {
            configRepositoryError = error.localizedDescription
        }
    }

    private func chooseRepository(
        _ operation: () async throws -> ConfigRepositorySummary
    ) async {
        wizardError = nil
        do {
            let repository = try await operation()
            try await configRepositoryStore.selectRepository(id: repository.id)
            activeRepository = repository
            configRepositories = await configRepositoryStore.repositories()
            wizardState = .active(.deviceHostName)
            publishWidgetSnapshot()
        } catch {
            wizardError = error.localizedDescription
        }
    }

    // MARK: Wizard: host name

    public func confirmDeviceHostName() {
        do {
            try HostName.validate(deviceHostName)
            deviceHostName = deviceHostName.trimmingCharacters(in: .whitespacesAndNewlines)
            hostNameError = nil
            wizardState = .active(.deviceKey)
        } catch {
            hostNameError = error.localizedDescription
        }
    }

    // MARK: Wizard: device key

    public func generateDeviceAgeKey() async {
        guard !isGeneratingDeviceAgeKey else { return }
        isGeneratingDeviceAgeKey = true
        defer { isGeneratingDeviceAgeKey = false }
        wizardError = nil
        if biometricsEnabled {
            let authorized = await biometrics.authorize(reason: "Create the device age key")
            guard authorized else {
                wizardError = "Biometric authorization is required to create the device age key."
                return
            }
        }
        do {
            recoveryCode = try await secrets.generateDeviceAgeKey()
            hasDeviceAgeKey = await secrets.deviceAgeKeyState() == .present
            guard hasDeviceAgeKey else {
                hideRecoveryCode()
                wizardError = "The device age key was not stored. Try again."
                return
            }
            isRecoveryCodeRevealed = true
            recordAudit(
                .deviceKeyCreated,
                hostName: deviceHostName,
                details: ["biometrics": biometricsEnabled ? "enabled" : "disabled"]
            )
        } catch {
            wizardError = error.localizedDescription
        }
    }

    /// Advances from the device key step after the recovery code was shown.
    public func confirmDeviceKey() async {
        guard wizardState == .active(.deviceKey) else { return }
        guard hasDeviceAgeKey else {
            wizardError = "Create the device age key before continuing."
            return
        }
        wizardError = nil
        hideRecoveryCode()
        wizardState = .active(.bootstrap)
        await startBootstrap()
    }

    // MARK: Wizard: bootstrap

    public func startBootstrap() async {
        if bootstrapState.isRunning { return }
        let initialProgress = BootstrapProgress(
            fraction: 0,
            message: BootstrapActivityState.runningMessage
        )
        bootstrapState = .running(initialProgress)
        bootstrapLiveActivityError = nil
        await beginBootstrapLiveActivity(state: BootstrapActivityState(progress: initialProgress))
        do {
            try await bootstrap.run { [weak self] progress in
                await self?.receive(progress)
            }
            bootstrapState = .complete
            wizardState = .ready
            await finishBootstrapLiveActivity(
                state: BootstrapActivityState.complete(),
                keepVisibleFor: BootstrapActivityState.defaultKeepVisibleDuration
            )
        } catch {
            let failedFraction: Double
            if case .running(let progress) = bootstrapState {
                failedFraction = BootstrapActivityState(progress: progress).fraction
            } else {
                failedFraction = initialProgress.fraction
            }
            bootstrapState = .failed(error.localizedDescription)
            await finishBootstrapLiveActivity(
                state: BootstrapActivityState.failed(fraction: failedFraction),
                keepVisibleFor: BootstrapActivityState.defaultKeepVisibleDuration
            )
        }
    }

    // MARK: Secrets

    /// Creates the device age key from Settings without advancing the wizard.
    public func createDeviceAgeKey() async {
        secretsError = nil
        if biometricsEnabled {
            let authorized = await biometrics.authorize(reason: "Create the device age key")
            guard authorized else {
                secretsError = "Biometric authorization is required to create the device age key."
                return
            }
        }
        do {
            recoveryCode = try await secrets.generateDeviceAgeKey()
            hasDeviceAgeKey = await secrets.deviceAgeKeyState() == .present
            isRecoveryCodeRevealed = true
            recordAudit(
                .deviceKeyCreated,
                hostName: deviceHostName,
                details: ["biometrics": biometricsEnabled ? "enabled" : "disabled"]
            )
        } catch {
            secretsError = error.localizedDescription
        }
    }

    /// Reveals the existing recovery code after a fresh biometric check.
    public func revealRecoveryCode() async {
        secretsError = nil
        guard hasDeviceAgeKey else {
            secretsError = "Generate the device age key first."
            return
        }
        if biometricsEnabled {
            let authorized = await biometrics.authorize(reason: "Show the device age recovery code")
            guard authorized else {
                secretsError = "Biometric authorization is required to show the recovery code."
                isRecoveryCodeRevealed = false
                return
            }
        }
        do {
            recoveryCode = try await secrets.recoveryCode()
            isRecoveryCodeRevealed = true
            recordAudit(
                .secretRevealed,
                hostName: deviceHostName,
                details: ["purpose": "device age recovery code"]
            )
        } catch {
            recoveryCode = nil
            isRecoveryCodeRevealed = false
            secretsError = error.localizedDescription
        }
    }

    /// Clears the recovery payload after the view closes or its timer expires.
    public func hideRecoveryCode() {
        isRecoveryCodeRevealed = false
        recoveryCode = nil
    }

    // MARK: Secret broker

    /// Issues a native capability only when the presented approval matches the
    /// request, the caller is trusted, and the build allows broker access.
    public func authorizeBrokerRequest(
        _ request: BrokerAuthorizationRequest,
        approval: BrokerApproval,
        at date: Date? = nil,
        untrustedBuild: Bool = false
    ) -> Result<BrokerCapability, BrokerAuthorizationError> {
        do {
            let capability = try brokerAuthorizer.authorize(
                request,
                approval: approval,
                at: date ?? clock.now,
                token: BrokerToken.generate(),
                untrustedBuild: untrustedBuild
            )
            return .success(capability)
        } catch let error as BrokerAuthorizationError {
            return .failure(error)
        } catch {
            return .failure(.brokerDisabled)
        }
    }

    /// Presents a request to the user, requiring biometric approval when enabled,
    /// and issues a capability for the approved operation.
    public func approveBrokerRequest(
        _ request: BrokerAuthorizationRequest,
        untrustedBuild: Bool = false
    ) async -> BrokerCapability? {
        brokerApprovalError = nil
        if biometricsEnabled {
            let host = request.hostName.trimmingCharacters(in: .whitespacesAndNewlines)
            let authorized = await biometrics.authorize(
                reason: "Approve \(request.action.displayName) for \(host)"
            )
            guard authorized else {
                brokerApprovalError =
                    "Biometric authorization is required to approve \(request.action.displayName)."
                return nil
            }
        }

        let approval = BrokerApproval(
            requestID: request.id,
            approved: true,
            action: request.action,
            hostName: request.hostName,
            reason: request.reason,
            approvedAt: clock.now
        )
        switch authorizeBrokerRequest(request, approval: approval, untrustedBuild: untrustedBuild) {
        case .success(let capability):
            return capability
        case .failure(let error):
            brokerApprovalError = error.errorDescription ?? "The broker request was not approved."
            return nil
        }
    }

    /// Consumes a capability for the exact request it was bound to.
    @discardableResult
    public func redeemBrokerCapability(
        _ token: String,
        for request: BrokerAuthorizationRequest,
        at date: Date? = nil
    ) -> BrokerRedemption {
        brokerAuthorizer.redeem(token, for: request, at: date ?? clock.now)
    }

    public func revokeBrokerCapability(_ token: String) {
        brokerAuthorizer.revoke(token)
    }

    // MARK: SOPS recipients

    public func refreshSopsRecipients() async {
        sopsRecipientError = nil
        do {
            sopsRecipientList = try await sopsRecipients.recipients()
        } catch {
            sopsRecipientError = error.localizedDescription
        }
    }

    public func addSopsRecipient(hostName: String, publicKey: String) async {
        sopsRecipientError = nil
        do {
            let recipient = try await sopsRecipients.addRecipient(
                hostName: hostName,
                publicKey: publicKey
            )
            recordAudit(
                .sopsRecipientChanged,
                hostName: recipient.hostName,
                details: ["operation": "add", "publicKey": recipient.publicKey]
            )
            sopsRecipientList = try await sopsRecipients.recipients()
        } catch {
            sopsRecipientError = error.localizedDescription
        }
    }

    public func rotateSopsRecipient(hostName: String, publicKey: String) async {
        sopsRecipientError = nil
        do {
            let recipient = try await sopsRecipients.rotateRecipient(
                hostName: hostName,
                publicKey: publicKey
            )
            recordAudit(
                .sopsRecipientChanged,
                hostName: recipient.hostName,
                details: ["operation": "rotate", "publicKey": recipient.publicKey]
            )
            sopsRecipientList = try await sopsRecipients.recipients()
        } catch {
            sopsRecipientError = error.localizedDescription
        }
    }

    public func removeSopsRecipient(hostName: String) async {
        sopsRecipientError = nil
        do {
            try await sopsRecipients.removeRecipient(hostName: hostName)
            let canonical = hostName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            recordAudit(
                .sopsRecipientChanged,
                hostName: canonical,
                details: ["operation": "remove"]
            )
            sopsRecipientList = try await sopsRecipients.recipients()
        } catch {
            sopsRecipientError = error.localizedDescription
        }
    }

    public func retryBootstrap() async {
        guard case .failed = bootstrapState else { return }
        await startBootstrap()
    }

    private func receive(_ progress: BootstrapProgress) async {
        guard bootstrapState.isRunning else { return }
        bootstrapState = .running(progress)
        guard isBootstrapLiveActivityActive else { return }
        await liveActivities.update(BootstrapActivityState(progress: progress))
    }

    private func beginBootstrapLiveActivity(state: BootstrapActivityState) async {
        do {
            try await liveActivities.start(startedAt: clock.now, state: state)
            isBootstrapLiveActivityActive = true
        } catch {
            isBootstrapLiveActivityActive = false
            bootstrapLiveActivityError = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
        }
    }

    private func finishBootstrapLiveActivity(
        state: BootstrapActivityState,
        keepVisibleFor seconds: TimeInterval
    ) async {
        guard isBootstrapLiveActivityActive else { return }
        isBootstrapLiveActivityActive = false
        await liveActivities.end(state, keepVisibleFor: seconds)
    }

    // MARK: Wizard: finish

    public func enterDesktop() async {
        guard wizardState == .ready else { return }
        launchPhase = .desktop
        await refreshHosts()
        await refreshRuntimeStatus()
        await refreshBackgroundKeepAlive()
    }

    // MARK: Runtime

    public func refreshRuntimeStatus() async {
        runtimeState = await runtime.status()
        publishWidgetSnapshot()
        clearMediaIfRuntimeStopped()
        await configureGuestAudioForRuntime()
        refreshGuestAudio()
        await syncGuestAudioPump()
    }

    private func handleRuntimeStateChange() async {
        await refreshRuntimeStatus()
        await refreshBackgroundKeepAlive()
    }

    /// Reapplies persisted settings after the runtime settings panel saves or
    /// resets them.
    public func runtimeSettingsDidChange() async {
        await refreshBackgroundKeepAlive()
        await configureGuestAudioForRuntime(force: true)
        refreshGuestAudio()
        await syncGuestAudioPump()
    }

    public func startRuntime() async {
        do {
            try await runtime.start()
        } catch {
            runtimeState = .failed(error.localizedDescription)
            publishWidgetSnapshot()
            clearMediaIfRuntimeStopped()
            await syncGuestAudioWithRuntimeState()
            await stopBackgroundKeepAlive(success: false)
            await refreshBackgroundKeepAlive()
            return
        }
        await refreshRuntimeStatus()
        await refreshBackgroundKeepAlive()
    }

    public func stopRuntime() async {
        do {
            try await runtime.stop()
        } catch {
            runtimeState = .failed(error.localizedDescription)
            publishWidgetSnapshot()
            clearMediaIfRuntimeStopped()
            await syncGuestAudioWithRuntimeState()
            await stopBackgroundKeepAlive(success: false)
            await refreshBackgroundKeepAlive()
            return
        }
        await refreshRuntimeStatus()
        await refreshBackgroundKeepAlive()
    }

    /// Resets the guest and returns the window IDs whose scenes should close.
    @discardableResult
    public func resetRuntime() async -> [GuestWindowID] {
        do {
            try await runtime.reset()
            runtimeState = .stopped
        } catch {
            runtimeState = .failed(error.localizedDescription)
            publishWidgetSnapshot()
            clearMediaIfRuntimeStopped()
            await syncGuestAudioWithRuntimeState()
            await stopBackgroundKeepAlive(success: false)
            await refreshBackgroundKeepAlive()
            return []
        }
        await refreshRuntimeStatus()
        await refreshBackgroundKeepAlive()

        var stopped: [GuestWindowID] = []
        for workspaceIndex in workspaces.indices {
            for windowIndex in workspaces[workspaceIndex].windows.indices {
                workspaces[workspaceIndex].windows[windowIndex].isRunning = false
                workspaces[workspaceIndex].windows[windowIndex].isActive = false
                stopped.append(workspaces[workspaceIndex].windows[windowIndex].id)
            }
        }
        return stopped
    }

    // MARK: Hosts

    public func refreshHosts() async {
        hostsState = .loading
        do {
            let loaded = try await inventory.loadHosts()
            hosts = loaded
            hostsState = .loaded
            if activeHostID == nil {
                activeHostID = loaded.first?.id
            }
        } catch {
            hostsState = .failed(error.localizedDescription)
        }
        publishWidgetSnapshot()
    }

    /// Creates a host from a reviewed seed, validating the host name and
    /// filling inventory-derived defaults without rewriting existing entries.
    public func createHost(
        defaults: HostCreationDefaults,
        hostName: String,
        kind: HostKind
    ) async -> Bool {
        hostCreationError = nil
        do {
            let seed = try HostCreationSeeder.seed(
                defaults: defaults,
                hostName: hostName,
                kind: kind,
                existingHostNames: hosts.map(\.name)
            )
            let created = try await hostCreation.createHost(seed)
            if let index = hosts.firstIndex(where: { $0.id == created.id }) {
                hosts[index] = created
            } else {
                hosts.append(created)
            }
            activeHostID = created.id
            hostsState = .loaded
            publishWidgetSnapshot()
            return true
        } catch {
            hostCreationError = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    /// Loads the legacy shared-secret migration the backend found in the
    /// active repository, if one still needs review.
    public func refreshSecretMigrationRequest() async {
        secretMigrationDiscoveryError = nil
        do {
            pendingSecretMigrationRequest = try await secretMigration.pendingMigrationRequest()
        } catch {
            pendingSecretMigrationRequest = nil
            secretMigrationDiscoveryError = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
        }
    }

    /// Runs the legacy shared-secret migration and keeps the backend's
    /// per-host write and verification receipt for review.
    @discardableResult
    public func migrateLegacySecrets(_ request: SecretMigrationRequest) async -> Bool {
        secretMigrationError = nil
        secretMigrationReceipt = nil
        do {
            let receipt = try await secretMigration.migrate(request)
            pendingSecretMigrationRequest = nil
            secretMigrationReceipt = receipt
            recordAudit(
                .secretsMigrated,
                details: [
                    "hosts": receipt.verifiedHosts.sorted().joined(separator: ","),
                    "files": "\(receipt.writtenFiles.count)",
                ]
            )
            return true
        } catch {
            let message = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            secretMigrationError = message
            recordAudit(.secretsMigrationFailed, details: ["reason": message])
            return false
        }
    }

    /// Collects guest home files, records config and settings metadata, and
    /// stores a versioned backup in iCloud or local storage.
    @discardableResult
    public func createGuestHomeBackup() async -> Bool {
        guard !isBackingUp else { return false }
        isBackingUp = true
        backupError = nil
        defer { isBackingUp = false }
        do {
            let guestHomeRoot = try await fileBrowser.rootPath(for: .guestHome)
            let entries = try await BackupHarvester.collectGuestHomeFiles(
                using: fileBrowser,
                guestHomeRoot: guestHomeRoot
            )
            let settings = try await runtimeSettings.loadSettings()
            let manifest = try BackupPlanner.plan(
                entries: entries,
                guestHomeRoot: guestHomeRoot,
                configRepositoryLocation: activeRepository?.location,
                runtimeSettings: settings,
                createdAt: clock.now
            )
            let statuses = await capabilities.probe()
            let iCloudStatus = statuses[.iCloudBackup]
                ?? .unavailable(reason: "iCloud backup capability was not reported.")
            let receipt = try await backups.store(
                manifest,
                iCloudStatus: iCloudStatus
            )
            backupReceipts.append(receipt)
            latestBackupReceipt = receipt
            return true
        } catch {
            backupError = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    /// Applies a planned recipient enrollment, rotation, or revocation and
    /// keeps the backend's receipt for the rewritten repository files.
    @discardableResult
    public func applySecretLifecycle(_ plan: SecretLifecyclePlan) async -> Bool {
        secretLifecycleError = nil
        do {
            let receipt = try await secretLifecycle.apply(plan)
            secretLifecyclePlan = plan
            secretLifecycleReceipt = receipt
            sopsRecipientList = receipt.plan.roster.recipients
            sopsRecipientError = nil
            let change = receipt.plan.change
            let hostName: String
            let operation: String
            switch change {
            case .enrolled(let host, _):
                hostName = host
                operation = "enrolled"
            case .rotated(let host, _, _):
                hostName = host
                operation = "rotated"
            case .revoked(let host, _):
                hostName = host
                operation = "revoked"
            }
            recordAudit(
                .secretLifecycleApplied,
                hostName: hostName,
                details: [
                    "operation": operation,
                    "files": "\(receipt.rewrittenFiles.count)",
                ]
            )
            return true
        } catch {
            let message = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            secretLifecycleError = message
            secretLifecyclePlan = nil
            secretLifecycleReceipt = nil
            recordAudit(.secretLifecycleFailed, details: ["reason": message])
            return false
        }
    }

    // MARK: Widgets

    public private(set) var widgetSnapshotError: String?

    /// Builds a status snapshot from the current app state, persists it for the
    /// widget extension, and asks WidgetKit to reload its timelines.
    ///
    /// A failed save is recorded in `widgetSnapshotError`; the reloader still
    /// runs so the widget re-reads whatever snapshot is currently stored.
    public func publishWidgetSnapshot() {
        let widgetRuntimeName: String
        if case .failed = runtimeState {
            widgetRuntimeName = "Failed"
        } else {
            widgetRuntimeName = runtimeState.displayName
        }
        let snapshot = WidgetSnapshot(
            generatedAt: clock.now,
            hostCount: hosts.count,
            onlineHostCount: hosts.filter { $0.status == .online }.count,
            runtimeStateName: widgetRuntimeName,
            activeRepositoryName: activeRepository?.displayName,
            activeWorkspaceName: activeWorkspace?.name
        )
        do {
            try widgetSnapshots.save(snapshot)
            widgetSnapshotError = nil
        } catch {
            widgetSnapshotError = error.localizedDescription
        }
        widgetTimelineReloader.reload()
    }

    // MARK: Media session

    public private(set) var nowPlaying: NowPlayingMetadata?
    public private(set) var lastMediaRemoteCommand: MediaRemoteCommand?
    public private(set) var mediaCommandHistory: [MediaRemoteCommand] = []
    public private(set) var mediaSessionError: String?

    /// Reloads Now Playing metadata from the media session service.
    public func refreshMediaSession() {
        nowPlaying = mediaSession.currentNowPlaying().map(MediaSessionPolicy.normalize)
        if runtimeState.isRunning {
            mediaSessionError = nil
        } else {
            clearMediaIfRuntimeStopped()
        }
    }

    /// Publishes normalized metadata to the host Now Playing surface.
    ///
    /// A failed publish keeps the previous metadata and records the error.
    @discardableResult
    public func setNowPlaying(_ metadata: NowPlayingMetadata?) -> Bool {
        guard let metadata else { return clearNowPlaying() }
        let normalized = MediaSessionPolicy.normalize(metadata)
        do {
            try mediaSession.update(normalized)
            nowPlaying = normalized
            mediaSessionError = nil
            return true
        } catch {
            mediaSessionError = mediaErrorMessage(error)
            return false
        }
    }

    /// Clears the host Now Playing surface.
    ///
    /// The local model drops stale metadata even when the service fails to
    /// clear, so a stopped runtime never keeps showing old media.
    @discardableResult
    public func clearNowPlaying() -> Bool {
        do {
            try mediaSession.update(nil)
            nowPlaying = nil
            mediaSessionError = nil
            return true
        } catch {
            nowPlaying = nil
            mediaSessionError = mediaErrorMessage(error)
            return false
        }
    }

    /// Applies a remote command to the current metadata and records it.
    public func receiveMediaRemoteCommand(_ command: MediaRemoteCommand) {
        lastMediaRemoteCommand = command
        mediaCommandHistory.append(command)
        if mediaCommandHistory.count > MediaSessionPolicy.maxCommandHistoryEntries {
            mediaCommandHistory.removeFirst(
                mediaCommandHistory.count - MediaSessionPolicy.maxCommandHistoryEntries
            )
        }
        guard let current = nowPlaying else { return }

        var updated = current
        switch command {
        case .play:
            updated.playbackState = .playing
        case .pause:
            updated.playbackState = .paused
        case .togglePlayPause:
            updated.playbackState = updated.playbackState == .playing ? .paused : .playing
        case .nextTrack, .previousTrack:
            return
        case .seek(let position):
            if position.isFinite, position >= 0 {
                if let duration = updated.duration, duration.isFinite, duration > 0 {
                    updated.elapsedTime = min(position, duration)
                } else {
                    updated.elapsedTime = position
                }
            } else {
                updated.elapsedTime = 0
            }
        }

        let normalized = MediaSessionPolicy.normalize(updated)
        do {
            try mediaSession.update(normalized)
            nowPlaying = normalized
            mediaSessionError = nil
        } catch {
            mediaSessionError = mediaErrorMessage(error)
        }
    }

    private func mediaErrorMessage(_ error: any Error) -> String {
        (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
    }

    private func clearMediaIfRuntimeStopped() {
        guard !runtimeState.isRunning else { return }
        guard nowPlaying != nil || mediaSession.currentNowPlaying() != nil else { return }
        _ = clearNowPlaying()
    }

    // MARK: Guest audio

    /// Whether the guest audio pump is currently draining the session transport.
    public var isGuestAudioPumpRunning: Bool {
        guestAudioPump?.isRunning ?? false
    }

    /// The most recent error reported by the guest audio pump.
    public var lastGuestAudioPumpError: String? {
        guestAudioPump?.lastError
    }

    /// Reloads the published guest audio state from the audio service.
    public func refreshGuestAudio() {
        guestAudioState = guestAudio.state
    }

    /// Applies the saved runtime settings to the guest audio service.
    ///
    /// Playback and capture follow the persisted settings while the runtime
    /// is running. When the runtime stops, any enabled audio is disabled.
    /// Calls are serialized on the main actor; a call that arrives while an
    /// earlier apply is suspended marks the current pass stale and waits for
    /// the fresh pass instead of racing stale enable calls.
    private func configureGuestAudioForRuntime(force: Bool = false) async {
        if isConfiguringGuestAudio {
            needsGuestAudioConfiguration = true
            pendingGuestAudioForce = pendingGuestAudioForce || force
            while isConfiguringGuestAudio {
                try? await Task.sleep(for: .milliseconds(1))
            }
            return
        }

        isConfiguringGuestAudio = true
        defer { isConfiguringGuestAudio = false }

        var applyForce = force
        repeat {
            let forceNow = applyForce || pendingGuestAudioForce
            applyForce = false
            pendingGuestAudioForce = false
            needsGuestAudioConfiguration = false
            await applyGuestAudioForCurrentRuntime(force: forceNow)
        } while needsGuestAudioConfiguration
    }

    private func applyGuestAudioForCurrentRuntime(force: Bool) async {
        guard runtimeState.isRunning else {
            if appliedGuestAudioCapture == true {
                appliedGuestAudioCapture = false
                try? await guestAudio.setCaptureEnabled(false)
            }
            if appliedGuestAudioPlayback == true {
                appliedGuestAudioPlayback = false
                await guestAudio.setPlaybackEnabled(false)
            }
            appliedGuestAudioPlayback = nil
            appliedGuestAudioCapture = nil
            guestAudioState = guestAudio.state
            return
        }

        let settings = (try? await runtimeSettings.loadSettings()) ?? RuntimeSettings.defaults
        guard runtimeState.isRunning else {
            needsGuestAudioConfiguration = true
            return
        }

        let playbackDesired = settings.audioPlaybackEnabled
        let captureDesired = settings.audioCaptureEnabled

        if force || appliedGuestAudioPlayback != playbackDesired {
            appliedGuestAudioPlayback = playbackDesired
            await guestAudio.setPlaybackEnabled(playbackDesired)
            if !runtimeState.isRunning {
                needsGuestAudioConfiguration = true
                guestAudioState = guestAudio.state
                return
            }
        }

        if force || (appliedGuestAudioCapture ?? false) != captureDesired {
            appliedGuestAudioCapture = captureDesired
            if captureDesired {
                do {
                    try await guestAudio.setCaptureEnabled(true)
                } catch {
                    // The audio service records the failure in its state. Keep
                    // the desired value applied so routine refreshes do not
                    // retry and prompt for permission again; forcing a settings
                    // change retries.
                }
            } else {
                try? await guestAudio.setCaptureEnabled(false)
            }
            if !runtimeState.isRunning {
                needsGuestAudioConfiguration = true
                guestAudioState = guestAudio.state
                return
            }
        }
        guestAudioState = guestAudio.state
    }

    private func syncGuestAudioWithRuntimeState() async {
        await configureGuestAudioForRuntime()
        refreshGuestAudio()
        await syncGuestAudioPump()
    }

    /// Starts or stops the pump to match the runtime and transport availability.
    func syncGuestAudioPump() async {
        while true {
            if runtimeState.isRunning, let guestAudioTransport {
                if guestAudioPump == nil {
                    let pump = GuestAudioPump(
                        service: guestAudio,
                        transport: guestAudioTransport
                    )
                    guestAudioPump = pump
                    pump.start()
                }
                return
            }
            guard let pump = guestAudioPump else { return }
            guestAudioPump = nil
            await pump.stop()
        }
    }

    /// Toggles guest playback and republishes the service state.
    public func setGuestAudioPlayback(_ enabled: Bool) async {
        await guestAudio.setPlaybackEnabled(enabled)
        guestAudioState = guestAudio.state
    }

    /// Toggles guest capture and records failures in the published state.
    public func setGuestAudioCapture(_ enabled: Bool) async {
        do {
            try await guestAudio.setCaptureEnabled(enabled)
            guestAudioState = guestAudio.state
        } catch {
            var updated = guestAudio.state
            updated.errorMessage = mediaErrorMessage(error)
            guestAudioState = updated
        }
    }

    /// Forwards captured interleaved samples from the service.
    public func setGuestAudioCaptureHandler(
        _ handler: (
            @MainActor @Sendable (_ samples: [Float], _ sampleRate: Double, _ channels: Int) -> Void
        )?
    ) {
        guestAudio.setCaptureHandler(handler)
    }

    // MARK: Clock

    public func refreshClock() {
        currentTime = clock.now
    }

    // MARK: Background keepalive

    /// Starts or stops host continued processing to match the current
    /// foreground phase, runtime state, settings, and capability.
    public func refreshBackgroundKeepAlive() async {
        guard runtimeState.isRunning else {
            await stopBackgroundKeepAlive(success: true)
            return
        }
        guard appliedPhase != .background else { return }

        let settings: RuntimeSettings
        do {
            settings = try await runtimeSettings.loadSettings()
        } catch {
            await stopBackgroundKeepAlive(success: true)
            backgroundKeepAlivePhase = .failed(mediaErrorMessage(error))
            return
        }
        let statuses = await capabilities.probe()
        let capability = statuses[.backgroundKeepAlive] ?? .unavailable(
            reason: "Background keep alive capability was not reported."
        )
        guard BackgroundKeepAlivePolicy.shouldStartContinuedProcessing(
            settings: settings,
            capability: capability,
            runtimeState: runtimeState
        ) else {
            await stopBackgroundKeepAlive(success: true)
            return
        }
        guard backgroundKeepAlivePhase != .active, !isStartingBackgroundKeepAlive else { return }
        isStartingBackgroundKeepAlive = true
        let generation = backgroundKeepAliveGeneration
        defer { isStartingBackgroundKeepAlive = false }
        do {
            try await backgroundKeepAlive.start(
                title: BackgroundKeepAlivePolicy.continuedProcessingTitle,
                subtitle: BackgroundKeepAlivePolicy.continuedProcessingSubtitle
            )
            if generation == backgroundKeepAliveGeneration,
               runtimeState.isRunning,
               appliedPhase != .background {
                backgroundKeepAlivePhase = .active
            } else {
                await backgroundKeepAlive.stop(success: true)
                backgroundKeepAlivePhase = .inactive
            }
        } catch {
            backgroundKeepAlivePhase = .failed(mediaErrorMessage(error))
        }
    }

    private func stopBackgroundKeepAlive(success: Bool) async {
        backgroundKeepAliveGeneration &+= 1
        guard backgroundKeepAlivePhase == .active else { return }
        backgroundKeepAlivePhase = .inactive
        await backgroundKeepAlive.stop(success: success)
    }

    private func handleBackgroundKeepAliveEvent(_ event: BackgroundKeepAliveEvent) async {
        switch event {
        case .expired:
            guard backgroundKeepAlivePhase == .active else { return }
            backgroundKeepAlivePhase = .expired
            if appliedPhase == .background {
                await checkpointForBackground()
            } else {
                await refreshBackgroundKeepAlive()
            }
        }
    }

    private func checkpointForBackground() async {
        guard appliedPhase == .background,
              !fileLocksReleased,
              !isCheckpointingForBackground else { return }
        isCheckpointingForBackground = true
        await runtime.prepareForBackground()
        isCheckpointingForBackground = false
        lastCheckpointAt = clock.now
        fileLocksReleased = true
        if appliedPhase != .background {
            await runtime.resumeAfterBackground()
            fileLocksReleased = false
            await refreshBackgroundKeepAlive()
        }
    }

    // MARK: Scene lifecycle

    /// Records one scene's phase and applies the aggregate when it changes.
    ///
    /// The runtime checkpoints and guest file locks are released only when
    /// every connected scene is in the background. Repeated background
    /// notifications from several scenes apply the transition once.
    public func updateScenePhase(_ phase: AppLifecyclePhase, for sceneID: String) async {
        scenePhases[sceneID] = phase
        await reconcileScenePhase()
    }

    public func sceneDidDisconnect(_ sceneID: String) async {
        scenePhases[sceneID] = nil
        await reconcileScenePhase()
    }

    private func reconcileScenePhase() async {
        let phases = scenePhases.values
        let aggregate: AppLifecyclePhase
        if phases.contains(.active) {
            aggregate = .active
        } else if phases.contains(.inactive) {
            aggregate = .inactive
        } else {
            aggregate = .background
        }

        guard aggregate != appliedPhase else { return }
        appliedPhase = aggregate

        switch aggregate {
        case .active:
            if fileLocksReleased {
                await runtime.resumeAfterBackground()
                fileLocksReleased = false
            }
            await refreshBackgroundKeepAlive()
        case .inactive:
            break
        case .background:
            guard backgroundKeepAlivePhase != .active else { return }
            await checkpointForBackground()
        }
    }

    // MARK: Workspaces

    @discardableResult
    public func launchWindow(appID: String, title: String) -> GuestWindowID? {
        guard let index = workspaces.firstIndex(where: { $0.id == activeWorkspaceID }) else {
            return nil
        }
        let window = GuestWindow(appID: appID, title: title)
        workspaces[index].windows.append(window)
        return window.id
    }

    @discardableResult
    public func closeWindow(_ id: GuestWindowID) -> Bool {
        for workspaceIndex in workspaces.indices {
            if let windowIndex = workspaces[workspaceIndex].windows.firstIndex(where: { $0.id == id }) {
                workspaces[workspaceIndex].windows.remove(at: windowIndex)
                return true
            }
        }
        return false
    }

    /// Activates a workspace and reports which scenes to open and dismiss.
    ///
    /// The previous workspace's windows are marked inactive before dismissal is
    /// requested. iPadOS may keep a dismissed scene visible in Stage Manager,
    /// so inactive content is a state, not a promise of OS-level hiding.
    @discardableResult
    public func switchWorkspace(to id: WorkspaceID) -> SceneActivation {
        guard id != activeWorkspaceID,
              let targetIndex = workspaces.firstIndex(where: { $0.id == id }),
              let currentIndex = workspaces.firstIndex(where: { $0.id == activeWorkspaceID })
        else {
            return .none
        }

        var activation = SceneActivation()
        for windowIndex in workspaces[currentIndex].windows.indices {
            workspaces[currentIndex].windows[windowIndex].isActive = false
            let windowID = workspaces[currentIndex].windows[windowIndex].id
            activation.deactivate.append(windowID)
            activation.dismiss.append(windowID)
        }
        for windowIndex in workspaces[targetIndex].windows.indices {
            workspaces[targetIndex].windows[windowIndex].isActive = true
            activation.open.append(workspaces[targetIndex].windows[windowIndex].id)
        }
        activeWorkspaceID = id
        publishWidgetSnapshot()
        return activation
    }

    @discardableResult
    public func createWorkspace(named name: String) -> WorkspaceID {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let workspace = Workspace(
            name: trimmed.isEmpty ? "Workspace \(workspaces.count + 1)" : trimmed
        )
        workspaces.append(workspace)
        return workspace.id
    }

    public func renameWorkspace(_ id: WorkspaceID, to name: String) {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let index = workspaces.firstIndex(where: { $0.id == id })
        else {
            return
        }
        workspaces[index].name = trimmed
        if id == activeWorkspaceID {
            publishWidgetSnapshot()
        }
    }

    /// Deletes a workspace unless it is the last one.
    ///
    /// Deleting the active workspace activates the first remaining workspace
    /// and returns the scene activation for that change.
    @discardableResult
    public func deleteWorkspace(_ id: WorkspaceID) -> SceneActivation? {
        guard workspaces.count > 1,
              let index = workspaces.firstIndex(where: { $0.id == id })
        else {
            return nil
        }

        let removed = workspaces.remove(at: index)
        var activation = SceneActivation()
        for window in removed.windows {
            activation.dismiss.append(window.id)
            activation.deactivate.append(window.id)
        }

        if id == activeWorkspaceID {
            activeWorkspaceID = workspaces[0].id
            for windowIndex in workspaces[0].windows.indices {
                workspaces[0].windows[windowIndex].isActive = true
                activation.open.append(workspaces[0].windows[windowIndex].id)
            }
            publishWidgetSnapshot()
        }
        return activation
    }

    /// Moves a window between workspaces and reports scene changes.
    @discardableResult
    public func moveWindow(_ windowID: GuestWindowID, to workspaceID: WorkspaceID) -> SceneActivation {
        guard let sourceIndex = workspaces.firstIndex(where: { workspace in
            workspace.windows.contains { $0.id == windowID }
        }),
        let windowIndex = workspaces[sourceIndex].windows.firstIndex(where: { $0.id == windowID }),
        let initialTargetIndex = workspaces.firstIndex(where: { $0.id == workspaceID }),
        initialTargetIndex != sourceIndex
        else {
            return .none
        }

        let sourceIsActive = sourceIndex == activeWorkspaceIndex
        let targetIsActive = initialTargetIndex == activeWorkspaceIndex

        var window = workspaces[sourceIndex].windows.remove(at: windowIndex)
        guard let targetIndex = workspaces.firstIndex(where: { $0.id == workspaceID }) else {
            return .none
        }

        var activation = SceneActivation()
        if sourceIsActive {
            window.isActive = false
            activation.dismiss.append(window.id)
            activation.deactivate.append(window.id)
        }
        if targetIsActive {
            window.isActive = true
            activation.open.append(window.id)
        } else {
            window.isActive = false
        }
        workspaces[targetIndex].windows.append(window)
        return activation
    }

    /// Reconciles a restored scene value with the workspace model.
    ///
    /// `WindowGroup(for:)` restores the scene's `GuestWindowID` after relaunch.
    /// The model is rebuilt from services, so an unknown ID is adopted into the
    /// active workspace as a placeholder until the runtime reattaches a surface.
    @discardableResult
    public func adoptRestoredWindow(_ id: GuestWindowID) -> Bool {
        if window(id) != nil { return true }
        guard let index = workspaces.firstIndex(where: { $0.id == activeWorkspaceID }) else {
            return false
        }
        workspaces[index].windows.append(
            GuestWindow(id: id, appID: "restored", title: "Restored Window")
        )
        return true
    }

    // MARK: Apps

    public func togglePin(_ appID: String) {
        guard let index = apps.firstIndex(where: { $0.id == appID }) else { return }
        apps[index].isPinned.toggle()
    }

    private var activeWorkspaceIndex: Int? {
        workspaces.firstIndex { $0.id == activeWorkspaceID }
    }
}
