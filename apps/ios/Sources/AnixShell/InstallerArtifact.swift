import CryptoKit
import Foundation

/// A pinned installer download for a host onboarding flow.
public struct InstallerArtifact: Equatable, Hashable, Codable, Sendable {
    public let name: String
    public let version: String
    public let sha256: String
    public let sizeBytes: Int64
    public let sourceURL: URL

    public init(
        name: String,
        version: String,
        sha256: String,
        sizeBytes: Int64,
        sourceURL: URL
    ) {
        self.name = name
        self.version = version
        self.sha256 = sha256
        self.sizeBytes = sizeBytes
        self.sourceURL = sourceURL
    }
}

/// A reason an installer artifact or download cannot be trusted.
public enum InstallerVerificationIssue: Equatable, Hashable, Sendable {
    case invalidName
    case invalidVersion
    case invalidDigest
    case invalidSize
    case insecureSourceURL
    case sizeMismatch(expected: Int64, actual: Int64)
    case digestMismatch(expected: String, actual: String)

    public var message: String {
        switch self {
        case .invalidName:
            return "The installer name must be a plain file name."
        case .invalidVersion:
            return "The installer version is missing."
        case .invalidDigest:
            return "The pinned installer digest must be a SHA-256 hex value."
        case .invalidSize:
            return "The pinned installer size must be greater than zero."
        case .insecureSourceURL:
            return "The installer source must be an HTTPS URL with a host."
        case .sizeMismatch(let expected, let actual):
            return "The installer download is \(actual) bytes; expected \(expected) bytes."
        case .digestMismatch(let expected, let actual):
            return "The installer digest \(actual) does not match the pinned \(expected)."
        }
    }
}

/// Validates pinned installer metadata and verifies downloaded bytes before
/// a host runs the installer.
public enum InstallerVerifier {
    public static func normalizeDigest(_ digest: String) -> String {
        digest
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
    }

    public static func isValidDigest(_ digest: String) -> Bool {
        let normalized = normalizeDigest(digest)
        return normalized.count == 64 && normalized.allSatisfy { $0.isHexDigit }
    }

    public static func sha256Hex(of data: Data) -> String {
        SHA256.hash(data: data)
            .map { String(format: "%02x", $0) }
            .joined()
    }

    public static func validate(_ artifact: InstallerArtifact) -> [InstallerVerificationIssue] {
        var issues: [InstallerVerificationIssue] = []

        let name = artifact.name.trimmingCharacters(in: .whitespacesAndNewlines)
        if name.isEmpty
            || name == "."
            || name == ".."
            || name.contains("/")
            || name.contains("\\")
            || name.contains("\0")
        {
            issues.append(.invalidName)
        }

        if artifact.version.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            issues.append(.invalidVersion)
        }

        if !isValidDigest(artifact.sha256) {
            issues.append(.invalidDigest)
        }

        if artifact.sizeBytes <= 0 {
            issues.append(.invalidSize)
        }

        if artifact.sourceURL.scheme?.lowercased() != "https"
            || (artifact.sourceURL.host?.isEmpty ?? true)
        {
            issues.append(.insecureSourceURL)
        }

        return issues
    }

    public static func verify(
        _ artifact: InstallerArtifact,
        data: Data
    ) -> [InstallerVerificationIssue] {
        var issues = validate(artifact)
        guard issues.isEmpty else { return issues }

        let actualSize = Int64(data.count)
        if actualSize != artifact.sizeBytes {
            issues.append(.sizeMismatch(expected: artifact.sizeBytes, actual: actualSize))
        }

        let expected = normalizeDigest(artifact.sha256)
        let actual = sha256Hex(of: data)
        if actual != expected {
            issues.append(.digestMismatch(expected: expected, actual: actual))
        }

        return issues
    }
}
