import Foundation

/// Stable scene identifiers.
///
/// Scene restoration keys off these strings plus the `GuestWindowID` value of
/// each guest scene, so they must never change across releases.
///
/// iPadOS owns scene placement, Stage Manager, Split View, and visibility. The
/// app opens and activates the scenes of the selected workspace and requests
/// dismissal of the others; it does not promise OS-level hiding, and Stage
/// Manager can keep residual system chrome visible. Inactive workspace content
/// is marked inactive in the model whether or not dismissal succeeds.
///
/// SwiftUI's `scenePhase` reflects the underlying `UIScene` activation state.
/// The app-level model aggregates every connected scene, so the runtime is
/// checkpointed and guest file locks are released only when all of them are in
/// the background. Direct `UISceneDelegate` hooks arrive with the `anix-ios`
/// runtime bridge.
enum SceneID {
    /// The desktop scene that owns the top panel, dock, and workspaces.
    static let desktop = "desktop"

    /// The scene group for guest app windows, keyed by `GuestWindowID`.
    static let guestWindow = "guest-window"
}
