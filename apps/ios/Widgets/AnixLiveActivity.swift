import ActivityKit
import SwiftUI
import WidgetKit

/// Live Activity presentation for a bootstrap run started by the app.
///
/// The lock screen and Dynamic Island share one presentation value so status
/// icons, tints, clamped progress, and accessibility wording stay consistent.
struct AnixBootstrapLiveActivity: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: BootstrapActivityAttributes.self) { context in
            BootstrapLockScreenView(context: context)
        } dynamicIsland: { context in
            let presentation = BootstrapPresentation(
                state: context.state,
                startedAt: context.attributes.startedAt
            )
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    BootstrapStatusGlyph(presentation: presentation, size: 16)
                        .padding(.leading, 4)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    BootstrapExpandedTrailing(presentation: presentation)
                        .padding(.trailing, 4)
                }
                DynamicIslandExpandedRegion(.center) {
                    Text("bootstrap")
                        .font(.system(size: 12, weight: .semibold, design: .rounded))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    BootstrapExpandedBottom(presentation: presentation)
                }
            } compactLeading: {
                Image(systemName: presentation.symbolName)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(presentation.tint)
                    .accessibilityLabel(presentation.statusAccessibilityLabel)
            } compactTrailing: {
                BootstrapCompactTrailing(presentation: presentation)
            } minimal: {
                Image(systemName: presentation.symbolName)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(presentation.tint)
                    .accessibilityLabel(presentation.statusAccessibilityLabel)
            }
            .keylineTint(presentation.tint)
        }
    }
}

/// Pure value describing how a bootstrap state is rendered.
private struct BootstrapPresentation {
    let status: BootstrapActivityStatus
    let fraction: Double
    let percentText: String
    let message: String
    let startedAt: Date

    init(state: BootstrapActivityAttributes.ContentState, startedAt: Date) {
        status = state.status
        let clamped: Double
        if state.fraction.isFinite {
            clamped = min(max(state.fraction, 0), 1)
        } else {
            clamped = 0
        }
        switch state.status {
        case .complete:
            fraction = 1
        case .failed:
            fraction = clamped
        case .running:
            fraction = clamped
        }
        percentText = "\(Int((fraction * 100).rounded()))%"
        let collapsed = state.message
            .split(whereSeparator: \.isWhitespace)
            .joined(separator: " ")
        if collapsed.isEmpty {
            switch state.status {
            case .running:
                message = "Bootstrapping"
            case .complete:
                message = "Bootstrap complete"
            case .failed:
                message = "Bootstrap failed"
            }
        } else {
            message = collapsed
        }
        self.startedAt = startedAt
    }

    var isRunning: Bool { status == .running }
    var isComplete: Bool { status == .complete }
    var isFailed: Bool { status == .failed }

    var tint: Color {
        switch status {
        case .running:
            return .blue
        case .complete:
            return .green
        case .failed:
            return .red
        }
    }

    var symbolName: String {
        switch status {
        case .running:
            return "bolt.fill"
        case .complete:
            return "checkmark.circle.fill"
        case .failed:
            return "exclamationmark.triangle.fill"
        }
    }

    var statusWord: String {
        switch status {
        case .running:
            return "Bootstrapping"
        case .complete:
            return "Bootstrap complete"
        case .failed:
            return "Bootstrap failed"
        }
    }

    var statusAccessibilityLabel: String {
        switch status {
        case .running:
            return "Bootstrapping, \(percentText)"
        case .complete:
            return "Bootstrap complete"
        case .failed:
            return "Bootstrap failed"
        }
    }

    /// Shows a progress bar while running, a full bar once complete, and none
    /// when failed so the bar never implies forward progress after an error.
    var showsProgress: Bool { !isFailed }

    var accessibilitySummary: String {
        switch status {
        case .running:
            return "anix bootstrap. \(statusWord), \(percentText). \(message)."
        case .complete, .failed:
            return "anix bootstrap. \(statusWord). \(message)."
        }
    }
}

private struct BootstrapStatusGlyph: View {
    let presentation: BootstrapPresentation
    let size: CGFloat

