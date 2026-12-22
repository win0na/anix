import Foundation
import Observation

/// A foreground navigation request from App Intents or other system entry
/// points. Mutating host actions never travel through this route.
public enum AppIntentRequest: Equatable, Sendable {
    case openHost(String)
    case openHosts
    case openFiles
    case openTerminal
    case openSecrets
    case openQuickSettings
    case openCommandPalette
}

public enum AppIntentRequestError: LocalizedError, Equatable, Sendable {
    case invalidHostName(String)

    public var errorDescription: String? {
        switch self {
        case .invalidHostName(let reason):
            return reason
        }
    }
}

/// Holds one pending foreground request until the desktop consumes it.
@MainActor
@Observable
public final class AppIntentRouter {
    public static let shared = AppIntentRouter()

    public private(set) var pendingRequest: AppIntentRequest?
    public private(set) var urlError: String?

    public init() {}

    public func request(_ request: AppIntentRequest) {
        pendingRequest = request
    }

    public func requestOpenHost(named rawName: String) throws {
        let normalized = rawName
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        do {
            try HostName.validate(normalized)
        } catch {
            let reason = (error as? LocalizedError)?.errorDescription
                ?? "Enter a valid host name."
            throw AppIntentRequestError.invalidHostName(reason)
        }
        request(.openHost(normalized))
    }

    @discardableResult
    public func openURL(_ url: URL) -> Bool {
        do {
            request(try AnixURLRoute.request(for: url))
            urlError = nil
            return true
        } catch {
            urlError = (error as? LocalizedError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    public func dismissURLError() {
        urlError = nil
    }

    public func consume() -> AppIntentRequest? {
        let request = pendingRequest
        pendingRequest = nil
        return request
    }
}
