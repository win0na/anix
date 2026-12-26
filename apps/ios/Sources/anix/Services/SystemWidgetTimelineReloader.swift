import AnixShell
import WidgetKit

/// Reloads the status widget timeline through WidgetKit.
@MainActor
final class SystemWidgetTimelineReloader: WidgetTimelineReloading {
    func reload() {
        WidgetCenter.shared.reloadTimelines(ofKind: WidgetSnapshot.widgetKind)
    }
}
