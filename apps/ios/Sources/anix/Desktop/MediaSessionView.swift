import AnixShell
import Foundation
import SwiftUI

/// Guest media session surface: now playing metadata, transport controls,
/// and recent remote command history.
struct MediaSessionView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        Form {
            nowPlayingSection
            remoteCommandsSection
        }
        .navigationTitle("Media")
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("media-session-view")
        .onAppear {
            model.refreshMediaSession()
        }
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") { dismiss() }
            }
        }
    }

    // MARK: Now Playing

    private var nowPlayingSection: some View {
        Section("Now Playing") {
            if let metadata = model.nowPlaying {
                nowPlayingContent(metadata)
            } else {
                VStack(spacing: 8) {
                    Image(systemName: "music.note")
                        .font(.title2)
                        .foregroundStyle(.secondary)
                        .accessibilityHidden(true)
                    Text("No Now Playing Media")
                        .font(.headline)
                    Text("Media reported from the guest appears here.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 8)
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("media-empty")
            }

            if let error = model.mediaSessionError {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .lineLimit(4)
                    .accessibilityIdentifier("media-error")
            }
        }
    }

    @ViewBuilder
    private func nowPlayingContent(_ metadata: NowPlayingMetadata) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(metadata.title)
                    .font(.headline)
                    .lineLimit(2)
                    .truncationMode(.tail)
                    .accessibilityIdentifier("media-title")
                Spacer(minLength: 0)
                playbackStateBadge(metadata.playbackState)
            }

            Text(metadata.artist)
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
                .accessibilityIdentifier("media-artist")

            if let album = metadata.album, !album.isEmpty {
                Text(album)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .accessibilityIdentifier("media-album")
            }
        }
        .accessibilityElement(children: .contain)

        progressContent(metadata)

        transportControls(metadata)

        Button("Clear Now Playing", systemImage: "trash", role: .destructive) {
            _ = model.clearNowPlaying()
        }
        .accessibilityIdentifier("media-clear")
    }

    private func playbackStateBadge(_ state: MediaPlaybackState) -> some View {
        HStack(spacing: 4) {
            Image(systemName: stateSymbolName(state))
                .font(.caption)
                .foregroundStyle(stateTint(state))
                .accessibilityHidden(true)
            Text(state.displayName)
                .font(.caption.weight(.semibold))
                .foregroundStyle(stateTint(state))
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(
            Capsule()
                .fill(stateTint(state).opacity(0.14))
        )
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("media-state")
    }

    private func stateSymbolName(_ state: MediaPlaybackState) -> String {
        switch state {
        case .playing: return "music.note"
        case .paused: return "pause.circle"
        case .stopped: return "stop.circle"
        }
    }

    private func stateTint(_ state: MediaPlaybackState) -> Color {
        switch state {
        case .playing: return .accentColor
        case .paused: return .orange
        case .stopped: return .secondary
        }
    }

    @ViewBuilder
    private func progressContent(_ metadata: NowPlayingMetadata) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            ProgressView(value: clampedProgress(metadata.progressFraction))
                .accessibilityIdentifier("media-progress")
            HStack {
                Text(Self.formatTime(metadata.elapsedTime))
                    .font(.caption)
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
                Spacer(minLength: 8)
                Text(Self.formatTime(metadata.duration))
                    .font(.caption)
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel(
                "Elapsed \(Self.formatTime(metadata.elapsedTime)) of \(Self.formatTime(metadata.duration))"
            )
        }
    }

    private func clampedProgress(_ fraction: Double) -> Double {
        min(max(fraction, 0), 1)
    }

    private func transportControls(_ metadata: NowPlayingMetadata) -> some View {
        HStack(spacing: 16) {
            Spacer(minLength: 0)
            Button {
                model.receiveMediaRemoteCommand(.previousTrack)
            } label: {
                Image(systemName: "backward.end.fill")
                    .frame(minWidth: 32, minHeight: 32)
            }
            .buttonStyle(.bordered)
            .controlSize(.large)
            .accessibilityLabel("Previous Track")
            .accessibilityIdentifier("media-previous-track")

            Button {
                model.receiveMediaRemoteCommand(.togglePlayPause)
            } label: {
                Image(systemName: metadata.playbackState.isPlaying ? "pause.fill" : "play.fill")
                    .frame(minWidth: 32, minHeight: 32)
            }
            .buttonStyle(.bordered)
            .controlSize(.large)
            .accessibilityLabel(metadata.playbackState.isPlaying ? "Pause" : "Play")
            .accessibilityIdentifier("media-toggle-play")

            Button {
                model.receiveMediaRemoteCommand(.nextTrack)
            } label: {
                Image(systemName: "forward.end.fill")
                    .frame(minWidth: 32, minHeight: 32)
            }
            .buttonStyle(.bordered)
            .controlSize(.large)
            .accessibilityLabel("Next Track")
            .accessibilityIdentifier("media-next-track")
            Spacer(minLength: 0)
        }
        .padding(.vertical, 2)
    }

    // MARK: Remote Commands

    private var remoteCommandsSection: some View {
        Section {
            if let command = model.lastMediaRemoteCommand {
                Text("Last command: \(command.displayName)")
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .accessibilityIdentifier("media-last-command")
            } else {
                Text("No remote commands yet.")
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("media-command-empty")
            }

            if !model.mediaCommandHistory.isEmpty {
                let recent = Array(model.mediaCommandHistory.suffix(10))
                ForEach(Array(recent.enumerated()), id: \.offset) { index, command in
                    Text(command.displayName)
                        .font(.caption)
                        .lineLimit(1)
                        .truncationMode(.tail)
                        .accessibilityIdentifier("media-command-\(index)")
                }
            }
        } header: {
            Text("Remote Commands")
        } footer: {
            Text(
                "Commands come from the Lock Screen, Control Center, and the transport buttons above."
            )
        }
    }

    // MARK: Formatting

    private static func formatTime(_ interval: TimeInterval?) -> String {
        guard let interval, interval.isFinite, interval >= 0 else {
            return "--:--"
        }
        let bounded = min(interval, MediaSessionPolicy.maxDuration)
        let total = Int(bounded.rounded(.down))
        let hours = total / 3600
        let minutes = (total % 3600) / 60
        let seconds = total % 60
        if hours > 0 {
            return String(format: "%d:%02d:%02d", hours, minutes, seconds)
        }
        return String(format: "%d:%02d", minutes, seconds)
    }
}
