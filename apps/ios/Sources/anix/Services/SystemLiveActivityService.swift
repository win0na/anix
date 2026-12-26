@preconcurrency import ActivityKit
import AnixShell
import Foundation

/// Publishes bootstrap progress through an ActivityKit Live Activity.
@MainActor
final class SystemLiveActivityService: LiveActivityServicing {
    private static let staleInterval: TimeInterval = 15 * 60

    nonisolated(unsafe) private var activity: Activity<BootstrapActivityAttributes>?
    private var isStarting = false

    func start(startedAt: Date, state: BootstrapActivityState) async throws {
        guard !isStarting else {
            throw AnixServiceError("A bootstrap Live Activity is already starting.")
        }
        guard ActivityAuthorizationInfo().areActivitiesEnabled else {
            throw AnixServiceError("Live Activities are disabled in Settings.")
        }
        isStarting = true
        defer { isStarting = false }

        let existingActivities = Activity<BootstrapActivityAttributes>.activities
        var endedIDs = Set<String>()
        for existing in existingActivities {
            endedIDs.insert(existing.id)
            await existing.end(nil, dismissalPolicy: .immediate)
        }
        if let current = activity, !endedIDs.contains(current.id) {
            await current.end(nil, dismissalPolicy: .immediate)
        }
        activity = nil
        do {
            activity = try Activity<BootstrapActivityAttributes>.request(
                attributes: BootstrapActivityAttributes(startedAt: startedAt),
                content: content(for: state),
                pushType: nil
            )
        } catch {
            activity = nil
            throw AnixServiceError(
                (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
            )
        }
    }

    func update(_ state: BootstrapActivityState) async {
        guard let activity else { return }
        await activity.update(content(for: state))
    }

    func end(_ state: BootstrapActivityState, keepVisibleFor seconds: TimeInterval) async {
        let target = activity
        activity = nil
        let policy: ActivityUIDismissalPolicy = seconds > 0
            ? .after(Date().addingTimeInterval(seconds))
            : .default
        var endedIDs = Set<String>()
        if let target {
            endedIDs.insert(target.id)
            await target.end(content(for: state), dismissalPolicy: policy)
        }
        for existing in Activity<BootstrapActivityAttributes>.activities
        where !endedIDs.contains(existing.id) {
            await existing.end(nil, dismissalPolicy: .immediate)
        }
    }

    private func content(
        for state: BootstrapActivityState
    ) -> ActivityContent<BootstrapActivityAttributes.ContentState> {
        ActivityContent(
            state: BootstrapActivityAttributes.ContentState(
                fraction: state.fraction,
                message: state.message,
                status: state.status
            ),
            staleDate: Date().addingTimeInterval(Self.staleInterval)
        )
    }
}
