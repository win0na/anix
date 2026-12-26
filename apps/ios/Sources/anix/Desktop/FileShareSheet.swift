import SwiftUI
@preconcurrency import UIKit

/// Wraps the system share sheet for exported file URLs.
///
/// The caller supplies temporary file URLs from `FileSharePayload`. When the
/// person completes or cancels the share, `onComplete` runs on the main actor
/// so the presenter can dismiss and clean up the export directory.
struct FileShareSheet: UIViewControllerRepresentable {
    let urls: [URL]
    let onComplete: @MainActor @Sendable () -> Void

    init(
        urls: [URL],
        onComplete: @escaping @MainActor @Sendable () -> Void
    ) {
        self.urls = urls
        self.onComplete = onComplete
    }

    func makeUIViewController(context: Context) -> UIActivityViewController {
        let controller = UIActivityViewController(
            activityItems: urls,
            applicationActivities: nil
        )
        controller.view.accessibilityIdentifier = "files-share-sheet"
        let completion = onComplete
        controller.completionWithItemsHandler = { _, _, _, _ in
            Task { @MainActor in
                completion()
            }
        }
        return controller
    }

    func updateUIViewController(
        _ uiViewController: UIActivityViewController,
        context: Context
    ) {}
}
