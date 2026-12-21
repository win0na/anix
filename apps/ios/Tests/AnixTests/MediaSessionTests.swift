#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
private final class MediaCommandRecorder {
    var commands: [MediaRemoteCommand] = []
}

private struct FailingRuntimeController: RuntimeControlling {
    enum Point: Sendable, Equatable {
        case start
        case stop
        case reset
    }

    let point: Point

    private var message: String {
        "Runtime failed."
    }

    func start() async throws {
        if point == .start {
            throw AnixServiceError(message)
        }
    }

    func stop() async throws {
        if point == .stop {
            throw AnixServiceError(message)
        }
    }

    func reset() async throws {
        if point == .reset {
            throw AnixServiceError(message)
        }
    }

    func status() async -> RuntimeState {
        .running
    }

    func prepareForBackground() async {}
}

@MainActor
@Suite("Media session")
struct MediaSessionTests {
    private func makeModel(
        runtime: any RuntimeControlling = FixtureRuntimeController(),
        mediaSession: any MediaSessionServicing
    ) -> AppModel {
        AppModel(
            runtime: runtime,
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer(),
            mediaSession: mediaSession
        )
    }

    // MARK: Normalization

    @Test func normalizeSanitizesWhitespaceAndControlCharacters() {
        let raw = NowPlayingMetadata(
            id: "  track\n\tid\u{0007}  ",
            title: "  Northwind\n\tTheme\u{0007}  Live  ",
            artist: "  Aleksandra \n Wiśniewska  ",
            album: "  Guest \u{000B} Sessions  ",
            duration: 300,
            elapsedTime: 45,
            playbackState: .playing
        )

        let normalized = MediaSessionPolicy.normalize(raw)
        #expect(normalized.id == "track id")
        #expect(normalized.title == "Northwind Theme Live")
        #expect(normalized.artist == "Aleksandra Wiśniewska")
        #expect(normalized.album == "Guest Sessions")
        #expect(normalized.duration == 300)
        #expect(normalized.elapsedTime == 45)
        #expect(normalized.playbackState == .playing)
    }

    @Test func normalizeCapsLengthsAndAppliesFallbacks() {
        let longTitle = String(repeating: "🚀", count: 150)
        let longArtist = String(repeating: "a", count: 150)
        let longAlbum = String(repeating: "b", count: 150)
        let longID = String(repeating: "c", count: 200)

        let normalized = MediaSessionPolicy.normalize(
            NowPlayingMetadata(
                id: longID,
                title: longTitle,
                artist: longArtist,
                album: longAlbum
            )
        )
        #expect(MediaSessionPolicy.maxTitleLength == 120)
        #expect(MediaSessionPolicy.maxArtistLength == 120)
        #expect(MediaSessionPolicy.maxAlbumLength == 120)
        #expect(MediaSessionPolicy.maxIDLength == 128)
        #expect(MediaSessionPolicy.maxDuration == 24 * 60 * 60)
        #expect(MediaSessionPolicy.maxCommandHistoryEntries == 20)
        #expect(normalized.title == String(longTitle.prefix(120)))
        #expect(normalized.title.count == 120)
        #expect(normalized.artist == String(longArtist.prefix(120)))
        #expect(normalized.artist.count == 120)
        #expect(normalized.album == String(longAlbum.prefix(120)))
        #expect(normalized.album?.count == 120)
        #expect(normalized.id == String(longID.prefix(128)))
        #expect(normalized.id.count == 128)
        #expect(normalized.duration == nil)
        #expect(normalized.elapsedTime == 0)

        let fallback = MediaSessionPolicy.normalize(
            NowPlayingMetadata(
                id: " \n\t ",
                title: " \n ",
                artist: "",
                album: "  \n "
            )
        )
        #expect(fallback.title == "Unknown Title")
        #expect(fallback.artist == "Unknown Artist")
        #expect(fallback.album == nil)
        #expect(fallback.id == "unknown-track")

        let boundary = MediaSessionPolicy.normalize(
            NowPlayingMetadata(
                id: "boundary",
                title: String(repeating: "a", count: 119) + " b",
                artist: "Artist"
            )
        )
        #expect(boundary.title == String(repeating: "a", count: 119))
        #expect(MediaSessionPolicy.normalize(boundary) == boundary)
    }

