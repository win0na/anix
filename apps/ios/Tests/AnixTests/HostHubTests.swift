#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Host hub")
struct HostHubTests {
    private var hosts: [HostSummary] {
        [
            HostSummary(name: "aphone", kind: .ios, status: .online),
            HostSummary(name: "awsl", kind: .nixosWSL, status: .online),
            HostSummary(name: "amac", kind: .darwin, status: .offline),
        ]
    }

    private func makeModel(
        service: any HostHubServicing = FixtureHostHubService()
    ) async -> HostHubModel {
        let model = HostHubModel(service: service)
        await model.updateHosts(hosts)
        return model
    }

    private func localizedErrorMessage(
        _ operation: () async throws -> Void
    ) async -> String? {
        do {
            try await operation()
            return nil
        } catch {
            return error.localizedDescription
        }
    }

    // MARK: Loading and selection

    @Test func loadsSelectedHostDetailChecksAndLogs() async throws {
        let service = FixtureHostHubService()
        let model = HostHubModel(service: service)

        #expect(model.selectedHostID == nil)
        #expect(model.loadState == .idle)
        #expect(!model.isLoading)

        await model.updateHosts(hosts)

        let selectedID = try #require(model.selectedHostID)
        #expect(selectedID == "aphone")
        #expect(model.loadState == .loaded)
        #expect(!model.isLoading)
        #expect(model.errorMessage == nil)

        let detail = try #require(model.detail)
        #expect(detail.id == "aphone")
        #expect(detail.summary.kind == .ios)
        #expect(detail.summary.status == .online)
        #expect(detail.overview.address == "127.0.0.1 (local)")
        #expect(detail.overview.operatingSystem == "iOS 26.0")
        #expect(detail.overview.architecture == "arm64")
        #expect(detail.overview.uptime == "2d 4h")
        #expect(detail.overview.configRevision == FixtureHostHubService.configRevision)
        #expect(model.checks.count == 3)
        #expect(model.checks.contains { $0.status == .pass })
        #expect(model.checks.contains { $0.status == .warn })
        #expect(model.doctorStatusSummary == "1 warning")
        #expect(model.logs.count == 4)
        #expect(model.filteredLogs == model.logs)
        #expect(model.canRunDoctor)
        #expect(model.rebuildDisabledReason == nil)

        let detailRequests = await service.detailRequests
        #expect(detailRequests == ["aphone"])
    }

    @Test func selectingAnotherHostLoadsItsDetailAndResetsTransientState() async throws {
        let service = FixtureHostHubService()
        let model = await makeModel(service: service)

        let ran = await model.runDoctor()
        #expect(ran)
        #expect(model.actionState == .succeeded(.runDoctor))
        #expect(model.requestRebuild())
        #expect(model.pendingConfirmation?.hostID == "aphone")

        await model.selectHost("awsl")

        #expect(model.selectedHostID == "awsl")
        #expect(model.selectedHost?.name == "awsl")
        #expect(model.detail?.id == "awsl")
        #expect(model.detail?.summary.kind == .nixosWSL)
        #expect(model.detail?.overview.operatingSystem == "NixOS 26.05 (WSL2)")
        #expect(model.actionState == .idle)
        #expect(model.pendingConfirmation == nil)
        #expect(model.confirmationText.isEmpty)
        #expect(model.errorMessage == nil)
        #expect(model.loadState == .loaded)
        #expect(model.doctorStatusSummary == "1 failed, 1 warning")
        #expect(model.checks.contains { $0.status == .fail })

        let awslLogs = try await service.loadLogs(for: "awsl")
        #expect(model.logs == awslLogs)
        #expect(model.logs.contains { $0.level == .debug })
        #expect(model.logs.contains { $0.level == .error })

        let requests = await service.detailRequests
        #expect(requests == ["aphone", "awsl"])

        await model.selectHost("awsl")
        let requestsAfterRepeat = await service.detailRequests
        #expect(requestsAfterRepeat == ["aphone", "awsl"])

        await model.selectHost("missing-host")
        #expect(model.selectedHostID == "awsl")
    }

    // MARK: Doctor

    @Test func runningDoctorUpdatesChecksAndAppendsLiveLogs() async throws {
        let service = FixtureHostHubService()
        let model = await makeModel(service: service)
        let initialLogCount = model.logs.count

        let ran = await model.runDoctor()

        #expect(ran)
        #expect(model.actionState == .succeeded(.runDoctor))
        #expect(model.errorMessage == nil)
        #expect(model.checks.count == 3)
        #expect(model.doctorStatusSummary == "1 warning")
        #expect(model.logs.count == initialLogCount + 3)
        #expect(model.logs.last?.message == "doctor: finished for aphone")

        let doctorRequests = await service.doctorRequests
        #expect(doctorRequests == ["aphone"])
    }

