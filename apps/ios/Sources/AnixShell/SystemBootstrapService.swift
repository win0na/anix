import AnixCore
import Foundation

/// Installs the embedded bootstrap userland through the `anix-ios` FFI.
///
/// The service reads the embedded manifest and archive from the app bundle,
/// runs the structural preflight, and hands both to the native bootstrap
/// installer on a background task. The native installer decompresses the
/// archive, verifies it against the manifest, extracts it into a versioned
/// directory, and switches the active pointer atomically. Progress messages
/// stay generic and never include filesystem paths or secrets.
public struct SystemBootstrapService: BootstrapServicing {
    public let rootURL: URL
    public let bundleURL: URL?

    public init(
        rootURL: URL = AnixRuntimePaths.applicationSupportRoot(),
        bundle: Bundle = .main
    ) {
        self.rootURL = rootURL
        self.bundleURL = bundle.bundleURL
    }

    public func run(progress: @escaping @Sendable (BootstrapProgress) async -> Void) async throws {
        let bundle = bundleURL.flatMap { Bundle(url: $0) } ?? .main
        let root = rootURL

        await progress(
            BootstrapProgress(fraction: 0.05, message: "Verifying embedded bootstrap")
        )
        let resources: BootstrapResources
        do {
            resources = try BootstrapResources.load(bundle: bundle)
        } catch {
            throw Self.serviceError(from: error)
        }

        let manifestData = resources.manifestData
        let archive = resources.archive
        await progress(
            BootstrapProgress(fraction: 0.2, message: "Unpacking guest userland")
        )
        do {
            try await Task.detached(priority: .userInitiated) {
                try AnixBootstrapInstaller.install(
                    rootURL: root,
                    manifestJSON: manifestData,
                    archiveGzip: archive
                )
            }.value
        } catch {
            throw Self.serviceError(from: error)
        }

        await progress(
            BootstrapProgress(fraction: 0.9, message: "Activating guest runtime")
        )
        await progress(BootstrapProgress(fraction: 1.0, message: "Ready"))
    }

    private static func serviceError(from error: any Error) -> AnixServiceError {
        if let serviceError = error as? AnixServiceError {
            return serviceError
        }
        if let localized = error as? any LocalizedError,
            let description = localized.errorDescription,
            !description.isEmpty
        {
            return AnixServiceError(description)
        }
        return AnixServiceError(error.localizedDescription)
    }
}