    @Test func normalizeDurationElapsedAndProgress() {
        let capped = MediaSessionPolicy.normalize(
            NowPlayingMetadata(
                title: "Title",
                artist: "Artist",
                duration: MediaSessionPolicy.maxDuration + 500,
                elapsedTime: 999_999
            )
        )
        #expect(capped.duration == MediaSessionPolicy.maxDuration)
        #expect(capped.elapsedTime == MediaSessionPolicy.maxDuration)
        #expect(capped.progressFraction == 1)
        #expect(capped.remainingTime == 0)

        let invalidDuration = MediaSessionPolicy.normalize(
            NowPlayingMetadata(
                title: "Title",
                artist: "Artist",
                duration: 0,
                elapsedTime: 30
            )
        )
        #expect(invalidDuration.duration == nil)
        #expect(invalidDuration.elapsedTime == 30)
        #expect(invalidDuration.progressFraction == 0)
        #expect(invalidDuration.remainingTime == nil)

        for invalid in [Double.nan, .infinity, -.infinity, -10, 0] {
            let normalized = MediaSessionPolicy.normalize(
                NowPlayingMetadata(
                    title: "Title",
                    artist: "Artist",
                    duration: invalid,
                    elapsedTime: invalid
                )
            )
            #expect(normalized.duration == nil)
            #expect(normalized.elapsedTime == 0)
            #expect(normalized.progressFraction == 0)
            #expect(normalized.remainingTime == nil)
        }

        let clamped = MediaSessionPolicy.normalize(
            NowPlayingMetadata(
                title: "Title",
                artist: "Artist",
                duration: 100,
                elapsedTime: 150
            )
        )
        #expect(clamped.duration == 100)
        #expect(clamped.elapsedTime == 100)
        #expect(clamped.progressFraction == 1)
        #expect(clamped.remainingTime == 0)

        let partial = NowPlayingMetadata(
            title: "Title",
            artist: "Artist",
            duration: 200,
            elapsedTime: 50
        )
        #expect(partial.progressFraction == 0.25)
        #expect(partial.remainingTime == 150)

        let negativeElapsed = NowPlayingMetadata(
            title: "Title",
            artist: "Artist",
            duration: 200,
            elapsedTime: -5
        )
        #expect(negativeElapsed.progressFraction == 0)
        #expect(negativeElapsed.remainingTime == 200)

        let nanElapsed = NowPlayingMetadata(
            title: "Title",
            artist: "Artist",
            duration: 200,
            elapsedTime: .nan
        )
        #expect(nanElapsed.progressFraction == 0)
        #expect(nanElapsed.remainingTime == 200)

        let noDuration = NowPlayingMetadata(
            title: "Title",
            artist: "Artist",
            elapsedTime: 12
        )
        #expect(noDuration.progressFraction == 0)
        #expect(noDuration.remainingTime == nil)

        let invalidRawDuration = NowPlayingMetadata(
            title: "Title",
            artist: "Artist",
            duration: .nan,
            elapsedTime: 12
        )
        #expect(invalidRawDuration.progressFraction == 0)
        #expect(invalidRawDuration.remainingTime == nil)

        let hugeWithoutDuration = MediaSessionPolicy.normalize(
            NowPlayingMetadata(
                title: "Title",
                artist: "Artist",
                elapsedTime: 1e300
            )
        )
        #expect(hugeWithoutDuration.elapsedTime == MediaSessionPolicy.maxDuration)
    }

    // MARK: Display names

