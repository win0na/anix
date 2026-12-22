#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("App backup")
struct BackupTests {
    private func entry(
        _ path: String,
        size: Int64 = 100,
        modifiedAt: Date = Date(timeIntervalSince1970: 100)
    ) -> FileEntry {
        FileEntry(
            path: path,
            name: FileBrowserPath.name(of: path),
            kind: .document,
            sizeBytes: size,
            modifiedAt: modifiedAt
        )
    }

    private func manifest(
        totalBytes: Int64 = 100,
        schemaVersion: Int = BackupManifest.currentSchemaVersion
    ) -> BackupManifest {
        BackupManifest(
            schemaVersion: schemaVersion,
            createdAt: Date(timeIntervalSince1970: 1_000),
            configRepositoryLocation: "fixture://config",
            runtimeSettings: .defaults,
            files: [
                BackupFile(
                    path: "/home/guest/Documents/journal.md",
                    sizeBytes: totalBytes,
                    modifiedAt: Date(timeIntervalSince1970: 50)
                )
            ]
        )
    }

    private func makeModel(
        capabilities: FixtureCapabilityProfile,
        backups: any BackupServicing,
        clock: FixtureClock = FixtureClock()
    ) -> AppModel {
        AppModel(
            runtime: FixtureRuntimeController(),
            bootstrap: FixtureBootstrapService(),
            secrets: FixtureSecretsBroker(),
            configRepository: FixtureConfigRepositoryStore(),
            inventory: FixtureHostInventory(),
            clock: clock,
            biometrics: FixtureBiometricAuthorizer(),
            launchAtDesktop: true,
            fileBrowser: FixtureFileBrowserService(),
            runtimeSettings: FixtureRuntimeSettingsService(),
            capabilities: FixtureCapabilityProbe(profile: capabilities),
            backups: backups
        )
    }

