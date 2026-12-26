#if DEBUG
import Testing
@testable import AnixShell

@Suite("Secret lifecycle")
struct SecretLifecycleTests {
    private func key(_ character: Character) -> String {
        "age1" + String(repeating: character, count: 58)
    }

    private func roster() -> SopsRecipientRoster {
        SopsRecipientRoster(recipients: [
            SopsRecipient(hostName: "aphone", publicKey: key("q")),
            SopsRecipient(hostName: "awsl", publicKey: key("a")),
        ])
    }

    @Test func enrollmentAddsRecipientAndCreatesHostFile() throws {
        let plan = try SecretLifecyclePlanner.planEnrollment(
            roster: roster(),
            hostName: " AMAC ",
            publicKey: key("z")
        )

        #expect(
            plan.change == .enrolled(hostName: "amac", publicKey: key("z"))
        )
        #expect(plan.roster.recipients.count == 3)
        #expect(plan.roster.recipient(forHost: "amac")?.publicKey == key("z"))
        #expect(plan.repositoryPaths == ["secrets/amac.yaml"])
    }

    @Test func rotationRewrapsHostFileAndRejectsUsedKey() throws {
        let plan = try SecretLifecyclePlanner.planRotation(
            roster: roster(),
            hostName: "AWSL",
            newPublicKey: key("z")
        )

        #expect(
            plan.change == .rotated(
                hostName: "awsl",
                previousPublicKey: key("a"),
                publicKey: key("z")
            )
        )
        #expect(plan.roster.recipient(forHost: "awsl")?.publicKey == key("z"))
        #expect(plan.repositoryPaths == ["secrets/awsl.yaml"])

        do {
            _ = try SecretLifecyclePlanner.planRotation(
                roster: roster(),
                hostName: "awsl",
                newPublicKey: key("q")
            )
            Issue.record("rotating onto another host's key should fail")
        } catch let error as SecretLifecycleError {
            #expect(error == .recipient(.duplicatePublicKey(hostName: "aphone")))
        }
    }

    @Test func rotationRequiresEnrolledHost() {
        do {
            _ = try SecretLifecyclePlanner.planRotation(
                roster: roster(),
                hostName: "ghost",
                newPublicKey: key("z")
            )
            Issue.record("rotating an unknown host should fail")
        } catch let error as SecretLifecycleError {
            #expect(error == .recipient(.hostNotEnrolled(hostName: "ghost")))
        } catch {
            Issue.record("unexpected error \(error)")
        }
    }

    @Test func revocationRemovesRecipientAndKeepsOneHost() throws {
        let plan = try SecretLifecyclePlanner.planRevocation(
            roster: roster(),
            hostName: "awsl"
        )

        #expect(
            plan.change == .revoked(hostName: "awsl", publicKey: key("a"))
        )
        #expect(plan.roster.recipients.map(\.hostName) == ["aphone"])
        #expect(plan.repositoryPaths == ["secrets/awsl.yaml"])

        let only = SopsRecipientRoster(recipients: [
            SopsRecipient(hostName: "aphone", publicKey: key("q")),
        ])
        do {
            _ = try SecretLifecyclePlanner.planRevocation(roster: only, hostName: "aphone")
            Issue.record("removing the last recipient should fail")
        } catch let error as SecretLifecycleError {
            #expect(error == .recipient(.cannotRemoveLastRecipient))
        }
    }

    @Test func customPathsAreTrimmedSortedAndDeduplicated() throws {
        let plan = try SecretLifecyclePlanner.planRotation(
            roster: roster(),
            hostName: "awsl",
            newPublicKey: key("z"),
            repositoryPaths: [" secrets/b.yaml ", "secrets/a.yaml"]
        )

        #expect(plan.repositoryPaths == ["secrets/a.yaml", "secrets/b.yaml"])

        do {
            _ = try SecretLifecyclePlanner.planRotation(
                roster: roster(),
                hostName: "awsl",
                newPublicKey: key("z"),
                repositoryPaths: ["secrets/a.yaml", " secrets/a.yaml"]
            )
            Issue.record("duplicate paths should fail")
        } catch let error as SecretLifecycleError {
            #expect(error == .duplicateRepositoryPath("secrets/a.yaml"))
        }
    }

    @Test func rejectsPathsOutsideSecretsDirectory() {
        let invalid = [
            "",
            "secrets/../host.yaml",
            "host.yaml",
            "secrets/host.toml",
            "other/host.yaml",
            "secrets//host.yaml",
            "secrets/bad file.yaml",
            "secrets\\host.yaml",
        ]
        for path in invalid {
            do {
                _ = try SecretLifecyclePlanner.planEnrollment(
                    roster: roster(),
                    hostName: "amac",
                    publicKey: key("z"),
                    repositoryPaths: [path]
                )
                Issue.record("path \(path) should be rejected")
            } catch let error as SecretLifecycleError {
                #expect(error == .invalidRepositoryPath(path))
            } catch {
                Issue.record("unexpected error \(error)")
            }
        }
    }
}
#endif
