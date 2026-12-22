@preconcurrency import MediaPlayer
import AnixShell
import Foundation

/// Publishes host Now Playing metadata through MediaPlayer and forwards remote
/// commands to the app model.
@MainActor
final class SystemMediaSessionService: MediaSessionServicing {
    private var current: NowPlayingMetadata? = nil
    private var handler: (@MainActor @Sendable (MediaRemoteCommand) -> Void)? = nil
    private var commandTargets: [Any] = []

    init() {
        registerCommandTargets()
        updateCommandAvailability()
    }

    func currentNowPlaying() -> NowPlayingMetadata? {
        current
    }

    func update(_ metadata: NowPlayingMetadata?) throws {
        guard let metadata else {
            current = nil
            MPNowPlayingInfoCenter.default().nowPlayingInfo = nil
            MPNowPlayingInfoCenter.default().playbackState = .stopped
            updateCommandAvailability()
            return
        }

        let normalized = MediaSessionPolicy.normalize(metadata)
        current = normalized

        var info: [String: Any] = [
            MPMediaItemPropertyTitle: normalized.title,
            MPMediaItemPropertyArtist: normalized.artist,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: normalized.elapsedTime,
            MPNowPlayingInfoPropertyDefaultPlaybackRate: 1.0,
            MPNowPlayingInfoPropertyPlaybackRate: normalized.playbackState.isPlaying ? 1.0 : 0.0,
        ]
        if let album = normalized.album {
            info[MPMediaItemPropertyAlbumTitle] = album
        }
        if let duration = normalized.duration {
            info[MPMediaItemPropertyPlaybackDuration] = duration
        }
        MPNowPlayingInfoCenter.default().nowPlayingInfo = info
        switch normalized.playbackState {
        case .playing:
            MPNowPlayingInfoCenter.default().playbackState = .playing
        case .paused:
            MPNowPlayingInfoCenter.default().playbackState = .paused
        case .stopped:
            MPNowPlayingInfoCenter.default().playbackState = .stopped
        }
        updateCommandAvailability()
    }

    func setRemoteCommandHandler(
        _ handler: (@MainActor @Sendable (MediaRemoteCommand) -> Void)?
    ) {
        self.handler = handler
        updateCommandAvailability()
    }

    private func registerCommandTargets() {
        let center = MPRemoteCommandCenter.shared()
        commandTargets = [
            center.playCommand.addTarget(handler: target(for: .play)),
            center.pauseCommand.addTarget(handler: target(for: .pause)),
            center.togglePlayPauseCommand.addTarget(handler: target(for: .togglePlayPause)),
            center.nextTrackCommand.addTarget(handler: target(for: .nextTrack)),
            center.previousTrackCommand.addTarget(handler: target(for: .previousTrack)),
            center.changePlaybackPositionCommand.addTarget(handler: seekTarget()),
        ]
    }

    private func target(
        for command: MediaRemoteCommand
    ) -> @Sendable (MPRemoteCommandEvent) -> MPRemoteCommandHandlerStatus {
        { [weak self] _ in
            Task { @MainActor in
                self?.dispatch(command)
            }
            return .success
        }
    }

    private func seekTarget() -> @Sendable (MPRemoteCommandEvent) -> MPRemoteCommandHandlerStatus {
        { [weak self] event in
            let position = (event as? MPChangePlaybackPositionCommandEvent)?.positionTime ?? 0
            Task { @MainActor in
                self?.dispatch(.seek(position))
            }
            return .success
        }
    }

    private func dispatch(_ command: MediaRemoteCommand) {
        guard current != nil, let handler else { return }
        handler(command)
    }

    private func updateCommandAvailability() {
        let isEnabled = handler != nil && current != nil
        let center = MPRemoteCommandCenter.shared()
        center.playCommand.isEnabled = isEnabled
        center.pauseCommand.isEnabled = isEnabled
        center.togglePlayPauseCommand.isEnabled = isEnabled
        center.nextTrackCommand.isEnabled = isEnabled
        center.previousTrackCommand.isEnabled = isEnabled
        center.changePlaybackPositionCommand.isEnabled = isEnabled
    }
}
