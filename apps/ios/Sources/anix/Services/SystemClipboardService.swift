import AnixShell
import UIKit

/// Bridges the explicit clipboard controls to UIPasteboard and keeps a
/// bounded in-memory history for the current app session.
@MainActor
final class SystemClipboardService: ClipboardServicing {
    private var history = ClipboardHistory()

    func entries() -> [ClipboardEntry] {
        history.entries
    }

    func clipboardText() -> String? {
        let text = UIPasteboard.general.string
        return text?.isEmpty == true ? nil : text
    }

    @discardableResult
    func writeText(
        _ text: String,
        source: ClipboardSource,
        at date: Date
    ) throws -> ClipboardEntry {
        let validated = try ClipboardPolicy.validate(text)
        UIPasteboard.general.string = validated
        return history.record(validated, source: source, at: date)
    }

    func clearClipboard() {
        UIPasteboard.general.items = []
    }

    func removeEntry(id: UUID) {
        history.remove(id: id)
    }

    func clearHistory() {
        history.removeAll()
    }
}
