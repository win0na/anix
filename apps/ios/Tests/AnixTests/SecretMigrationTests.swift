#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@Suite("Secret migration")
struct SecretMigrationTests {
    private func key(_ character: Character) -> String {
        "age1" + String(repeating: character, count: 58)
    }

    private func hosts() -> [SecretMigrationHost] {
        [
            SecretMigrationHost(hostName: "awsl", recipientPublicKey: key("w")),
            SecretMigrationHost(hostName: "amac", recipientPublicKey: key("m")),
            SecretMigrationHost(hostName: "amac-intel", recipientPublicKey: key("z")),
        ]
    }

    @Test func plansFreshPerHostFilesForSharedSecrets() throws {
        let plan = try SecretMigrationPlanner.plan(
            SecretMigrationRequest(
                legacySharedRecipient: key("q"),
                hosts: hosts(),
                legacySecrets: [
                    "hcli-api-key",
                    "tailscale-authkey",
                    "mac-builder-key",
                    "mac-login-password",
                    "mac-login-password",
                ],
                usage: [
                    "hcli-api-key": ["awsl"],
                    "tailscale-authkey": ["awsl", "amac"],
                    "mac-builder-key": ["awsl", "amac", "amac-intel"],
                    "mac-login-password": ["amac", "amac-intel"],
                ]
            )
        )

        #expect(plan.legacySharedRecipient == key("q"))
        #expect(plan.removesLegacySharedRecipient)
        #expect(plan.migratedSecrets == [
            "hcli-api-key",
            "mac-builder-key",
            "mac-login-password",
            "tailscale-authkey",
        ])
        #expect(plan.files.map(\.hostName) == ["amac", "amac-intel", "awsl"])
        #expect(plan.files.map(\.repositoryPath) == [
            "secrets/amac.yaml",
            "secrets/amac-intel.yaml",
            "secrets/awsl.yaml",
        ])
        #expect(plan.files.allSatisfy { $0.recipientPublicKey != plan.legacySharedRecipient })
        #expect(plan.files[0].secretNames == [
            "mac-builder-key",
            "mac-login-password",
            "tailscale-authkey",
        ])
        #expect(plan.files[1].secretNames == ["mac-builder-key", "mac-login-password"])
        #expect(plan.files[2].secretNames == [
            "hcli-api-key",
            "mac-builder-key",
            "tailscale-authkey",
        ])
    }

    @Test func rejectsEmptyHostsAndInvalidLegacyRecipient() {
        #expect(throws: SecretMigrationError.noHosts) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: key("q"),
                    hosts: [],
                    legacySecrets: ["secret"],
                    usage: ["secret": ["awsl"]]
                )
            )
        }
        #expect(throws: SecretMigrationError.invalidLegacyRecipient) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: "not-age",
                    hosts: hosts(),
                    legacySecrets: ["secret"],
                    usage: ["secret": ["awsl"]]
                )
            )
        }
    }

    @Test func rejectsInvalidDuplicateOrReusedHosts() {
        #expect(throws: SecretMigrationError.invalidHostName("Bad Host")) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: key("q"),
                    hosts: [SecretMigrationHost(hostName: "Bad Host", recipientPublicKey: key("w"))],
                    legacySecrets: [],
                    usage: [:]
                )
            )
        }
        #expect(throws: SecretMigrationError.duplicateHost("awsl")) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: key("q"),
                    hosts: [
                        SecretMigrationHost(hostName: "awsl", recipientPublicKey: key("w")),
                        SecretMigrationHost(hostName: "awsl", recipientPublicKey: key("m")),
                    ],
                    legacySecrets: [],
                    usage: [:]
                )
            )
        }
        #expect(throws: SecretMigrationError.reusedLegacyRecipient(hostName: "awsl")) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: key("q"),
                    hosts: [SecretMigrationHost(hostName: "awsl", recipientPublicKey: key("q"))],
                    legacySecrets: [],
                    usage: [:]
                )
            )
        }
        #expect(throws: SecretMigrationError.duplicateRecipient(hostName: "amac")) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: key("q"),
                    hosts: [
                        SecretMigrationHost(hostName: "awsl", recipientPublicKey: key("w")),
                        SecretMigrationHost(hostName: "amac", recipientPublicKey: key("w")),
                    ],
                    legacySecrets: [],
                    usage: [:]
                )
            )
        }
    }

    @Test func rejectsInvalidRecipientsAndSecretNames() {
        #expect(throws: SecretMigrationError.invalidRecipient(hostName: "awsl")) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: key("q"),
                    hosts: [SecretMigrationHost(hostName: "awsl", recipientPublicKey: "bad")],
                    legacySecrets: [],
                    usage: [:]
                )
            )
        }
        #expect(throws: SecretMigrationError.invalidSecretName("bad secret")) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: key("q"),
                    hosts: hosts(),
                    legacySecrets: ["bad secret"],
                    usage: ["bad secret": ["awsl"]]
                )
            )
        }
    }

    @Test func rejectsUsageForUnknownHostsAndUnmigratedSecrets() {
        #expect(
            throws: SecretMigrationError.unknownHostForSecret(
                secret: "hcli-api-key",
                hostName: "ghost"
            )
        ) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: key("q"),
                    hosts: hosts(),
                    legacySecrets: ["hcli-api-key"],
                    usage: ["hcli-api-key": ["ghost"]]
                )
            )
        }
        #expect(throws: SecretMigrationError.unmigratedSecrets(["orphan"])) {
            _ = try SecretMigrationPlanner.plan(
                SecretMigrationRequest(
                    legacySharedRecipient: key("q"),
                    hosts: hosts(),
                    legacySecrets: ["orphan"],
                    usage: [:]
                )
            )
        }
    }

    @Test func normalizesHostsAndTargetsAndKeepsEmptyHostFiles() throws {
        let plan = try SecretMigrationPlanner.plan(
            SecretMigrationRequest(
                legacySharedRecipient: " \(key("q"))\n",
                hosts: [
                    SecretMigrationHost(hostName: " AWSL ", recipientPublicKey: key("w")),
                    SecretMigrationHost(hostName: "APC", recipientPublicKey: key("p")),
                ],
                legacySecrets: ["hcli-api-key"],
                usage: ["hcli-api-key": [" awsl "]]
            )
        )

        #expect(plan.files.map(\.hostName) == ["apc", "awsl"])
        #expect(plan.files[0].secretNames.isEmpty)
        #expect(plan.files[1].secretNames == ["hcli-api-key"])
        #expect(plan.files[1].recipientPublicKey == key("w"))
    }
}
#endif
