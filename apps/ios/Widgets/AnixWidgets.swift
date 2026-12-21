import Foundation
import SwiftUI
import UIKit
import WidgetKit

@main
struct AnixWidgets: WidgetBundle {
    var body: some Widget {
        AnixStatusWidget()
        AnixBootstrapLiveActivity()
    }
}

struct AnixStatusWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: WidgetSnapshot.widgetKind, provider: AnixTimelineProvider()) { entry in
            AnixStatusWidgetEntryView(entry: entry)
        }
        .configurationDisplayName("anix Status")
        .description("Runtime state, online hosts, and active workspace for anix.")
        .supportedFamilies([.systemSmall, .systemMedium])
        .contentMarginsDisabled()
    }
}

struct AnixTimelineEntry: TimelineEntry, Sendable {
    let date: Date
    let snapshot: WidgetSnapshot?

    nonisolated init(date: Date, snapshot: WidgetSnapshot?) {
        self.date = date
        self.snapshot = snapshot
    }
}

struct AnixTimelineProvider: TimelineProvider {
    nonisolated func placeholder(in context: Context) -> AnixTimelineEntry {
        AnixTimelineEntry(date: Date(), snapshot: AnixWidgetSample.snapshot())
    }

    nonisolated func getSnapshot(in context: Context, completion: @escaping (AnixTimelineEntry) -> Void) {
        let now = Date()
        let snapshot: WidgetSnapshot?
        if context.isPreview {
            snapshot = AnixWidgetSample.snapshot(generatedAt: now)
        } else {
            snapshot = WidgetSnapshotStore().load()
        }
        completion(AnixTimelineEntry(date: now, snapshot: snapshot))
    }

    nonisolated func getTimeline(in context: Context, completion: @escaping (Timeline<AnixTimelineEntry>) -> Void) {
        let now = Date()
        let entry = AnixTimelineEntry(date: now, snapshot: WidgetSnapshotStore().load())
        let refreshDate = now.addingTimeInterval(AnixWidgetTiming.refreshInterval)
        completion(Timeline(entries: [entry], policy: .after(refreshDate)))
    }
}

private enum AnixWidgetTiming {
    static let refreshInterval: TimeInterval = 15 * 60
    static let staleInterval: TimeInterval = 15 * 60
}

private enum AnixWidgetSample {
    nonisolated static func snapshot(generatedAt: Date = Date()) -> WidgetSnapshot {
        WidgetSnapshot(
            generatedAt: generatedAt,
            hostCount: 4,
            onlineHostCount: 3,
            runtimeStateName: "Running",
            activeRepositoryName: "anix",
            activeWorkspaceName: "ios"
        )
    }
}

struct AnixStatusWidgetEntryView: View {
    @Environment(\.widgetFamily) private var family

    let entry: AnixTimelineEntry

    var body: some View {
        Group {
            if let snapshot = entry.snapshot, !snapshot.isEmpty {
                switch family {
                case .systemMedium:
                    MediumStatusView(snapshot: snapshot, referenceDate: entry.date)
                default:
                    SmallStatusView(snapshot: snapshot, referenceDate: entry.date)
                }
            } else {
                EmptyStatusView()
            }
        }
        .containerBackground(for: .widget) {
            WidgetBackground(tint: backgroundTint)
        }
    }

    private var backgroundTint: Color {
        guard let snapshot = entry.snapshot else { return .accentColor }
        return StatusPresentation(snapshot: snapshot).tint
    }
}

private struct StatusPresentation {
    let runtimeStateName: String
    let tint: Color
    let onlineHosts: Int
    let totalHosts: Int

    init(snapshot: WidgetSnapshot) {
        let trimmedName = snapshot.runtimeStateName.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedName = trimmedName.isEmpty ? "Unknown" : trimmedName
        runtimeStateName = resolvedName
        tint = anixStatusTint(for: resolvedName)
        let total = max(0, snapshot.hostCount)
        totalHosts = total
        onlineHosts = min(max(0, snapshot.onlineHostCount), total)
    }
}

private func anixStatusTint(for stateName: String) -> Color {
    let normalized = stateName.lowercased()
    if normalized.contains("fail")
        || normalized.contains("error")
        || normalized.contains("crash")
        || normalized.contains("unhealthy") {
        return .red
    }
    if normalized.contains("stop")
        || normalized.contains("halt")
        || normalized.contains("inactive")
        || normalized.contains("offline") {
        return .gray
    }
    if normalized.contains("start")
        || normalized.contains("boot")
        || normalized.contains("pending")
        || normalized.contains("restart")
        || normalized.contains("degrad")
        || normalized.contains("warn")
        || normalized.contains("update")
        || normalized.contains("updating") {
        return .orange
    }
    if normalized.contains("run")
        || normalized.contains("active")
        || normalized.contains("online")
        || normalized.contains("ready")
        || normalized.contains("healthy")
        || normalized.contains("up") {
        return .green
    }
    return .accentColor
}

