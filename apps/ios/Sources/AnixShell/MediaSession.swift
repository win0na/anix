import Foundation

/// Playback state for the host Now Playing surface.
public enum MediaPlaybackState: String, Codable, Equatable, Sendable {
    case stopped
    case playing
    case paused

    public var displayName: String {
        switch self {
        case .stopped: "Stopped"
        case .playing: "Playing"
        case .paused: "Paused"
        }
    }

    public var isPlaying: Bool {
        self == .playing
    }
}

/// A transport command sent from the system media controls or the guest.
public enum MediaRemoteCommand: Equatable, Sendable {
    case play
    case pause
    case togglePlayPause
    case nextTrack
    case previousTrack
    case seek(Double)

    public var displayName: String {
        switch self {
        case .play: "Play"
        case .pause: "Pause"
        case .togglePlayPause: "Toggle Play/Pause"
        case .nextTrack: "Next Track"
        case .previousTrack: "Previous Track"
        case .seek: "Seek"
        }
    }
}

/// A bounded snapshot of the current track for the host Now Playing surface.
public struct NowPlayingMetadata: Equatable, Sendable {
    public var id: String
    public var title: String
    public var artist: String
    public var album: String?
    public var duration: TimeInterval?
    public var elapsedTime: TimeInterval
    public var playbackState: MediaPlaybackState

    public init(
        id: String = UUID().uuidString,
        title: String,
        artist: String,
        album: String? = nil,
        duration: TimeInterval? = nil,
        elapsedTime: TimeInterval = 0,
        playbackState: MediaPlaybackState = .stopped
    ) {
        self.id = id
        self.title = title
        self.artist = artist
        self.album = album
        self.duration = duration
        self.elapsedTime = elapsedTime
        self.playbackState = playbackState
    }

    /// Progress through the track in `0...1`, or 0 without a valid duration.
    public var progressFraction: Double {
        guard let duration = Self.validDuration(duration) else { return 0 }
        let elapsed = Self.clampedElapsed(elapsedTime, duration: duration)
        return min(max(elapsed / duration, 0), 1)
    }

    /// Seconds left in the track, or `nil` without a valid duration.
    public var remainingTime: TimeInterval? {
        guard let duration = Self.validDuration(duration) else { return nil }
        return duration - Self.clampedElapsed(elapsedTime, duration: duration)
    }

    private static func validDuration(_ duration: TimeInterval?) -> TimeInterval? {
        guard let duration, duration.isFinite, duration > 0 else { return nil }
        return duration
    }

    private static func clampedElapsed(
        _ elapsed: TimeInterval,
        duration: TimeInterval
    ) -> TimeInterval {
        guard elapsed.isFinite, elapsed > 0 else { return 0 }
        return min(elapsed, duration)
    }
}

/// Sanitizes and bounds media metadata before it reaches a system surface.
public enum MediaSessionPolicy {
    public static let maxTitleLength = 120
    public static let maxArtistLength = 120
    public static let maxAlbumLength = 120
    public static let maxIDLength = 128
    public static let maxDuration: TimeInterval = 24 * 60 * 60
    public static let maxCommandHistoryEntries = 20

    /// Sanitizes text fields, caps lengths, and clamps timing values.
    ///
    /// Invalid durations become `nil`, elapsed time is clamped to the
    /// normalized duration or the maximum duration, and the playback state is
    /// preserved as given.
    public static func normalize(_ metadata: NowPlayingMetadata) -> NowPlayingMetadata {
        let title = sanitized(metadata.title, maxLength: maxTitleLength)
        let artist = sanitized(metadata.artist, maxLength: maxArtistLength)
        let album = sanitized(metadata.album ?? "", maxLength: maxAlbumLength)
        let id = sanitized(metadata.id, maxLength: maxIDLength)

        let duration: TimeInterval?
        if let rawDuration = metadata.duration, rawDuration.isFinite, rawDuration > 0 {
            duration = min(rawDuration, maxDuration)
        } else {
            duration = nil
        }

        var elapsedTime = metadata.elapsedTime
        if !elapsedTime.isFinite || elapsedTime < 0 {
            elapsedTime = 0
        }
        elapsedTime = min(elapsedTime, duration ?? maxDuration)

        return NowPlayingMetadata(
            id: id.isEmpty ? "unknown-track" : id,
            title: title.isEmpty ? "Unknown Title" : title,
            artist: artist.isEmpty ? "Unknown Artist" : artist,
            album: album.isEmpty ? nil : album,
            duration: duration,
            elapsedTime: elapsedTime,
            playbackState: metadata.playbackState
        )
    }

    private static func sanitized(_ raw: String, maxLength: Int) -> String {
        let withoutControls = raw
            .components(separatedBy: .controlCharacters)
            .joined(separator: " ")
        let collapsed = withoutControls
            .split(whereSeparator: \.isWhitespace)
            .joined(separator: " ")
        return String(collapsed.prefix(maxLength))
            .trimmingCharacters(in: .whitespaces)
    }
}

/// Publishes host Now Playing metadata and receives remote commands.
///
/// This is the host foundation. The guest MPRIS bridge that feeds it is not
/// wired yet.
@MainActor
public protocol MediaSessionServicing: Sendable {
    func currentNowPlaying() -> NowPlayingMetadata?
    func update(_ metadata: NowPlayingMetadata?) throws
    func setRemoteCommandHandler(_ handler: (@MainActor @Sendable (MediaRemoteCommand) -> Void)?)
}

/// A no-op media session used when no app-target service is linked.
@MainActor
public final class UnavailableMediaSessionService: MediaSessionServicing {
    public init() {}

    public func currentNowPlaying() -> NowPlayingMetadata? {
        nil
    }

    public func update(_ metadata: NowPlayingMetadata?) throws {
        // Clearing an unlinked session is a no-op so runtime teardown stays quiet.
        guard metadata != nil else { return }
        throw AnixServiceError("The media session service is not linked in this build.")
    }

    public func setRemoteCommandHandler(
        _ handler: (@MainActor @Sendable (MediaRemoteCommand) -> Void)?
    ) {}
}
