import Foundation

public enum AnixURLRouteError: LocalizedError, Equatable, Sendable {
    case invalidScheme
    case missingAction
    case unsupportedAction(String)
    case unexpectedComponents

    public var errorDescription: String? {
        switch self {
        case .invalidScheme:
            return "anix links must use the anix:// scheme."
        case .missingAction:
            return "The link is missing an action."
        case .unsupportedAction(let action):
            return "The link action \"\(action)\" is not supported."
        case .unexpectedComponents:
            return "The link has unexpected path or query components."
        }
    }
}

/// Maps strict `anix://` links onto foreground-only app requests.
///
/// Links cannot carry credentials, queries, fragments, or mutating actions;
/// host links validate the host name before the host manager resolves it.
public enum AnixURLRoute {
    public static let scheme = "anix"

    public static func request(for url: URL) throws -> AppIntentRequest {
        guard let components = URLComponents(
            url: url,
            resolvingAgainstBaseURL: false
        ) else {
            throw AnixURLRouteError.invalidScheme
        }
        guard components.scheme?.lowercased() == scheme else {
            throw AnixURLRouteError.invalidScheme
        }
        guard components.user == nil,
              components.password == nil,
              components.port == nil,
              components.query == nil,
              components.fragment == nil else {
            throw AnixURLRouteError.unexpectedComponents
        }
        guard let rawAction = components.host?.lowercased(), !rawAction.isEmpty else {
            throw AnixURLRouteError.missingAction
        }
        let pathParts = components.path
            .split(separator: "/", omittingEmptySubsequences: true)
            .map(String.init)

        switch rawAction {
        case "hosts":
            guard pathParts.isEmpty else { throw AnixURLRouteError.unexpectedComponents }
            return .openHosts
        case "host":
            guard pathParts.count == 1 else { throw AnixURLRouteError.unexpectedComponents }
            let normalized = pathParts[0]
                .trimmingCharacters(in: .whitespacesAndNewlines)
                .lowercased()
            try HostName.validate(normalized)
            return .openHost(normalized)
        case "files":
            guard pathParts.isEmpty else { throw AnixURLRouteError.unexpectedComponents }
            return .openFiles
        case "terminal":
            guard pathParts.isEmpty else { throw AnixURLRouteError.unexpectedComponents }
            return .openTerminal
        case "secrets":
            guard pathParts.isEmpty else { throw AnixURLRouteError.unexpectedComponents }
            return .openSecrets
        case "quick-settings":
            guard pathParts.isEmpty else { throw AnixURLRouteError.unexpectedComponents }
            return .openQuickSettings
        case "command-palette":
            guard pathParts.isEmpty else { throw AnixURLRouteError.unexpectedComponents }
            return .openCommandPalette
        default:
            throw AnixURLRouteError.unsupportedAction(rawAction)
        }
    }
}