private func anixNonEmpty(_ value: String?) -> String? {
    guard let value else { return nil }
    let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? nil : trimmed
}

private func anixAccessibilitySummary(
    snapshot: WidgetSnapshot,
    referenceDate: Date,
    includesContext: Bool
) -> String {
    let presentation = StatusPresentation(snapshot: snapshot)
    var parts: [String] = [
        "anix status",
        "Runtime \(presentation.runtimeStateName)"
    ]
    if presentation.totalHosts == 0 {
        parts.append("No hosts configured")
    } else {
        parts.append(
            "\(presentation.onlineHosts.formatted()) of \(presentation.totalHosts.formatted()) hosts online"
        )
    }
    if includesContext {
        if let repository = anixNonEmpty(snapshot.activeRepositoryName) {
            parts.append("Active repository \(repository)")
        } else {
            parts.append("No active repository")
        }
        if let workspace = anixNonEmpty(snapshot.activeWorkspaceName) {
            parts.append("Active workspace \(workspace)")
        } else {
            parts.append("No active workspace")
        }
    }
    let isStale = referenceDate.timeIntervalSince(snapshot.generatedAt) > AnixWidgetTiming.staleInterval
    parts.append(isStale ? "Status is stale" : "Status is current")
    let updatedText = snapshot.generatedAt.formatted(date: .abbreviated, time: .shortened)
    parts.append("Updated \(updatedText)")
    return parts.joined(separator: ". ")
}

private struct WidgetBackground: View {
    let tint: Color

    var body: some View {
        ZStack {
            Color(uiColor: .systemBackground)
            LinearGradient(
                colors: [
                    tint.opacity(0.30),
                    tint.opacity(0.08),
                    Color.clear
                ],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
            RadialGradient(
                colors: [tint.opacity(0.22), Color.clear],
                center: .topTrailing,
                startRadius: 2,
                endRadius: 200
            )
            LinearGradient(
                colors: [Color.white.opacity(0.12), Color.clear],
                startPoint: .top,
                endPoint: .center
            )
        }
    }
}

private struct WidgetHeader: View {
    let tint: Color
    var showsIndicator: Bool = true

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "server.rack")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(tint)
                .frame(width: 20, height: 20)
                .background(Color.primary.opacity(0.06), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .strokeBorder(Color.white.opacity(0.14), lineWidth: 0.5)
                }
                .accessibilityHidden(true)
            Text("anix")
                .font(.system(size: 12, weight: .bold, design: .rounded))
                .foregroundStyle(.secondary)
            Spacer(minLength: 0)
            if showsIndicator {
                StatusIndicator(tint: tint)
            }
        }
    }
}

private struct StatusIndicator: View {
    let tint: Color

    var body: some View {
        ZStack {
            Circle()
                .fill(tint.opacity(0.20))
                .frame(width: 22, height: 22)
            Circle()
                .strokeBorder(tint.opacity(0.45), lineWidth: 0.75)
                .frame(width: 22, height: 22)
            Circle()
                .fill(tint)
                .frame(width: 9, height: 9)
        }
        .accessibilityHidden(true)
    }
}

private struct HostsLabel: View {
    let online: Int
    let total: Int
    let fontSize: CGFloat

    var body: some View {
        if total == 0 {
            Text("No hosts yet")
                .font(.system(size: fontSize, weight: .semibold, design: .rounded))
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .minimumScaleFactor(0.6)
        } else {
            (
                Text("\(online.formatted())")
                    .fontWeight(.bold)
                    .foregroundStyle(.primary)
                + Text("/\(total.formatted()) hosts online")
                    .foregroundStyle(.secondary)
            )
            .font(.system(size: fontSize, weight: .semibold, design: .rounded))
            .lineLimit(1)
            .minimumScaleFactor(0.55)
        }
    }
}

private struct UpdatedCaption: View {
    let generatedAt: Date
    let referenceDate: Date

    private var isStale: Bool {
        referenceDate.timeIntervalSince(generatedAt) > AnixWidgetTiming.staleInterval
    }

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: isStale ? "clock.arrow.circlepath" : "clock")
                .font(.system(size: 10, weight: .semibold))
                .accessibilityHidden(true)
            if isStale {
                Text("Stale")
                Text("·")
                Text(generatedAt, style: .relative)
            } else {
                Text("Updated")
                Text("·")
                Text(generatedAt, style: .relative)
            }
        }
        .font(.system(size: 11, weight: .medium, design: .rounded))
        .foregroundStyle(isStale ? Color.orange : Color.secondary)
        .lineLimit(1)
    }
}