    @Test func displayNamesMatchCommandsAndStates() {
        #expect(MediaRemoteCommand.play.displayName == "Play")
        #expect(MediaRemoteCommand.pause.displayName == "Pause")
        #expect(MediaRemoteCommand.togglePlayPause.displayName == "Toggle Play/Pause")
        #expect(MediaRemoteCommand.nextTrack.displayName == "Next Track")
        #expect(MediaRemoteCommand.previousTrack.displayName == "Previous Track")
        #expect(MediaRemoteCommand.seek(42).displayName == "Seek")

        #expect(MediaPlaybackState.stopped.displayName == "Stopped")
        #expect(MediaPlaybackState.playing.displayName == "Playing")
        #expect(MediaPlaybackState.paused.displayName == "Paused")
        #expect(!MediaPlaybackState.stopped.isPlaying)
        #expect(MediaPlaybackState.playing.isPlaying)
        #expect(!MediaPlaybackState.paused.isPlaying)
    }

    // MARK: Fixture service

    @Test func fixtureServiceRecordsNormalizedUpdatesAndFailures() throws {
        let service = FixtureMediaSessionService(
            nowPlaying: NowPlayingMetadata(
                title: "  Seed\nTitle  ",
                artist: " Artist ",
                album: "   ",
                duration: 100,
                elapsedTime: 20,
                playbackState: .paused
            )
        )
        #expect(service.currentNowPlaying()?.title == "Seed Title")
        #expect(service.currentNowPlaying()?.artist == "Artist")
        #expect(service.currentNowPlaying()?.album == nil)
        #expect(service.updateCount == 0)
        #expect(service.updates.isEmpty)

        let updated = NowPlayingMetadata(
            title: "  Next  ",
            artist: " Guest ",
            duration: 200,
            elapsedTime: 250,
            playbackState: .playing
        )
        try service.update(updated)
        let normalizedUpdate = MediaSessionPolicy.normalize(updated)
        #expect(service.updateCount == 1)
        #expect(service.updates.count == 1)
        #expect(service.updates[0] == normalizedUpdate)
        #expect(service.updates[0]?.title == "Next")
        #expect(service.updates[0]?.elapsedTime == 200)
        #expect(service.currentNowPlaying() == normalizedUpdate)
        #expect(service.currentNowPlaying()?.playbackState == .playing)

        service.failsUpdate = true
        do {
            try service.update(
                NowPlayingMetadata(title: "Rejected", artist: "Artist")
            )
            Issue.record("fixture update should fail")
        } catch let error as AnixServiceError {
            #expect(error.message == "The fixture media session update failed.")
        }
        #expect(service.updateCount == 2)
        #expect(service.updates.count == 1)
        #expect(service.currentNowPlaying() == normalizedUpdate)
        #expect(service.lastFailure != nil)

        service.failsUpdate = false
        try service.update(nil)
        #expect(service.updateCount == 3)
        #expect(service.updates.count == 2)
        #expect(service.updates[1] == nil)
        #expect(service.currentNowPlaying() == nil)

        let recorder = MediaCommandRecorder()
        service.setRemoteCommandHandler { command in
            recorder.commands.append(command)
        }
        service.simulateRemoteCommand(.nextTrack)
        service.simulateRemoteCommand(.seek(12))
        #expect(recorder.commands == [.nextTrack, .seek(12)])
    }

    // MARK: App model

    @Test func modelSeedsNowPlayingAndRefreshesFromService() throws {
        let service = FixtureMediaSessionService(
            nowPlaying: NowPlayingMetadata(
                title: "  Seed\nTrack  ",
                artist: " Artist ",
                album: " Album ",
                duration: 240,
                elapsedTime: 60,
                playbackState: .playing
            )
        )
        let model = makeModel(mediaSession: service)
        let expectedSeed = MediaSessionPolicy.normalize(
            NowPlayingMetadata(
                title: "  Seed\nTrack  ",
                artist: " Artist ",
                album: " Album ",
                duration: 240,
                elapsedTime: 60,
                playbackState: .playing
            )
        )
        #expect(model.nowPlaying == expectedSeed)
        #expect(model.mediaSessionError == nil)

        try service.update(
            NowPlayingMetadata(
                title: "External",
                artist: "Guest",
                playbackState: .paused
            )
        )
        #expect(model.nowPlaying == expectedSeed)
        model.refreshMediaSession()
        #expect(model.nowPlaying?.title == "External")
        #expect(model.nowPlaying?.playbackState == .paused)
    }

