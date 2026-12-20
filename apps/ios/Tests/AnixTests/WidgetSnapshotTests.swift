#if DEBUG
import Foundation
import Testing
@testable import AnixShell

private final class RecordingWidgetSnapshotStore: WidgetSnapshotStoring, @unchecked Sendable {
    private let lock = NSLock()
    private var stored: WidgetSnapshot?
    private var history: [WidgetSnapshot] = []
    private var failure: (any Error)?

    init(failure: (any Error)? = nil) {
        self.failure = failure
    }

    var lastSnapshot: WidgetSnapshot? {
        lock.lock()
        defer { lock.unlock() }
        return history.last
    }

    func clearFailure() {
        lock.lock()
        defer { lock.unlock() }
        failure = nil
    }

    func save(_ snapshot: WidgetSnapshot) throws {
        lock.lock()
        defer { lock.unlock() }
        if let failure {
            throw failure
        }
        stored = snapshot
        history.append(snapshot)
    }

    func load() -> WidgetSnapshot? {
        lock.lock()
        defer { lock.unlock() }
        return stored
    }
}

@MainActor
private final class RecordingWidgetTimelineReloader: WidgetTimelineReloading {
    private(set) var reloadCount = 0

    func reload() {
        reloadCount += 1
    }
}

@MainActor
@Suite("Widget snapshot")
struct WidgetSnapshotTests {
    private func uniqueSuiteName() -> String {
        "group.moe.winona.anix.tests.\(UUID().uuidString)"
    }

    private func makeModel(
        runtime: FixtureRuntimeController = FixtureRuntimeController(),
        configRepository: FixtureConfigRepositoryStore = FixtureConfigRepositoryStore(),
        inventory: FixtureHostInventory = FixtureHostInventory(),
        clock: FixtureClock = FixtureClock(),
        launchAtDesktop: Bool = true,
        widgetSnapshots: any WidgetSnapshotStoring = UnavailableWidgetSnapshotStore(),
        widgetTimelineReloader: any WidgetTimelineReloading = UnavailableWidgetTimelineReloader()
    ) -> AppModel {
        AppModel(
            runtime: runtime,
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: configRepository,
            inventory: inventory,
            clock: clock,
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: launchAtDesktop,
            widgetSnapshots: widgetSnapshots,
            widgetTimelineReloader: widgetTimelineReloader
        )
    }

    @Test func widgetIdentityConstantsAreStable() {
        #expect(WidgetSnapshot.widgetKind == "moe.winona.anix.status")
        #expect(WidgetSnapshot.appGroupIdentifier == "group.moe.winona.anix")
    }

    @Test func storeRoundTripsThroughCustomSuite() throws {
        let suiteName = uniqueSuiteName()
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let store = WidgetSnapshotStore(suiteName: suiteName)
        let snapshot = WidgetSnapshot(
            generatedAt: Date(timeIntervalSince1970: 1_767_000_000),
            hostCount: 3,
            onlineHostCount: 2,
            runtimeStateName: "Running",
            activeRepositoryName: "Fixture Config",
            activeWorkspaceName: "Main"
        )

        try store.save(snapshot)
        let loaded = WidgetSnapshotStore(suiteName: suiteName).load()

        #expect(loaded == snapshot)
    }

    @Test func storeReturnsNilWhenNothingIsStored() throws {
        let suiteName = uniqueSuiteName()
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        #expect(WidgetSnapshotStore(suiteName: suiteName).load() == nil)
    }

    @Test func storeReturnsNilForMalformedData() throws {
        let suiteName = uniqueSuiteName()
        let defaults = try #require(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let store = WidgetSnapshotStore(suiteName: suiteName)

        defaults.set(Data("not a snapshot".utf8), forKey: WidgetSnapshotStore.storageKey)
        #expect(store.load() == nil)

        defaults.set(Data("{}".utf8), forKey: WidgetSnapshotStore.storageKey)
        #expect(store.load() == nil)
    }

    @Test func emptySnapshotReportsEmptyOnlyWhenEverySummaryFieldIsAbsent() {
        #expect(WidgetSnapshot.empty.isEmpty)
        #expect(WidgetSnapshot.empty.hostCount == 0)
        #expect(WidgetSnapshot.empty.onlineHostCount == 0)
        #expect(WidgetSnapshot.empty.runtimeStateName.isEmpty)
        #expect(WidgetSnapshot.empty.activeRepositoryName == nil)
        #expect(WidgetSnapshot.empty.activeWorkspaceName == nil)

        let withRuntime = WidgetSnapshot(
            generatedAt: Date(timeIntervalSince1970: 0),
            hostCount: 0,
            onlineHostCount: 0,
            runtimeStateName: "Running",
            activeRepositoryName: nil,
            activeWorkspaceName: nil
        )
        #expect(!withRuntime.isEmpty)

        let withHosts = WidgetSnapshot(
            generatedAt: Date(timeIntervalSince1970: 0),
            hostCount: 1,
            onlineHostCount: 0,
            runtimeStateName: "",
            activeRepositoryName: nil,
            activeWorkspaceName: nil
        )
        #expect(!withHosts.isEmpty)

        let withWorkspace = WidgetSnapshot(
            generatedAt: Date(timeIntervalSince1970: 0),
            hostCount: 0,
            onlineHostCount: 0,
            runtimeStateName: "",
            activeRepositoryName: nil,
            activeWorkspaceName: "Main"
        )
        #expect(!withWorkspace.isEmpty)
    }

