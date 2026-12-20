import Foundation

/// A compact summary of the app state shown by the status widget.
///
/// The app writes this value into the shared app group after meaningful state
/// changes, and the widget extension reads it when WidgetKit reloads the
/// timeline. The type stays independent of `AnixShell` and UIKit so both
/// targets can compile the same source file.
public struct WidgetSnapshot: Codable, Equatable, Sendable {
    public let generatedAt: Date
    public let hostCount: Int
    public let onlineHostCount: Int
    public let runtimeStateName: String
    public let activeRepositoryName: String?
    public let activeWorkspaceName: String?

    /// The WidgetKit kind shared by the app and the widget extension.
    public static let widgetKind = "moe.winona.anix.status"

    /// The app group that carries the snapshot between the app and widget.
    public static let appGroupIdentifier = "group.moe.winona.anix"

    /// A placeholder snapshot with no hosts, runtime, repository, or workspace.
    public static let empty = WidgetSnapshot(
        generatedAt: Date(timeIntervalSince1970: 0),
        hostCount: 0,
        onlineHostCount: 0,
        runtimeStateName: "",
        activeRepositoryName: nil,
        activeWorkspaceName: nil
    )

    public init(
        generatedAt: Date,
        hostCount: Int,
        onlineHostCount: Int,
        runtimeStateName: String,
        activeRepositoryName: String?,
        activeWorkspaceName: String?
    ) {
        self.generatedAt = generatedAt
        self.hostCount = hostCount
        self.onlineHostCount = onlineHostCount
        self.runtimeStateName = runtimeStateName
        self.activeRepositoryName = activeRepositoryName
        self.activeWorkspaceName = activeWorkspaceName
    }

    /// Whether the snapshot carries no host, runtime, repository, or workspace
    /// summary yet.
    public var isEmpty: Bool {
        hostCount == 0
            && onlineHostCount == 0
            && runtimeStateName.isEmpty
            && activeRepositoryName == nil
            && activeWorkspaceName == nil
    }
}

/// Persists the latest widget snapshot for the widget extension.
public protocol WidgetSnapshotStoring: Sendable {
    func save(_ snapshot: WidgetSnapshot) throws
    func load() -> WidgetSnapshot?
}

/// Stores the widget snapshot as JSON in the shared app group defaults.
///
/// When the app group suite is unavailable, the store falls back to standard
/// defaults instead of failing. Decode failures return nil so a corrupt entry
/// never crashes the app or the widget extension.
public struct WidgetSnapshotStore: WidgetSnapshotStoring {
    /// The defaults key holding the encoded snapshot.
    public static let storageKey = "widgetSnapshot"

    private let suiteName: String

    public init(suiteName: String = WidgetSnapshot.appGroupIdentifier) {
        self.suiteName = suiteName
    }

    public func save(_ snapshot: WidgetSnapshot) throws {
        let data = try JSONEncoder().encode(snapshot)
        let defaults = UserDefaults(suiteName: suiteName) ?? .standard
        defaults.set(data, forKey: Self.storageKey)
    }

    public func load() -> WidgetSnapshot? {
        let defaults = UserDefaults(suiteName: suiteName) ?? .standard
        guard let data = defaults.data(forKey: Self.storageKey) else { return nil }
        return try? JSONDecoder().decode(WidgetSnapshot.self, from: data)
    }
}
