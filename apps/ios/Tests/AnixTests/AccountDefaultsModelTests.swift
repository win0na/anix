#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Account defaults model")
struct AccountDefaultsModelTests {
    private let base = Date(timeIntervalSince1970: 1_800_000_000)

    private func document(
        login: String = "local",
        offset: TimeInterval = 0
    ) -> AccountDefaultsDocument {
        var document = AccountDefaultsDocument()
        document.set(
            .string(login),
            for: .linuxLogin,
            at: base.addingTimeInterval(offset)
        )
        return document
    }

    @Test func loadPublishesValidatedDocumentAndAvailability() async {
        let store = FixtureAccountDefaultsStore(
            document: document(),
            availability: .available
        )
        let model = AccountDefaultsModel(store: store, clock: FixtureClock(now: base))

        await model.load()

        #expect(model.hasLoaded)
        #expect(model.value(for: .linuxLogin) == .string("local"))
        #expect(model.availability == .available)
        #expect(!model.isDirty)
        #expect(model.errorMessage == nil)
        let count = await store.loadCount
        #expect(count == 1)
    }

    @Test func loadRejectsFutureSchemaWithoutChangingDefaults() async {
        let store = FixtureAccountDefaultsStore(
            document: AccountDefaultsDocument(schemaVersion: 2)
        )
        let model = AccountDefaultsModel(store: store)

        await model.load()

        #expect(model.errorMessage?.contains("newer than supported") == true)
        #expect(model.value(for: .linuxLogin) == nil)
        #expect(model.hasLoaded)
    }

    @Test func editingAndSavingTrackDirtyState() async {
        let store = FixtureAccountDefaultsStore(document: document(login: "first"))
        let model = AccountDefaultsModel(store: store, clock: FixtureClock(now: base))
        await model.load()

        model.set(.string("second"), for: .linuxLogin)
        #expect(model.isDirty)
        #expect(model.document.entries["linuxLogin"]?.updatedAt == base)

        let saved = await model.save()
        #expect(saved)
        #expect(!model.isDirty)
        let savedDocument = await store.currentDocument
        #expect(savedDocument.value(for: .linuxLogin) == .string("second"))

        model.clear(.linuxLogin)
        #expect(model.isDirty)
        #expect(model.value(for: .linuxLogin) == nil)
    }

    @Test func saveFailureSurfacesErrorAndKeepsDirtyState() async {
        let store = FixtureAccountDefaultsStore(
            document: document(),
            behavior: FixtureAccountDefaultsBehavior(failsSave: true)
        )
        let model = AccountDefaultsModel(store: store)
        await model.load()
        model.set(.bool(true), for: .rex)

        let saved = await model.save()

        #expect(!saved)
        #expect(model.errorMessage == "The fixture account defaults could not be saved.")
        #expect(model.isDirty)
    }

    @Test func syncMergesRemoteConflictsAndSavesMergedDocument() async {
        var remote = AccountDefaultsDocument()
        remote.set(.string("remote"), for: .linuxLogin, at: base.addingTimeInterval(60))
        remote.set(.string("UTC"), for: .timeZone, at: base)
        let store = FixtureAccountDefaultsStore(
            document: document(login: "local"),
            remote: remote,
            availability: .available
        )
        let model = AccountDefaultsModel(store: store)
        await model.load()

        let synced = await model.sync()

        #expect(synced)
        #expect(model.document.value(for: .linuxLogin) == .string("remote"))
        #expect(model.document.value(for: .timeZone) == .string("UTC"))
        #expect(
            model.document.entries["linuxLogin (conflicted copy)"]?.value
                == .string("local")
        )
        #expect(model.conflictCopyKeys == ["linuxLogin (conflicted copy)"])
        #expect(model.lastSyncResult?.didSync == true)
        #expect(!model.isDirty)
        let syncRequests = await store.syncRequests
        let saveRequests = await store.saveRequests
        #expect(syncRequests.count == 1)
        #expect(saveRequests.count == 1)
        #expect(saveRequests.first?.value(for: .linuxLogin) == .string("remote"))
    }

    @Test func syncWithoutEntitlementStaysLocal() async {
        let store = FixtureAccountDefaultsStore(
            document: document(),
            remote: document(login: "remote", offset: 60),
            availability: .localOnly(reason: AccountDefaultsSync.localOnlyReason)
        )
        let model = AccountDefaultsModel(store: store)
        await model.load()

        let synced = await model.sync()

        #expect(synced)
        #expect(model.lastSyncResult?.didSync == false)
        #expect(model.conflictCopyKeys.isEmpty)
        #expect(model.value(for: .linuxLogin) == .string("local"))
        #expect(model.availability == .localOnly(reason: AccountDefaultsSync.localOnlyReason))
        let saveRequests = await store.saveRequests
        #expect(saveRequests.isEmpty)
    }

    @Test func syncFailureSurfacesErrorAndKeepsDocument() async {
        let store = FixtureAccountDefaultsStore(
            document: document(),
            behavior: FixtureAccountDefaultsBehavior(failsSync: true)
        )
        let model = AccountDefaultsModel(store: store)
        await model.load()

        let synced = await model.sync()

        #expect(!synced)
        #expect(model.errorMessage == "The fixture account defaults could not be synced.")
        #expect(model.value(for: .linuxLogin) == .string("local"))
        #expect(model.lastSyncResult == nil)
    }

    @Test func displayValueFormatsEveryValueKind() {
        let model = AccountDefaultsModel(store: FixtureAccountDefaultsStore())

        #expect(model.displayValue(for: .linuxLogin) == "Unset")
        model.set(.string("wi"), for: .linuxLogin)
        #expect(model.displayValue(for: .linuxLogin) == "wi")
        model.set(.bool(true), for: .tailscale)
        #expect(model.displayValue(for: .tailscale) == "Enabled")
        model.set(.strings(["desktop", "dev"]), for: .modules)
        #expect(model.displayValue(for: .modules) == "desktop, dev")
        model.set(.stringMap(["home": "secrets/aphone.yaml"]), for: .secretReferences)
        #expect(model.displayValue(for: .secretReferences) == "home=secrets/aphone.yaml")
    }
}
#endif