    @Test func publishStoresCurrentHostRuntimeRepositoryAndWorkspaceSummary() async {
        let date = Date(timeIntervalSince1970: 1_767_000_000)
        let repository = ConfigRepositorySummary(
            id: "fixture-config",
            displayName: "Fixture Config",
            location: "fixture://config"
        )
        let hosts = [
            HostSummary(name: "aphone", kind: .ios, status: .online),
            HostSummary(name: "awsl", kind: .nixosWSL, status: .online),
            HostSummary(name: "amac", kind: .darwin, status: .offline),
            HostSummary(name: "unknown", kind: .nixos, status: .unknown),
        ]
        let store = RecordingWidgetSnapshotStore()
        let reloader = RecordingWidgetTimelineReloader()
        let model = makeModel(
            runtime: FixtureRuntimeController(state: .running),
            configRepository: FixtureConfigRepositoryStore(active: repository),
            inventory: FixtureHostInventory(hosts: hosts),
            clock: FixtureClock(now: date),
            widgetSnapshots: store,
            widgetTimelineReloader: reloader
        )

        await model.handleAppear()

        let expected = WidgetSnapshot(
            generatedAt: date,
            hostCount: 4,
            onlineHostCount: 2,
            runtimeStateName: "Running",
            activeRepositoryName: "Fixture Config",
            activeWorkspaceName: "Main"
        )
        #expect(store.lastSnapshot == expected)
        #expect(model.widgetSnapshotError == nil)
        #expect(reloader.reloadCount > 0)
    }

    @Test func switchingWorkspacePublishesTheNewActiveWorkspace() async {
        let store = RecordingWidgetSnapshotStore()
        let reloader = RecordingWidgetTimelineReloader()
        let model = makeModel(
            inventory: FixtureHostInventory(hosts: [
                HostSummary(name: "aphone", kind: .ios, status: .online),
            ]),
            widgetSnapshots: store,
            widgetTimelineReloader: reloader
        )
        await model.handleAppear()
        let workspaceID = model.createWorkspace(named: "Work")
        let reloadsBeforeSwitch = reloader.reloadCount

        _ = model.switchWorkspace(to: workspaceID)

        #expect(store.lastSnapshot?.activeWorkspaceName == "Work")
        #expect(reloader.reloadCount == reloadsBeforeSwitch + 1)
    }

    @Test func switchingRepositoryPublishesTheActiveRepositoryName() async {
        let initial = ConfigRepositorySummary(
            id: "initial",
            displayName: "Initial",
            location: "fixture://config/initial"
        )
        let store = RecordingWidgetSnapshotStore()
        let reloader = RecordingWidgetTimelineReloader()
        let model = makeModel(
            configRepository: FixtureConfigRepositoryStore(active: initial),
            widgetSnapshots: store,
            widgetTimelineReloader: reloader
        )
        await model.handleAppear()

        await model.createAdditionalConfigRepository(displayName: "Second")
        #expect(store.lastSnapshot?.activeRepositoryName == "Second")

        await model.selectConfigRepository(initial)
        #expect(store.lastSnapshot?.activeRepositoryName == "Initial")
    }

    @Test func runtimeTransitionsPublishTheNewRuntimeState() async {
        let store = RecordingWidgetSnapshotStore()
        let reloader = RecordingWidgetTimelineReloader()
        let model = makeModel(
            runtime: FixtureRuntimeController(state: .stopped),
            widgetSnapshots: store,
            widgetTimelineReloader: reloader
        )
        await model.handleAppear()
        #expect(store.lastSnapshot?.runtimeStateName == "Stopped")

        await model.startRuntime()
        #expect(store.lastSnapshot?.runtimeStateName == "Running")

        await model.stopRuntime()
        #expect(store.lastSnapshot?.runtimeStateName == "Stopped")
    }

    @Test func failedRuntimePublishesCoarseStatusWithoutErrorMessage() async {
        let store = RecordingWidgetSnapshotStore()
        let model = makeModel(
            runtime: FixtureRuntimeController(
                state: .failed("Mount failed at /private/var/mobile/secret")
            ),
            widgetSnapshots: store,
            widgetTimelineReloader: RecordingWidgetTimelineReloader()
        )

        await model.refreshRuntimeStatus()
        model.publishWidgetSnapshot()

        #expect(store.lastSnapshot?.runtimeStateName == "Failed")
    }

    @Test func saveFailureRecordsAnErrorAndStillReloads() {
        let store = RecordingWidgetSnapshotStore(
            failure: AnixServiceError("The widget snapshot could not be saved.")
        )
        let reloader = RecordingWidgetTimelineReloader()
        let model = makeModel(
            widgetSnapshots: store,
            widgetTimelineReloader: reloader
        )

        model.publishWidgetSnapshot()

        #expect(model.widgetSnapshotError == "The widget snapshot could not be saved.")
        #expect(store.lastSnapshot == nil)
        #expect(reloader.reloadCount == 1)

        store.clearFailure()
        model.publishWidgetSnapshot()

        #expect(model.widgetSnapshotError == nil)
        #expect(store.lastSnapshot?.hostCount == 0)
        #expect(store.lastSnapshot?.runtimeStateName == "Unavailable")
        #expect(store.lastSnapshot?.activeWorkspaceName == "Main")
        #expect(reloader.reloadCount == 2)
    }
}
#endif
