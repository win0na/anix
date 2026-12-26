import Foundation

/// Why a host name was rejected.
public enum HostNameError: LocalizedError, Equatable, Sendable {
    case empty
    case tooLong
    case invalidFormat
    case reserved

    public var errorDescription: String? {
        switch self {
        case .empty:
            "Enter a host name."
        case .tooLong:
            "Host names are at most 32 characters."
        case .invalidFormat:
            "Use a lowercase a followed by letters, digits, or hyphens, with no trailing hyphen."
        case .reserved:
            "The name anix is reserved for the app and project."
        }
    }
}

/// Validation for inventory host names.
///
/// The rules match the inventory schema: `^a[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$`,
/// at most 32 characters, and `anix` is reserved.
public enum HostName {
    public static let maximumLength = 32
    public static let reserved = "anix"

    private static let pattern = "^a[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$"

    public static func validate(_ name: String) throws {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { throw HostNameError.empty }
        guard trimmed.count <= maximumLength else { throw HostNameError.tooLong }
        guard trimmed.range(of: pattern, options: .regularExpression) != nil else {
            throw HostNameError.invalidFormat
        }
        guard trimmed != reserved else { throw HostNameError.reserved }
    }

    public static func isValid(_ name: String) -> Bool {
        do {
            try validate(name)
            return true
        } catch {
            return false
        }
    }
}
