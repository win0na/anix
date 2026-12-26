#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@Suite("Account defaults")
struct AccountDefaultsTests {
    private let base = Date(timeIntervalSince1970: 1_800_000_000)

    private func entry(
        _ value: AccountDefaultValue,
        offset: TimeInterval = 0
    ) -> AccountDefaultsEntry {
        AccountDefaultsEntry(value: value, updatedAt: base.addingTimeInterval(offset))
    }

    @Test func withoutEntitlementDefaultsStayLocal() throws {
        #expect(
            AccountDefaultsSync.availability(iCloudEntitled: false)
                == .localOnly(reason: "iCloud is unavailable for this build, so account defaults stay local.")
        )
        #expect(AccountDefaultsSync.availability(iCloudEntitled: true).isAvailable)

        let local = AccountDefaultsDocument(entries: ["linuxLogin": entry(.string("local"))])
        let remote = AccountDefaultsDocument(entries: ["linuxLogin": entry(.string("remote"), offset: 60)])
        let result = try AccountDefaultsSync.reconcile(
            local: local,
            remote: remote,
            iCloudEntitled: false
        )

        #expect(!result.didSync)
        #expect(result.document == local)
        #expect(result.conflictCopyKeys.isEmpty)
    }

    @Test func mergingKeepsDisjointKeys() throws {
        let local = AccountDefaultsDocument(entries: [
            "linuxLogin": entry(.string("wi")),
            "modules": entry(.strings(["desktop"])),
        ])
        let remote = AccountDefaultsDocument(entries: [
            "macLogin": entry(.string("mac")),
            "tailscale": entry(.bool(true)),
        ])

        let result = try AccountDefaultsSync.reconcile(
            local: local,
            remote: remote,
            iCloudEntitled: true
        )

        #expect(result.didSync)
        #expect(result.conflictCopyKeys.isEmpty)
        #expect(result.document.value(for: .linuxLogin) == .string("wi"))
        #expect(result.document.value(for: .modules) == .strings(["desktop"]))
        #expect(result.document.value(for: .macLogin) == .string("mac"))
        #expect(result.document.value(for: .tailscale) == .bool(true))
    }

    @Test func newerRemoteWinsAndLocalIsPreservedAsAConflictCopy() throws {
        let local = AccountDefaultsDocument(entries: [
            "projectsDir": entry(.string("~/src"), offset: 0),
            "timeZone": entry(.string("UTC"), offset: 50),
        ])
        let remote = AccountDefaultsDocument(entries: [
            "projectsDir": entry(.string("~/work"), offset: 30),
            "timeZone": entry(.string("Europe/London"), offset: 10),
        ])

        let result = try AccountDefaultsSync.merge(local: local, remote: remote)

        #expect(result.document.value(for: .projectsDir) == .string("~/work"))
        #expect(result.document.value(for: .timeZone) == .string("UTC"))
        #expect(result.conflictCopyKeys == ["projectsDir (conflicted copy)", "timeZone (conflicted copy)"])
        #expect(
            result.document.entries["projectsDir (conflicted copy)"]?.value == .string("~/src")
        )
        #expect(
            result.document.entries["timeZone (conflicted copy)"]?.value == .string("Europe/London")
        )
    }

    @Test func equalTimestampsKeepRemoteAndCopyLocal() throws {
        let local = AccountDefaultsDocument(entries: [
            "cache": entry(.string("local-cache"), offset: 10),
        ])
        let remote = AccountDefaultsDocument(entries: [
            "cache": entry(.string("remote-cache"), offset: 10),
        ])

        let result = try AccountDefaultsSync.merge(local: local, remote: remote)

        #expect(result.document.value(for: .cache) == .string("remote-cache"))
        #expect(result.conflictCopyKeys == ["cache (conflicted copy)"])
        #expect(result.document.entries["cache (conflicted copy)"]?.value == .string("local-cache"))
    }

    @Test func identicalValuesKeepTheNewerTimestampWithoutAConflictCopy() throws {
        let local = AccountDefaultsDocument(entries: [
            "modules": entry(.strings(["desktop", "dev"]), offset: 5),
        ])
        let remote = AccountDefaultsDocument(entries: [
            "modules": entry(.strings(["desktop", "dev"]), offset: 25),
        ])

        let result = try AccountDefaultsSync.merge(local: local, remote: remote)

        #expect(result.conflictCopyKeys.isEmpty)
        #expect(result.document.entries["modules"]?.updatedAt == base.addingTimeInterval(25))
    }

    @Test func existingConflictCopyGetsTheNextSuffix() throws {
        let local = AccountDefaultsDocument(entries: [
            "linuxLogin": entry(.string("old"), offset: 0),
        ])
        let remote = AccountDefaultsDocument(entries: [
            "linuxLogin": entry(.string("new"), offset: 30),
            "linuxLogin (conflicted copy)": entry(.string("already here"), offset: 40),
        ])

        let result = try AccountDefaultsSync.merge(local: local, remote: remote)

        #expect(result.document.value(for: .linuxLogin) == .string("new"))
        #expect(result.conflictCopyKeys == ["linuxLogin (conflicted copy 2)"])
        #expect(
            result.document.entries["linuxLogin (conflicted copy 2)"]?.value == .string("old")
        )
        #expect(
            result.document.entries["linuxLogin (conflicted copy)"]?.value == .string("already here")
        )
    }

    @Test func schemaVersionsAreValidatedBeforeApply() throws {
        let valid = AccountDefaultsDocument()
        let zero = AccountDefaultsDocument(schemaVersion: 0)
        let future = AccountDefaultsDocument(schemaVersion: 2)

        #expect(throws: AccountDefaultsError.invalidSchemaVersion(source: "local", version: 0)) {
            _ = try AccountDefaultsSync.reconcile(local: zero, remote: valid, iCloudEntitled: true)
        }
        #expect(
            throws: AccountDefaultsError.unsupportedSchema(
                source: "remote",
                version: 2,
                supported: 1
            )
        ) {
            _ = try AccountDefaultsSync.reconcile(local: valid, remote: future, iCloudEntitled: true)
        }
        #expect(throws: AccountDefaultsError.unsupportedSchema(source: "local", version: 2, supported: 1)) {
            _ = try AccountDefaultsSync.reconcile(local: future, remote: valid, iCloudEntitled: false)
        }
    }

    @Test func entriesRoundTripThroughJSON() throws {
        var document = AccountDefaultsDocument()
        document.set(.string("wi"), for: .linuxLogin, at: base)
        document.set(.stringMap(["home": "secrets/aphone.yaml"]), for: .secretReferences, at: base)
        document.set(.strings(["desktop", "dev"]), for: .remoteBuilders, at: base)

        let data = try JSONEncoder().encode(document)
        let decoded = try JSONDecoder().decode(AccountDefaultsDocument.self, from: data)

        #expect(decoded == document)
        #expect(decoded.value(for: .secretReferences) == .stringMap(["home": "secrets/aphone.yaml"]))
    }
}
#endif