    @Test func plannerIncludesGuestFilesAndExcludesSecretsAndRuntimeImages() throws {
        let entries = [
            entry("/home/guest/README.md", size: 300),
            entry("/home/guest/Documents/journal.md", size: 200),
            entry("/home/guest/Documents/Projects/anix-config/secrets/awsl.yaml"),
            entry("/home/guest/.ssh/id_ed25519"),
            entry("/home/guest/age.key"),
            entry("/nix/store/hash-file"),
            entry("/rootfs/usr/bin/guest"),
        ]
        let settings = RuntimeSettings(guestMemoryMB: 8192, guestCPUCount: 3)

        let plan = try BackupPlanner.plan(
            entries: entries,
            configRepositoryLocation: "fixture://config",
            runtimeSettings: settings,
            createdAt: Date(timeIntervalSince1970: 1_000)
        )

        #expect(plan.schemaVersion == BackupManifest.currentSchemaVersion)
        #expect(plan.configRepositoryLocation == "fixture://config")
        #expect(plan.runtimeSettings == settings)
        #expect(plan.files.map(\.path) == [
            "/home/guest/Documents/journal.md",
            "/home/guest/README.md",
        ])
        #expect(plan.totalBytes == 500)
    }

    @Test func plannerRejectsNonGuestPathsAndEmptySelections() {
        do {
            _ = try BackupPlanner.plan(
                entries: [entry("/etc/passwd")],
                configRepositoryLocation: "fixture://config",
                runtimeSettings: .defaults,
                createdAt: Date()
            )
            Issue.record("an outside guest home path should fail")
        } catch let error as BackupError {
            #expect(error == .outsideGuestHome("/etc/passwd"))
        } catch {
            Issue.record("unexpected error: \(error)")
        }

        do {
            _ = try BackupPlanner.plan(
                entries: [entry("/home/guest/secrets/awsl.yaml")],
                configRepositoryLocation: "fixture://config",
                runtimeSettings: .defaults,
                createdAt: Date()
            )
            Issue.record("an excluded-only selection should fail")
        } catch let error as BackupError {
            #expect(error == .noBackupableFiles)
        } catch {
            Issue.record("unexpected error: \(error)")
        }
    }

    @Test func nameResolverPreservesBaseNameAndAddsConflictCopies() {
        #expect(
            BackupNameResolver.availableName(
                baseName: "anix-backup.json",
                existing: []
            ) == "anix-backup.json"
        )
        #expect(
            BackupNameResolver.availableName(
                baseName: "anix-backup.json",
                existing: ["anix-backup.json"]
            ) == "anix-backup (conflicted copy).json"
        )
        #expect(
            BackupNameResolver.availableName(
                baseName: "anix-backup.json",
                existing: [
                    "anix-backup.json",
                    "anix-backup (conflicted copy).json",
                ]
            ) == "anix-backup (conflicted copy 2).json"
        )
        #expect(
            BackupNameResolver.availableName(
                baseName: "anix-backup",
                existing: ["anix-backup"]
            ) == "anix-backup (conflicted copy)"
        )
    }

    @Test func fixtureServiceUsesICloudOrLocalAndMakesConflictCopies() async throws {
        let service = FixtureBackupService()
        let input = manifest()

        let first = try await service.store(input, iCloudStatus: .available)
        let second = try await service.store(
            input,
            iCloudStatus: .unavailable(
                reason: "iCloud requires a paid developer profile. Local backup remains available."
            )
        )
        let third = try await service.store(
            input,
            iCloudStatus: .available
        )

        #expect(first.destination == .iCloud)
        #expect(first.fileName == "anix-backup-1000.json")
        #expect(!first.isConflictCopy)
        #expect(first.iCloudUnavailableReason == nil)
        #expect(second.destination == .local)
        #expect(second.fileName == "anix-backup-1000 (conflicted copy).json")
        #expect(second.isConflictCopy)
        #expect(
            second.iCloudUnavailableReason
                == "iCloud requires a paid developer profile. Local backup remains available."
        )
        #expect(third.fileName == "anix-backup-1000 (conflicted copy 2).json")
        #expect(third.isConflictCopy)
    }

    @Test func fixtureServiceReportsQuotaAndUnsupportedSchemaErrors() async {
        let quotaService = FixtureBackupService(quotaBytes: 150)
        do {
            _ = try await quotaService.store(manifest(totalBytes: 200), iCloudStatus: .available)
            Issue.record("a backup over quota should fail")
        } catch let error as BackupError {
            #expect(
                error == .quotaExceeded(limitBytes: 150, requestedBytes: 200)
            )
        } catch {
            Issue.record("unexpected error: \(error)")
        }

        let service = FixtureBackupService()
        do {
            _ = try await service.store(
                manifest(schemaVersion: 99),
                iCloudStatus: .available
            )
            Issue.record("an unsupported schema version should fail")
        } catch let error as BackupError {
            #expect(error == .unsupportedSchemaVersion(99))
        } catch {
            Issue.record("unexpected error: \(error)")
        }
    }

    @Test func appModelBacksUpGuestHomeAndFallsBackToLocalWithoutICloud() async throws {
        let clock = FixtureClock()
        let model = makeModel(
            capabilities: .freeSideload,
            backups: FixtureBackupService(),
            clock: clock
        )

        let created = await model.createGuestHomeBackup()

        #expect(created)
        #expect(model.backupError == nil)
        #expect(model.backupReceipts.count == 1)
        let receipt = try #require(model.latestBackupReceipt)
        #expect(receipt.destination == .local)
        #expect(receipt.manifest.files.count == 13)
        #expect(receipt.manifest.schemaVersion == BackupManifest.currentSchemaVersion)
        #expect(receipt.manifest.runtimeSettings == .defaults)
        #expect(receipt.fileName.hasPrefix("anix-backup-"))
        #expect(receipt.fileName.hasSuffix(".json"))
        #expect(
            receipt.iCloudUnavailableReason
                == "iCloud requires a paid developer profile. Local backup remains available."
        )
    }

    @Test func appModelUsesICloudAndCreatesConflictCopyForSameTimestamp() async throws {
        let model = makeModel(
            capabilities: .developerSigned,
            backups: FixtureBackupService()
        )

        #expect(await model.createGuestHomeBackup())
        #expect(await model.createGuestHomeBackup())

        #expect(model.backupReceipts.count == 2)
        let first = try #require(model.backupReceipts.first)
        let second = try #require(model.backupReceipts.last)
        #expect(first.destination == .iCloud)
        #expect(!first.isConflictCopy)
        #expect(second.destination == .iCloud)
        #expect(second.isConflictCopy)
        #expect(second.fileName.contains("(conflicted copy)"))
        #expect(second.iCloudUnavailableReason == nil)
    }

    @Test func appModelReportsBackupFailureWithoutAReceipt() async {
        let model = makeModel(
            capabilities: .developerSigned,
            backups: FixtureBackupService(quotaBytes: 1)
        )

        let created = await model.createGuestHomeBackup()

        #expect(!created)
        #expect(model.latestBackupReceipt == nil)
        #expect(model.backupReceipts.isEmpty)
        let error = model.backupError ?? ""
        #expect(error.contains("only 1 bytes are available."))
    }
}
#endif
