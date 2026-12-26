import Foundation
import Testing
@testable import AnixCore

@Suite("Anix bootstrap installer")
struct AnixBootstrapInstallerTests {
    @Test func successStatusIsNotAnError() throws {
        #expect(AnixBootstrapInstallError.from(status: 0) == nil)
        try AnixBootstrapInstallError.check(0)
    }

    @Test func statusCodesMapToInstallerErrors() {
        #expect(AnixBootstrapInstallError.from(status: 3) == .invalidInput)
        #expect(AnixBootstrapInstallError.from(status: 14) == .manifestInvalid)
        #expect(AnixBootstrapInstallError.from(status: 15) == .archiveInvalid)
        #expect(AnixBootstrapInstallError.from(status: 16) == .noSpace)
        #expect(AnixBootstrapInstallError.from(status: 17) == .versionConflict)
        #expect(AnixBootstrapInstallError.from(status: 18) == .ioFailure)
    }

    @Test func unknownStatusesCarryTheirCode() {
        #expect(AnixBootstrapInstallError.from(status: 42) == .unexpectedStatus(42))
        #expect(AnixBootstrapInstallError.from(status: -1) == .unexpectedStatus(-1))
    }

    @Test func mappedErrorsUseDocumentedMessages() {
        #expect(
            AnixBootstrapInstallError.unavailable.errorDescription
                == "The bootstrap installer is not linked in this build."
        )
        #expect(
            AnixBootstrapInstallError.abiMismatch(expected: 4, found: 3).errorDescription
                == "The bootstrap ABI version 3 does not match the app's 4."
        )
        #expect(
            AnixBootstrapInstallError.invalidInput.errorDescription
                == "The bootstrap installer rejected the install inputs."
        )
        #expect(
            AnixBootstrapInstallError.manifestInvalid.errorDescription
                == "The bootstrap manifest is invalid."
        )
        #expect(
            AnixBootstrapInstallError.archiveInvalid.errorDescription
                == "The bootstrap archive is invalid or does not match the manifest."
        )
        #expect(
            AnixBootstrapInstallError.noSpace.errorDescription
                == "There is not enough free space to install the bootstrap."
        )
        #expect(
            AnixBootstrapInstallError.versionConflict.errorDescription
                == "The bootstrap version conflicts with an existing installation."
        )
        #expect(
            AnixBootstrapInstallError.ioFailure.errorDescription
                == "The bootstrap installer could not read or write files."
        )
        #expect(
            AnixBootstrapInstallError.unexpectedStatus(42).errorDescription
                == "The bootstrap installer failed with status 42."
        )
    }

    @Test func checkThrowsMappedError() {
        #expect(throws: AnixBootstrapInstallError.archiveInvalid) {
            try AnixBootstrapInstallError.check(15)
        }
        #expect(throws: AnixBootstrapInstallError.unexpectedStatus(42)) {
            try AnixBootstrapInstallError.check(42)
        }
    }

    @Test func reserveBytesIsSixtyFourMebibytes() {
        #expect(AnixBootstrapInstaller.reserveBytes == 64 * 1024 * 1024)
    }

    // `ANIX_IOS_FFI` is set on the AnixCore target. Xcode's iOS test bundle
    // links that framework, while `swift test` on macOS excludes the C shim.
#if ANIX_IOS_FFI || os(iOS)
    @Test func emptyInputThrowsInvalidInput() {
        let root = URL(
            fileURLWithPath: "/tmp/anix-bootstrap-installer-test",
            isDirectory: true
        )
        #expect(throws: AnixBootstrapInstallError.invalidInput) {
            try AnixBootstrapInstaller.install(
                rootURL: root,
                manifestJSON: Data(),
                archiveGzip: Data([0x1f, 0x8b])
            )
        }
        #expect(throws: AnixBootstrapInstallError.invalidInput) {
            try AnixBootstrapInstaller.install(
                rootURL: root,
                manifestJSON: Data("{}".utf8),
                archiveGzip: Data()
            )
        }
    }
#else
    @Test func installThrowsUnavailableWithoutFFI() {
        let root = URL(
            fileURLWithPath: "/tmp/anix-bootstrap-installer-test",
            isDirectory: true
        )
        #expect(throws: AnixBootstrapInstallError.unavailable) {
            try AnixBootstrapInstaller.install(
                rootURL: root,
                manifestJSON: Data("{}".utf8),
                archiveGzip: Data([0x1f, 0x8b])
            )
        }
    }
#endif
}
