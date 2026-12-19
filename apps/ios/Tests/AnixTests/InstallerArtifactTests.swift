#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@Suite("Installer artifact verification")
struct InstallerArtifactTests {
    private let payload = Data("anix-installer-fixture".utf8)
    private let digest = InstallerVerifier.sha256Hex(of: Data("anix-installer-fixture".utf8))

    private func artifact(
        name: String = "anix-installer.sh",
        version: String = "1.0.1",
        sha256: String? = nil,
        sizeBytes: Int64? = nil,
        url: URL = URL(string: "https://github.com/win0na/anix/releases/download/v1.0.1/anix-installer.sh")!
    ) -> InstallerArtifact {
        InstallerArtifact(
            name: name,
            version: version,
            sha256: sha256 ?? digest,
            sizeBytes: sizeBytes ?? Int64(payload.count),
            sourceURL: url
        )
    }

    @Test func computesKnownSHA256Digest() {
        #expect(
            InstallerVerifier.sha256Hex(of: Data("abc".utf8))
                == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        )
        #expect(InstallerVerifier.normalizeDigest(" \(digest.uppercased())\n") == digest)
    }

    @Test func acceptsAPinnedHTTPSArtifact() {
        #expect(InstallerVerifier.validate(artifact()).isEmpty)
        #expect(InstallerVerifier.verify(artifact(), data: payload).isEmpty)
    }

    @Test func rejectsMissingOrUnsafeMetadata() {
        let nameIssues = InstallerVerifier.validate(artifact(name: "../escape.sh"))
        #expect(nameIssues.contains(.invalidName))
        #expect(!InstallerVerifier.isValidDigest("not-a-digest"))
        #expect(InstallerVerifier.validate(artifact(version: " ")).contains(.invalidVersion))
        #expect(InstallerVerifier.validate(artifact(sha256: "trust-me")).contains(.invalidDigest))
        #expect(InstallerVerifier.validate(artifact(sizeBytes: 0)).contains(.invalidSize))
        #expect(
            InstallerVerifier.validate(
                artifact(url: URL(string: "http://example.com/anix.sh")!)
            ).contains(.insecureSourceURL)
        )
    }

    @Test func rejectsWrongSizeAndDigest() {
        let tampered = Data("anix-installer-TAMPERED".utf8)
        let issues = InstallerVerifier.verify(artifact(), data: tampered)
        #expect(
            issues.contains(
                .sizeMismatch(expected: Int64(payload.count), actual: Int64(tampered.count))
            )
        )
        #expect(
            issues.contains(
                .digestMismatch(
                    expected: digest,
                    actual: InstallerVerifier.sha256Hex(of: tampered)
                )
            )
        )
    }

    @Test func reportsOnlyDigestWhenSizeMatches() {
        let sameSize = Data("anix-installer-fixturX".utf8)
        #expect(sameSize.count == payload.count)
        let issues = InstallerVerifier.verify(artifact(), data: sameSize)
        #expect(!issues.contains { if case .sizeMismatch = $0 { true } else { false } })
        #expect(issues.contains { if case .digestMismatch = $0 { true } else { false } })
    }

    @Test func invalidMetadataShortCircuitsDownloadVerification() {
        let invalid = artifact(sha256: "bad", sizeBytes: 0)
        let issues = InstallerVerifier.verify(invalid, data: Data())
        #expect(issues.contains(.invalidDigest))
        #expect(issues.contains(.invalidSize))
        #expect(!issues.contains { if case .sizeMismatch = $0 { true } else { false } })
        #expect(!issues.contains { if case .digestMismatch = $0 { true } else { false } })
    }

    @Test func issueMessagesAreSpecific() {
        #expect(!InstallerVerificationIssue.sizeMismatch(expected: 10, actual: 4).message.isEmpty)
        #expect(
            !InstallerVerificationIssue.digestMismatch(expected: "a", actual: "b").message.isEmpty
        )
    }
}
#endif