    // MARK: Logs

    @Test func logFilteringPauseResumeAppendAndClear() async throws {
        let service = FixtureHostHubService()
        let model = await makeModel(service: service)
        let initialLogs = model.logs
        #expect(initialLogs.count == 4)

        model.logFilter = .warn
        #expect(model.filteredLogs.map(\.level) == [.warn])
        #expect(model.filteredLogs.count == 1)

        model.logFilter = .error
        #expect(model.filteredLogs.isEmpty)

        model.logFilter = .all
        #expect(model.filteredLogs == initialLogs)

        model.toggleLogFollow()
        #expect(model.isLogFollowPaused)

        let ran = await model.runDoctor()
        #expect(ran)
        #expect(model.logs == initialLogs)
        #expect(model.bufferedLogCount == 3)

        model.toggleLogFollow()
        #expect(!model.isLogFollowPaused)
        #expect(model.bufferedLogCount == 0)
        #expect(model.logs.count == initialLogs.count + 3)
        #expect(model.logs.suffix(3).map(\.message) == [
            "doctor: checking aphone",
            "doctor: inspected 3 checks",
            "doctor: finished for aphone",
        ])

        model.logFilter = .info
        #expect(model.filteredLogs.allSatisfy { $0.level == .info })
        model.clearLogs()
        #expect(model.logs.isEmpty)
        #expect(model.filteredLogs.isEmpty)
        #expect(model.bufferedLogCount == 0)

        model.logFilter = .all
        #expect(model.filteredLogs.isEmpty)

        model.setLogFollowPaused(true)
        _ = await model.runDoctor()
        #expect(model.logs.isEmpty)
        #expect(model.bufferedLogCount == 3)

        model.clearLogs()
        #expect(model.logs.isEmpty)
        #expect(model.bufferedLogCount == 0)
    }

    // MARK: Rebuild gating

    @Test func rebuildRequiresTypedConfirmationAndOnlineHost() async throws {
        let service = FixtureHostHubService()
        let model = await makeModel(service: service)
        await model.selectHost("awsl")
        let logsBefore = model.logs.count

        #expect(model.rebuildDisabledReason == nil)
        #expect(model.canRequestRebuild)
        #expect(model.requestRebuild())

        let confirmation = try #require(model.pendingConfirmation)
        #expect(confirmation.action == .rebuild)
        #expect(confirmation.hostID == "awsl")
        #expect(confirmation.hostName == "awsl")
        #expect(confirmation.requiredText == "awsl")
        #expect(!model.canConfirmRebuild)
        #expect(!model.canRequestRebuild)

        model.confirmationText = "awsl "
        #expect(model.isConfirmationTextValid)
        #expect(model.canConfirmRebuild)

        model.confirmationText = "wrong"
        #expect(!model.isConfirmationTextValid)
        let rejected = await model.confirmRebuild()
        #expect(!rejected)
        #expect(model.pendingConfirmation != nil)
        #expect(model.actionState == .idle)

        var rebuildRequests = await service.rebuildRequests
        #expect(rebuildRequests.isEmpty)

        model.confirmationText = "awsl"
        let confirmed = await model.confirmRebuild()

        #expect(confirmed)
        #expect(model.pendingConfirmation == nil)
        #expect(model.confirmationText.isEmpty)
        #expect(model.actionState == .succeeded(.rebuild))
        #expect(model.logs.count == logsBefore + 3)
        #expect(model.logs.last?.message == "rebuild: complete")

        rebuildRequests = await service.rebuildRequests
        #expect(rebuildRequests == ["awsl"])
    }

    @Test func offlineAndUnknownHostsDisableRebuild() async {
        let service = FixtureHostHubService()
        let model = await makeModel(service: service)

        await model.selectHost("amac")
        #expect(model.selectedHost?.status == .offline)
        #expect(model.detail?.summary.status == .offline)
        #expect(model.checks.contains { $0.status == .fail })
        let reason = model.rebuildDisabledReason
        #expect(reason?.contains("offline") == true)
        #expect(!model.canRequestRebuild)
        #expect(!model.requestRebuild())
        #expect(model.pendingConfirmation == nil)

        model.confirmationText = "amac"
        let confirmed = await model.confirmRebuild()
        #expect(!confirmed)
        let rebuildRequests = await service.rebuildRequests
        #expect(rebuildRequests.isEmpty)
        #expect(model.actionState == .idle)

        let unknownHost = HostSummary(name: "awin", kind: .windows, status: .unknown)
        let unknownModel = HostHubModel(
            service: service,
            hosts: [unknownHost],
            selectedHostID: "awin"
        )
        #expect(unknownModel.selectedHost?.status == .unknown)
        let unknownReason = unknownModel.rebuildDisabledReason
        #expect(unknownReason?.contains("unknown") == true)
        #expect(!unknownModel.canRequestRebuild)
        #expect(!unknownModel.requestRebuild())
    }

    @Test func fixtureServiceRejectsRebuildForOfflineHost() async {
        let service = FixtureHostHubService()
        let message = await localizedErrorMessage {
            try await service.rebuild(for: "amac") { _ in
                await Task.yield()
            }
        }
        #expect(message == "Host amac is offline; rebuild requires a reachable host.")
        let requests = await service.rebuildRequests
        #expect(requests == ["amac"])
    }

    // MARK: Error injection

    @Test func detailLoadFailureSurfacesErrorAndRetryFails() async {
        let service = FixtureHostHubService(
            behavior: FixtureHostHubBehavior(failsDetailLoad: true)
        )
        let model = HostHubModel(service: service)
        await model.updateHosts(hosts)

        #expect(model.selectedHostID == "aphone")
        #expect(model.detail == nil)
        let message = "The fixture host hub could not load host details for aphone."
        #expect(model.loadState == .failed(message))
        #expect(model.errorMessage == message)

        await model.reloadSelectedHost()
        #expect(model.loadState == .failed(message))
        let requests = await service.detailRequests
        #expect(requests == ["aphone", "aphone"])
    }

    @Test func doctorChecksOrLogsLoadFailureSurfacesError() async {
        let checkService = FixtureHostHubService(
            behavior: FixtureHostHubBehavior(failsDoctorChecks: true)
        )
        let checkModel = HostHubModel(service: checkService)
        await checkModel.updateHosts(hosts)
        #expect(
            checkModel.loadState
                == .failed("The fixture host hub could not load doctor checks for aphone.")
        )
        #expect(checkModel.detail == nil)
        #expect(checkModel.checks.isEmpty)

        let logService = FixtureHostHubService(
            behavior: FixtureHostHubBehavior(failsLogLoad: true)
        )
        let logModel = HostHubModel(service: logService)
        await logModel.updateHosts(hosts)
        #expect(
            logModel.loadState
                == .failed("The fixture host hub could not load logs for aphone.")
        )
        #expect(logModel.logs.isEmpty)
    }

    @Test func doctorFailureKeepsInjectedLogAndReportsFailedAction() async {
        let service = FixtureHostHubService(
            behavior: FixtureHostHubBehavior(failsDoctorAction: true)
        )
        let model = await makeModel(service: service)
        let before = model.logs.count

        let ran = await model.runDoctor()

        #expect(!ran)
        #expect(
            model.actionState
                == .failed(.runDoctor, "The fixture doctor run failed for aphone.")
        )
        #expect(model.errorMessage == "The fixture doctor run failed for aphone.")
        #expect(model.logs.count == before + 1)
        #expect(model.logs.last?.level == .error)
        #expect(model.logs.last?.message == "doctor: fixture failure injected")

        model.dismissError()
        #expect(model.errorMessage == nil)
    }

    @Test func rebuildFailureReportsFailedActionAndClearsConfirmation() async {
        let service = FixtureHostHubService(
            behavior: FixtureHostHubBehavior(failsRebuildAction: true)
        )
        let model = await makeModel(service: service)
        #expect(model.requestRebuild())
        model.confirmationText = "aphone"
        let before = model.logs.count

        let confirmed = await model.confirmRebuild()

        #expect(!confirmed)
        #expect(model.pendingConfirmation == nil)
        #expect(model.confirmationText.isEmpty)
        #expect(
            model.actionState
                == .failed(.rebuild, "The fixture rebuild failed for aphone.")
        )
        #expect(model.errorMessage == "The fixture rebuild failed for aphone.")
        #expect(model.logs.count == before + 1)
        #expect(model.logs.last?.level == .error)
        #expect(model.logs.last?.message == "rebuild: fixture failure injected")
        let requests = await service.rebuildRequests
        #expect(requests == ["aphone"])
    }

    @Test func unavailableServiceReportsLocalizedErrors() async {
        let service = UnavailableHostHubService()
        let expected = "The host hub service is not linked in this build."

        let detailError = await localizedErrorMessage {
            _ = try await service.loadDetail(for: "aphone")
        }
        #expect(detailError == expected)
        let checksError = await localizedErrorMessage {
            _ = try await service.loadDoctorChecks(for: "aphone")
        }
        #expect(checksError == expected)
        let logsError = await localizedErrorMessage {
            _ = try await service.loadLogs(for: "aphone")
        }
        #expect(logsError == expected)
        let doctorError = await localizedErrorMessage {
            _ = try await service.runDoctor(for: "aphone") { _ in
                await Task.yield()
            }
        }
        #expect(doctorError == expected)
        let rebuildError = await localizedErrorMessage {
            try await service.rebuild(for: "aphone") { _ in
                await Task.yield()
            }
        }
        #expect(rebuildError == expected)

        let model = HostHubModel(service: service)
        await model.updateHosts(hosts)
        #expect(model.loadState == .failed(expected))
        #expect(model.errorMessage == expected)
        #expect(model.detail == nil)
    }

    // MARK: Fixtures and wiring

    @Test func fixturesCoverEveryHostAndOfflinePath() async throws {
        let service = FixtureHostHubService()

        let aphone = try await service.loadDetail(for: "aphone")
        #expect(aphone.summary.kind == .ios)
        #expect(aphone.summary.status == .online)
        let awsl = try await service.loadDetail(for: "awsl")
        #expect(awsl.summary.kind == .nixosWSL)
        #expect(awsl.summary.status == .online)
        let amac = try await service.loadDetail(for: "amac")
        #expect(amac.summary.kind == .darwin)
        #expect(amac.summary.status == .offline)
        #expect(amac.overview.uptime == nil)

        let awslChecks = try await service.loadDoctorChecks(for: "awsl")
        #expect(awslChecks.contains { $0.status == .pass })
        #expect(awslChecks.contains { $0.status == .warn })
        #expect(awslChecks.contains { $0.status == .fail })
        let amacLogs = try await service.loadLogs(for: "amac")
        #expect(amacLogs.contains { $0.level == .error })

        let offlineService = FixtureHostHubService(networkAvailable: false)
        let offlinePhone = try await offlineService.loadDetail(for: "aphone")
        #expect(offlinePhone.summary.status == .offline)
    }

    @Test func fixturesAreDeterministicForEveryHost() async throws {
        let first = FixtureHostHubService()
        let second = FixtureHostHubService()

        for hostID in ["aphone", "awsl", "amac"] {
            let firstDetail = try await first.loadDetail(for: hostID)
            let secondDetail = try await second.loadDetail(for: hostID)
            #expect(firstDetail == secondDetail)

            let firstChecks = try await first.loadDoctorChecks(for: hostID)
            let secondChecks = try await second.loadDoctorChecks(for: hostID)
            #expect(firstChecks == secondChecks)
            #expect(!firstChecks.isEmpty)

            let firstLogs = try await first.loadLogs(for: hostID)
            let secondLogs = try await second.loadLogs(for: hostID)
            #expect(firstLogs == secondLogs)
            #expect(!firstLogs.isEmpty)
        }

        let firstDoctorChecks = try await first.runDoctor(for: "awsl") { _ in
            await Task.yield()
        }
        let secondDoctorChecks = try await second.runDoctor(for: "awsl") { _ in
            await Task.yield()
        }
        #expect(firstDoctorChecks == secondDoctorChecks)
        let firstDoctorLogs = try await first.loadLogs(for: "awsl")
        let secondDoctorLogs = try await second.loadLogs(for: "awsl")
        #expect(firstDoctorLogs == secondDoctorLogs)

        try await first.rebuild(for: "aphone") { _ in
            await Task.yield()
        }
        try await second.rebuild(for: "aphone") { _ in
            await Task.yield()
        }
        let firstRebuildLogs = try await first.loadLogs(for: "aphone")
        let secondRebuildLogs = try await second.loadLogs(for: "aphone")
        #expect(firstRebuildLogs == secondRebuildLogs)
    }

    @Test func fixtureContainerWiresHostHubService() async {
        let fixtures = FixtureContainer(
            arguments: ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        )
        let app = fixtures.makeModel()
        await app.handleAppear()

        let model = HostHubModel(service: app.hostHub)
        await model.updateHosts(app.hosts, selectedHostID: app.activeHostID)

        #expect(model.selectedHostID == app.activeHostID)
        #expect(model.loadState == .loaded)
        #expect(model.detail?.id == app.activeHostID)
        #expect(model.checks.count == 3)
        #expect(!model.logs.isEmpty)

        let options = LaunchOptions(arguments: ["anix", "-anixFixtureInventory"])
        #expect(options.fixtureInventory)
        #expect(options.useFixtures)
        #expect(!options.fixture)
    }
}
#endif