    @Test func modelSetNowPlayingPublishesAndHandlesFailures() {
        let service = FixtureMediaSessionService()
        let model = makeModel(mediaSession: service)
        #expect(model.nowPlaying == nil)

        let first = NowPlayingMetadata(
            title: "  First\nSong  ",
            artist: " Artist ",
            album: " Album ",
            duration: 180,
            elapsedTime: 30,
            playbackState: .playing
        )
        #expect(model.setNowPlaying(first))
        let normalizedFirst = MediaSessionPolicy.normalize(first)
        #expect(model.nowPlaying == normalizedFirst)
        #expect(model.mediaSessionError == nil)
        #expect(service.currentNowPlaying() == normalizedFirst)
        #expect(service.updates.count == 1)
        #expect(service.updates[0] == normalizedFirst)

        service.failsUpdate = true
        let second = NowPlayingMetadata(
            title: "Second",
            artist: "Artist",
            playbackState: .paused
        )
        #expect(!model.setNowPlaying(second))
        #expect(model.mediaSessionError == "The fixture media session update failed.")
        #expect(model.nowPlaying == normalizedFirst)
        #expect(service.currentNowPlaying() == normalizedFirst)
        #expect(service.updates.count == 1)

        service.failsUpdate = false
        #expect(model.setNowPlaying(second))
        #expect(model.mediaSessionError == nil)
        #expect(model.nowPlaying == MediaSessionPolicy.normalize(second))
        #expect(service.updates.count == 2)

        #expect(model.clearNowPlaying())
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == nil)
        #expect(service.currentNowPlaying() == nil)
        #expect(service.updates.count == 3)
        #expect(service.updates[2] == nil)
    }

    @Test func modelClearNowPlayingDropsLocalStateOnFailure() {
        let service = FixtureMediaSessionService(
            nowPlaying: NowPlayingMetadata(
                title: "Playing",
                artist: "Artist",
                playbackState: .playing
            )
        )
        let model = makeModel(mediaSession: service)
        #expect(model.nowPlaying != nil)

        service.failsUpdate = true
        #expect(!model.clearNowPlaying())
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == "The fixture media session update failed.")
        #expect(service.currentNowPlaying() != nil)

        service.failsUpdate = false
        #expect(model.setNowPlaying(nil))
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == nil)
        #expect(service.currentNowPlaying() == nil)
    }

    @Test func modelAppliesRemoteCommandsAndCapsHistory() {
        let service = FixtureMediaSessionService(
            nowPlaying: NowPlayingMetadata(
                id: "track",
                title: "Song",
                artist: "Artist",
                duration: 100,
                elapsedTime: 20,
                playbackState: .playing
            )
        )
        let model = makeModel(mediaSession: service)
        let updatesBefore = service.updateCount

        service.simulateRemoteCommand(.togglePlayPause)
        #expect(model.nowPlaying?.playbackState == .paused)
        #expect(model.lastMediaRemoteCommand == .togglePlayPause)
        #expect(model.mediaCommandHistory == [.togglePlayPause])
        #expect(model.mediaSessionError == nil)
        #expect(service.updateCount == updatesBefore + 1)

        service.simulateRemoteCommand(.togglePlayPause)
        #expect(model.nowPlaying?.playbackState == .playing)

        service.simulateRemoteCommand(.pause)
        #expect(model.nowPlaying?.playbackState == .paused)
        service.simulateRemoteCommand(.play)
        #expect(model.nowPlaying?.playbackState == .playing)

        service.simulateRemoteCommand(.seek(150))
        #expect(model.nowPlaying?.elapsedTime == 100)
        service.simulateRemoteCommand(.seek(-5))
        #expect(model.nowPlaying?.elapsedTime == 0)
        service.simulateRemoteCommand(.seek(.nan))
        #expect(model.nowPlaying?.elapsedTime == 0)
        service.simulateRemoteCommand(.seek(42.5))
        #expect(model.nowPlaying?.elapsedTime == 42.5)

        let updatesBeforeTrackSkip = service.updateCount
        let metadataBeforeSkip = model.nowPlaying
        service.simulateRemoteCommand(.nextTrack)
        service.simulateRemoteCommand(.previousTrack)
        #expect(model.nowPlaying == metadataBeforeSkip)
        #expect(service.updateCount == updatesBeforeTrackSkip)
        #expect(Array(model.mediaCommandHistory.suffix(2)) == [.nextTrack, .previousTrack])
        #expect(model.mediaCommandHistory.count == 10)

        for index in 0..<12 {
            service.simulateRemoteCommand(.seek(Double(index)))
        }
        #expect(model.mediaCommandHistory.count == MediaSessionPolicy.maxCommandHistoryEntries)
        #expect(model.mediaCommandHistory.first == .pause)
        #expect(model.mediaCommandHistory.last == .seek(11))
        #expect(model.lastMediaRemoteCommand == .seek(11))
    }

    @Test func modelRemoteCommandHandlesStoppedToggleAndSeekWithoutDuration() {
        let service = FixtureMediaSessionService(
            nowPlaying: NowPlayingMetadata(
                title: "Stopped",
                artist: "Artist",
                duration: nil,
                elapsedTime: 0,
                playbackState: .stopped
            )
        )
        let model = makeModel(mediaSession: service)

        service.simulateRemoteCommand(.togglePlayPause)
        #expect(model.nowPlaying?.playbackState == .playing)

        service.simulateRemoteCommand(.seek(75))
        #expect(model.nowPlaying?.elapsedTime == 75)
        #expect(model.nowPlaying?.progressFraction == 0)
        #expect(model.nowPlaying?.remainingTime == nil)

        service.simulateRemoteCommand(.seek(1e300))
        #expect(model.nowPlaying?.elapsedTime == MediaSessionPolicy.maxDuration)
    }

    @Test func modelRemoteCommandFailurePreservesMetadataAndRecordsError() {
        let service = FixtureMediaSessionService(
            nowPlaying: NowPlayingMetadata(
                title: "Song",
                artist: "Artist",
                duration: 100,
                elapsedTime: 10,
                playbackState: .playing
            )
        )
        let model = makeModel(mediaSession: service)
        service.failsUpdate = true

        service.simulateRemoteCommand(.pause)
        #expect(model.nowPlaying?.playbackState == .playing)
        #expect(model.mediaSessionError == "The fixture media session update failed.")
        #expect(model.lastMediaRemoteCommand == .pause)
        #expect(model.mediaCommandHistory == [.pause])
        #expect(service.updateCount == 1)

        service.failsUpdate = false
        service.simulateRemoteCommand(.pause)
        #expect(model.nowPlaying?.playbackState == .paused)
        #expect(model.mediaSessionError == nil)
        #expect(service.updateCount == 2)
    }

    // MARK: Runtime lifecycle

    @Test func stoppingRuntimeClearsNowPlaying() async {
        let service = FixtureMediaSessionService(
            nowPlaying: NowPlayingMetadata(
                title: "Song",
                artist: "Artist",
                playbackState: .playing
            )
        )
        let runtime = FixtureRuntimeController()
        let model = makeModel(runtime: runtime, mediaSession: service)
        #expect(model.nowPlaying != nil)

        await model.stopRuntime()
        #expect(model.runtimeState == .stopped)
        #expect(model.nowPlaying == nil)
        #expect(service.currentNowPlaying() == nil)
        #expect(service.updates.count == 1)
        #expect(service.updates[0] == nil)
        #expect(model.mediaSessionError == nil)
    }

    @Test func failedClearIsRetriedAndRefreshDoesNotResurrectStoppedMedia() async {
        let service = FixtureMediaSessionService(
            nowPlaying: NowPlayingMetadata(
                title: "Song",
                artist: "Artist",
                playbackState: .playing
            )
        )
        let runtime = FixtureRuntimeController()
        let model = makeModel(runtime: runtime, mediaSession: service)
        #expect(model.nowPlaying != nil)
        service.failsUpdate = true

        await model.stopRuntime()
        #expect(model.runtimeState == .stopped)
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == "The fixture media session update failed.")
        #expect(service.currentNowPlaying() != nil)

        model.refreshMediaSession()
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == "The fixture media session update failed.")
        #expect(service.currentNowPlaying() != nil)

        service.failsUpdate = false
        await model.refreshRuntimeStatus()
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == nil)
        #expect(service.currentNowPlaying() == nil)

        model.refreshMediaSession()
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == nil)
    }

    @Test func refreshRuntimeStatusClearsOnlyWhenNotRunning() async throws {
        let service = FixtureMediaSessionService(
            nowPlaying: NowPlayingMetadata(
                title: "Song",
                artist: "Artist",
                playbackState: .playing
            )
        )
        let runtime = FixtureRuntimeController(state: .stopped)
        let model = makeModel(runtime: runtime, mediaSession: service)
        #expect(model.nowPlaying != nil)

        await model.refreshRuntimeStatus()
        #expect(model.runtimeState == .stopped)
        #expect(model.nowPlaying == nil)
        #expect(service.updates.count == 1)
        #expect(service.updates[0] == nil)

        #expect(
            model.setNowPlaying(
                NowPlayingMetadata(
                    title: "Song",
                    artist: "Artist",
                    playbackState: .playing
                )
            )
        )
        #expect(model.nowPlaying != nil)

        try await runtime.start()
        await model.refreshRuntimeStatus()
        #expect(model.runtimeState == .running)
        #expect(model.nowPlaying?.title == "Song")
        #expect(service.updates.count == 2)
    }

    @Test func runtimeFailureClearsNowPlaying() async {
        for point in [
            FailingRuntimeController.Point.start,
            .stop,
            .reset,
        ] {
            let service = FixtureMediaSessionService(
                nowPlaying: NowPlayingMetadata(
                    title: "Song",
                    artist: "Artist",
                    playbackState: .playing
                )
            )
            let model = makeModel(
                runtime: FailingRuntimeController(point: point),
                mediaSession: service
            )
            #expect(model.nowPlaying != nil)

            switch point {
            case .start:
                await model.startRuntime()
            case .stop:
                await model.stopRuntime()
            case .reset:
                await model.resetRuntime()
            }

            #expect(model.runtimeState == .failed("Runtime failed."))
            #expect(model.nowPlaying == nil)
            #expect(service.updates.count == 1)
            #expect(service.updates[0] == nil)
            #expect(model.mediaSessionError == nil)
        }
    }

    // MARK: Unavailable service

    @Test func unavailableMediaSessionIsSafeAndReportsLinkError() {
        let service = UnavailableMediaSessionService()
        #expect(service.currentNowPlaying() == nil)
        service.setRemoteCommandHandler { _ in }

        do {
            try service.update(
                NowPlayingMetadata(title: "Song", artist: "Artist")
            )
            Issue.record("unavailable media session update should fail")
        } catch let error as AnixServiceError {
            #expect(error.message == "The media session service is not linked in this build.")
        } catch {
            Issue.record("unexpected error: \(error)")
        }

        do {
            try service.update(nil)
        } catch {
            Issue.record("clearing an unavailable media session should be a no-op")
        }

        let model = AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: FixtureClock(),
            biometrics: FixtureBiometricAuthorizer()
        )
        model.refreshMediaSession()
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == nil)

        #expect(
            !model.setNowPlaying(
                NowPlayingMetadata(title: "Song", artist: "Artist")
            )
        )
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == "The media session service is not linked in this build.")

        model.refreshMediaSession()
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == "The media session service is not linked in this build.")

        #expect(model.setNowPlaying(nil))
        #expect(model.nowPlaying == nil)
        #expect(model.mediaSessionError == nil)
        #expect(model.clearNowPlaying())
    }
}
#endif