    var body: some View {
        Image(systemName: presentation.symbolName)
            .font(.system(size: size, weight: .semibold))
            .foregroundStyle(presentation.tint)
            .accessibilityHidden(true)
    }
}

private struct BootstrapProgressBar: View {
    let presentation: BootstrapPresentation

    var body: some View {
        if presentation.showsProgress {
            ProgressView(value: presentation.fraction)
                .progressViewStyle(.linear)
                .tint(presentation.tint)
                .accessibilityHidden(true)
        }
    }
}

private struct BootstrapCompactTrailing: View {
    let presentation: BootstrapPresentation

    var body: some View {
        if presentation.isRunning {
            Text(presentation.percentText)
                .font(.system(size: 13, weight: .semibold, design: .rounded))
                .foregroundStyle(presentation.tint)
                .monospacedDigit()
                .lineLimit(1)
                .accessibilityLabel(presentation.statusAccessibilityLabel)
        } else {
            Image(systemName: presentation.symbolName)
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(presentation.tint)
                .accessibilityLabel(presentation.statusAccessibilityLabel)
        }
    }
}

private struct BootstrapExpandedTrailing: View {
    let presentation: BootstrapPresentation

    var body: some View {
        if presentation.isRunning {
            Text(presentation.percentText)
                .font(.system(size: 15, weight: .bold, design: .rounded))
                .foregroundStyle(presentation.tint)
                .monospacedDigit()
                .lineLimit(1)
                .accessibilityLabel(presentation.statusAccessibilityLabel)
        } else {
            Image(systemName: presentation.symbolName)
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(presentation.tint)
                .accessibilityLabel(presentation.statusAccessibilityLabel)
        }
    }
}

private struct BootstrapExpandedBottom: View {
    let presentation: BootstrapPresentation

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(presentation.message)
                .font(.system(size: 13, weight: .medium, design: .rounded))
                .foregroundStyle(.primary)
                .lineLimit(2)
                .truncationMode(.tail)
                .multilineTextAlignment(.leading)
                .frame(maxWidth: .infinity, alignment: .leading)
            BootstrapProgressBar(presentation: presentation)
        }
        .padding(.horizontal, 4)
        .padding(.bottom, 2)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(presentation.accessibilitySummary)
    }
}

private struct BootstrapLockScreenView: View {
    let context: ActivityViewContext<BootstrapActivityAttributes>

    var body: some View {
        let presentation = BootstrapPresentation(
            state: context.state,
            startedAt: context.attributes.startedAt
        )
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                BootstrapStatusGlyph(presentation: presentation, size: 15)
                    .frame(width: 24, height: 24)
                    .background(
                        presentation.tint.opacity(0.16),
                        in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                    )
                Text("anix bootstrap")
                    .font(.system(size: 12, weight: .semibold, design: .rounded))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if presentation.isRunning {
                    Text(presentation.percentText)
                        .font(.system(size: 13, weight: .bold, design: .rounded))
                        .foregroundStyle(presentation.tint)
                        .monospacedDigit()
                        .lineLimit(1)
                } else {
                    Text(presentation.statusWord)
                        .font(.system(size: 12, weight: .semibold, design: .rounded))
                        .foregroundStyle(presentation.tint)
                        .lineLimit(1)
                }
            }
            Text(presentation.message)
                .font(.system(size: 15, weight: .semibold, design: .rounded))
                .foregroundStyle(.primary)
                .lineLimit(2)
                .truncationMode(.tail)
                .multilineTextAlignment(.leading)
                .frame(maxWidth: .infinity, alignment: .leading)
            BootstrapProgressBar(presentation: presentation)
            HStack(spacing: 4) {
                Image(systemName: "clock")
                    .font(.system(size: 10, weight: .semibold))
                    .accessibilityHidden(true)
                Text("Elapsed")
                Text("·")
                Text(presentation.startedAt, style: .relative)
            }
            .font(.system(size: 11, weight: .medium, design: .rounded))
            .foregroundStyle(.secondary)
            .lineLimit(1)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(presentation.accessibilitySummary)
        .activityBackgroundTint(presentation.tint.opacity(0.14))
    }
}
