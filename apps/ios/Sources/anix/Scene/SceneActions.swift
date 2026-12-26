import AnixShell
import SwiftUI

/// Applies workspace scene requests with the environment's window actions.
@MainActor
struct SceneActions {
    let openWindow: OpenWindowAction
    let dismissWindow: DismissWindowAction

    func open(_ window: GuestWindowID) {
        openWindow(id: SceneID.guestWindow, value: window)
    }

    func apply(_ activation: SceneActivation) {
        for window in activation.open {
            open(window)
        }
        for window in activation.dismiss {
            dismissWindow(id: SceneID.guestWindow, value: window)
        }
    }
}
