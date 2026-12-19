import AnixShell
import SwiftUI

extension AppLifecyclePhase {
    /// Maps SwiftUI's scene phase onto the scene-agnostic model value.
    init(_ phase: ScenePhase) {
        switch phase {
        case .active:
            self = .active
        case .inactive:
            self = .inactive
        case .background:
            self = .background
        @unknown default:
            self = .inactive
        }
    }
}