private struct SmallStatusView: View {
    let snapshot: WidgetSnapshot
    let referenceDate: Date

    var body: some View {
        let presentation = StatusPresentation(snapshot: snapshot)
        VStack(alignment: .leading, spacing: 0) {
            WidgetHeader(tint: presentation.tint)
            Spacer(minLength: 6)
            VStack(alignment: .leading, spacing: 2) {
                Text(presentation.runtimeStateName)
                    .font(.system(size: 25, weight: .bold, design: .rounded))
                    .foregroundStyle(.primary)
                    .lineLimit(1)
                    .minimumScaleFactor(0.55)
                HostsLabel(
                    online: presentation.onlineHosts,
                    total: presentation.totalHosts,
                    fontSize: 13
                )
            }
            Spacer(minLength: 6)
            UpdatedCaption(generatedAt: snapshot.generatedAt, referenceDate: referenceDate)
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(
            anixAccessibilitySummary(
                snapshot: snapshot,
                referenceDate: referenceDate,
                includesContext: false
            )
        )
    }
}

private struct MediumStatusView: View {
    let snapshot: WidgetSnapshot
    let referenceDate: Date

    var body: some View {
        let presentation = StatusPresentation(snapshot: snapshot)
        let repository = anixNonEmpty(snapshot.activeRepositoryName)
        let workspace = anixNonEmpty(snapshot.activeWorkspaceName)
        VStack(alignment: .leading, spacing: 8) {
            WidgetHeader(tint: presentation.tint)
            HStack(alignment: .center, spacing: 14) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("Runtime")
                        .font(.system(size: 10, weight: .semibold, design: .rounded))
                        .textCase(.uppercase)
                        .tracking(0.6)
                        .foregroundStyle(.secondary)
                    Text(presentation.runtimeStateName)
                        .font(.system(size: 24, weight: .bold, design: .rounded))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .minimumScaleFactor(0.55)
                    HostsLabel(
                        online: presentation.onlineHosts,
                        total: presentation.totalHosts,
                        fontSize: 14
                    )
                    .padding(.top, 1)
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                Rectangle()
                    .fill(Color.primary.opacity(0.10))
                    .frame(width: 1, height: 56)

                VStack(alignment: .leading, spacing: 5) {
                    Text("Active context")
                        .font(.system(size: 10, weight: .semibold, design: .rounded))
                        .textCase(.uppercase)
                        .tracking(0.6)
                        .foregroundStyle(.secondary)
                    ContextRow(
                        symbolName: "shippingbox.fill",
                        value: repository,
                        fallback: "No active repository"
                    )
                    ContextRow(
                        symbolName: "square.stack.3d.up.fill",
                        value: workspace,
                        fallback: "No active workspace"
                    )
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            Spacer(minLength: 0)
            UpdatedCaption(generatedAt: snapshot.generatedAt, referenceDate: referenceDate)
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(
            anixAccessibilitySummary(
                snapshot: snapshot,
                referenceDate: referenceDate,
                includesContext: true
            )
        )
    }
}

private struct ContextRow: View {
    let symbolName: String
    let value: String?
    let fallback: String

    private var hasValue: Bool { value != nil }

    var body: some View {
        HStack(spacing: 7) {
            Image(systemName: symbolName)
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(hasValue ? Color.primary : Color.secondary)
                .frame(width: 20, height: 20)
                .background(Color.primary.opacity(0.06), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .strokeBorder(Color.white.opacity(0.14), lineWidth: 0.5)
                }
                .accessibilityHidden(true)
            Text(value ?? fallback)
                .font(.system(size: 12, weight: .semibold, design: .rounded))
                .foregroundStyle(hasValue ? Color.primary : Color.secondary)
                .lineLimit(1)
                .minimumScaleFactor(0.65)
                .truncationMode(.middle)
        }
    }
}

private struct EmptyStatusView: View {
    @Environment(\.widgetFamily) private var family

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            WidgetHeader(tint: .secondary, showsIndicator: false)
            Spacer(minLength: 8)
            Image(systemName: "bolt.horizontal.circle")
                .font(.system(size: 24, weight: .semibold))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text("Open anix to publish status")
                .font(.system(size: 16, weight: .semibold, design: .rounded))
                .foregroundStyle(.primary)
                .lineLimit(2)
                .minimumScaleFactor(0.75)
                .padding(.top, 8)
            if family == .systemMedium {
                Text("Runtime state, hosts, and active context appear here after the app refreshes.")
                    .font(.system(size: 12, weight: .regular, design: .rounded))
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                    .padding(.top, 4)
            }
            Spacer(minLength: 0)
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("anix status. Open anix to publish status.")
    }
}
