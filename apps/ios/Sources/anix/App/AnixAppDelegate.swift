import AnixShell
import UIKit

/// Registers host background task handlers before launch completes.
final class AnixAppDelegate: NSObject, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
    ) -> Bool {
        SystemBackgroundKeepAliveService.shared.register()
        return true
    }
}
