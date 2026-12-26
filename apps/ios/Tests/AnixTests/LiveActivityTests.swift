#if DEBUG
import Foundation
import Testing
@testable import AnixShell

private struct FailingBootstrapService: BootstrapServicing {
    let steps: [BootstrapProgress]
    let message: String

    func run(progress: @escaping @Sendable (BootstrapProgress) async -> Void) async throws {
        for step in steps {
            await progress(step)
        }
        throw AnixServiceError(message)
    }
}

@MainActor
@Suite("Bootstrap live activity")
struct LiveActivityTests {
    private func makeModel(
        bootstrap: any BootstrapServicing = FixtureBootstrapService(),
        liveActivities: any LiveActivityServicing = UnavailableLiveActivityService(),
        clock: FixtureClock = FixtureClock()
    ) -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: bootstrap,
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: clock,
            biometrics: FixtureBiometricAuthorizer(),
            liveActivities: liveActivities
        )
    }

    @Test func stateClampsFractionToUnitRange() {
        #expect(BootstrapActivityState(fraction: -0.4, message: "Working").fraction == 0)
        #expect(BootstrapActivityState(fraction: 0.35, message: "Working").fraction == 0.35)
        #expect(BootstrapActivityState(fraction: 1.8, message: "Working").fraction == 1)
        #expect(BootstrapActivityState(fraction: .nan, message: "Working").fraction == 0)
        #expect(BootstrapActivityState(fraction: .infinity, message: "Working").fraction == 1)
        #expect(BootstrapActivityState(fraction: -.infinity, message: "Working").fraction == 0)
    }

    @Test func stateTrimsMessageAndUsesStatusDefaults() {
        let trimmed = BootstrapActivityState(
            fraction: 0.5,
            message: "  Installing Nix \n"
        )
        #expect(trimmed.message == "Installing Nix")
        #expect(trimmed.status == .running)

        #expect(
            BootstrapActivityState(fraction: 0, message: "   ").message
                == "Preparing bootstrap"
        )
        #expect(
            BootstrapActivityState(fraction: 1, message: "", status: .complete).message
                == "Bootstrap complete"
        )
        #expect(
            BootstrapActivityState(fraction: 0.5, message: "\n\t", status: .failed).message
                == "Bootstrap failed"
        )
    }

    @Test func stateRedactsPathLikeProgressText() {
        let state = BootstrapActivityState(
            fraction: 0.4,
            message: "Unpacking /private/var/mobile/userland.tar  "
        )
        #expect(state.message == "Unpacking [path]")

        let url = BootstrapActivityState(
            fraction: 0.4,
            message: "Cloning https://example.invalid/config"
        )
        #expect(url.message == "Cloning https://example.invalid/config")
    }

    @Test func stateCapsMessageAtMaximumLength() {
        #expect(BootstrapActivityState.maximumMessageLength == 120)
        #expect(BootstrapActivityState.defaultKeepVisibleDuration == 10)

        let longASCII = String(repeating: "a", count: 200)
        let clipped = BootstrapActivityState(fraction: 0.5, message: longASCII)
        #expect(clipped.message.count == 120)
        #expect(clipped.message == String(repeating: "a", count: 120))

        let longEmoji = String(repeating: "🚀", count: 150)
        let clippedEmoji = BootstrapActivityState(fraction: 0.5, message: longEmoji)
        #expect(clippedEmoji.message.count == 120)
    }

    @Test func stateMapsBootstrapProgress() {
        let progress = BootstrapProgress(fraction: 0.55, message: "  Installing Nix  ")
        let running = BootstrapActivityState(progress: progress)
        #expect(running.fraction == 0.55)
        #expect(running.message == "Installing Nix")
        #expect(running.status == .running)

        let failed = BootstrapActivityState(
            progress: BootstrapProgress(fraction: 1.4, message: ""),
            status: .failed
        )
        #expect(failed.fraction == 1)
        #expect(failed.message == "Bootstrap failed")
        #expect(failed.status == .failed)
    }

    @Test func appModelRunsLiveActivityFromStartToCompletion() async {
        let date = Date(timeIntervalSince1970: 1_767_000_000)
        let clock = FixtureClock(now: date)
        let service = FixtureLiveActivityService()
        let model = makeModel(liveActivities: service, clock: clock)

        await model.startBootstrap()

        #expect(model.bootstrapState == .complete)
        #expect(model.wizardState == .ready)
        #expect(model.bootstrapLiveActivityError == nil)
        #expect(service.startCount == 1)
        #expect(service.startedAt == date)
        #expect(service.updateCount == 4)
        #expect(service.endCount == 1)
        #expect(service.lastDismissDelay == 10)
        #expect(service.startFailure == nil)
        #expect(service.states.count == 6)
        #expect(
            service.states.first
                == BootstrapActivityState(
                    fraction: 0,
                    message: "Preparing bootstrap",
                    status: .running
                )
        )
        let updates = Array(service.states.dropFirst().dropLast())
        #expect(updates.map(\.fraction) == [0.2, 0.55, 0.85, 1.0])
        #expect(updates.allSatisfy { $0.status == .running })
        #expect(service.states.last == BootstrapActivityState.complete())
        #expect(service.states.last?.status == .complete)
        #expect(service.states.last?.message == "Bootstrap complete")
    }

    @Test func appModelReportsCoarseFailureWithoutRawError() async {
        let rawMessage = "Bootstrap failed at /private/var/mobile/secret-token"
        let service = FixtureLiveActivityService()
        let bootstrap = FailingBootstrapService(
            steps: [
                BootstrapProgress(fraction: 0.2, message: "Unpacking userland"),
                BootstrapProgress(fraction: 0.6, message: "Installing Nix"),
            ],
            message: rawMessage
        )
        let model = makeModel(bootstrap: bootstrap, liveActivities: service)

        await model.startBootstrap()

        #expect(model.bootstrapState == .failed(rawMessage))
        #expect(model.bootstrapLiveActivityError == nil)
        #expect(service.startCount == 1)
        #expect(service.updateCount == 2)
        #expect(service.endCount == 1)
        #expect(service.lastDismissDelay == 10)
        #expect(service.states.last == BootstrapActivityState.failed(fraction: 0.6))
        #expect(service.states.last?.message == "Bootstrap failed")
        #expect(service.states.last?.status == .failed)
        #expect(service.states.last?.fraction == 0.6)
        #expect(service.states.allSatisfy { !$0.message.contains("secret-token") })
    }

    @Test func appModelRecordsStartFailureAndStillCompletes() async {
        let failureMessage = "Live Activities are disabled in Settings."
        let service = FixtureLiveActivityService(
            failsStart: true,
            failureMessage: failureMessage
        )
        let model = makeModel(liveActivities: service)

        await model.startBootstrap()

        #expect(model.bootstrapState == .complete)
        #expect(model.wizardState == .ready)
        #expect(model.bootstrapLiveActivityError == failureMessage)
        #expect(service.startCount == 1)
        #expect(service.startedAt == nil)
        #expect(service.updateCount == 0)
        #expect(service.endCount == 0)
        #expect(service.lastDismissDelay == nil)
        #expect(service.states.isEmpty)
        #expect((service.startFailure as? AnixServiceError)?.message == failureMessage)
    }

    @Test func appModelStartsANewActivityOnRetry() async {
        let bootstrap = FixtureBootstrapService(failsFirstRun: true)
        let service = FixtureLiveActivityService()
        let model = makeModel(bootstrap: bootstrap, liveActivities: service)

        await model.startBootstrap()

        #expect(model.bootstrapLiveActivityError == nil)
        #expect(service.startCount == 1)
        #expect(service.endCount == 1)
        #expect(service.states.last?.status == .failed)
        #expect(service.lastDismissDelay == 10)

        await model.retryBootstrap()

        #expect(model.bootstrapState == .complete)
        #expect(service.startCount == 2)
        #expect(service.endCount == 2)
        #expect(service.lastDismissDelay == 10)
        #expect(service.states.last == BootstrapActivityState.complete())
    }

    @Test func fixtureContainerWiresLiveActivityService() async {
        let fixtures = FixtureContainer(arguments: ["-anixFixture"])
        let model = fixtures.makeModel()

        await model.startBootstrap()

        #expect(model.bootstrapState == .complete)
        #expect(fixtures.liveActivities.startCount == 1)
        #expect(fixtures.liveActivities.updateCount == 4)
        #expect(fixtures.liveActivities.endCount == 1)
        #expect(fixtures.liveActivities.lastDismissDelay == 10)
        #expect(fixtures.liveActivities.states.last == BootstrapActivityState.complete())
    }

    @Test func unavailableServiceDoesNotBlockBootstrap() async throws {
        let service = UnavailableLiveActivityService()
        try await service.start(
            startedAt: Date(timeIntervalSince1970: 0),
            state: BootstrapActivityState(fraction: 0, message: "Preparing bootstrap")
        )
        await service.update(
            BootstrapActivityState(fraction: 0.5, message: "Installing Nix")
        )
        await service.end(BootstrapActivityState.complete(), keepVisibleFor: 10)

        let model = makeModel(liveActivities: service)
        await model.startBootstrap()

        #expect(model.bootstrapState == .complete)
        #expect(model.bootstrapLiveActivityError == nil)
    }
}
#endif
