#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@Suite("Host creation defaults")
struct HostCreationDefaultsTests {
    private func document(
        _ entries: [(AccountDefaultField, AccountDefaultValue)]
    ) -> AccountDefaultsDocument {
        var document = AccountDefaultsDocument()
        let date = Date(timeIntervalSince1970: 1_000)
        for (field, value) in entries {
            document.set(value, field: field, date: date)
        }
        return document
    }

    @Test func extractsAndNormalizesTypedDefaults() throws {
        let defaults = try HostCreationDefaults(accountDefaults: document([
            (.linuxLogin, .string(" wi ")),
            (.macLogin, .string("winona")),
            (.projectsDir, .string("~/Projects")),
            (.timeZone, .string("America/Los_Angeles")),
            (.modules, .strings([" desktop ", "", "work", "desktop"])),
            (.secretReferences, .stringMap([" home ": " secrets/aphone.yaml "])),
            (.tailscale, .bool(true)),
            (.rex, .bool(false)),
            (.cache, .bool(true)),
            (.remoteBuilders, .strings(["builder-one", "builder-one", "builder-two"])),
        ]))

        #expect(defaults.linuxLogin == "wi")
        #expect(defaults.macLogin == "winona")
        #expect(defaults.projectsDir == "~/Projects")
        #expect(defaults.timeZone == "America/Los_Angeles")
        #expect(defaults.modules == ["desktop", "work"])
        #expect(defaults.secretReferences == ["home": "secrets/aphone.yaml"])
        #expect(defaults.tailscale == true)
        #expect(defaults.rex == false)
        #expect(defaults.cache == true)
        #expect(defaults.remoteBuilders == ["builder-one", "builder-two"])
    }

    @Test func missingAndBlankValuesKeepFieldsUnset() throws {
        let defaults = try HostCreationDefaults(accountDefaults: document([
            (.linuxLogin, .string("   ")),
            (.projectsDir, .string("\n")),
            (.modules, .strings(["", "  "])),
            (.secretReferences, .stringMap(["": "path", "host": "   "])),
        ]))

        #expect(defaults.linuxLogin == nil)
        #expect(defaults.projectsDir == nil)
        #expect(defaults.modules.isEmpty)
        #expect(defaults.secretReferences.isEmpty)
        #expect(defaults.timeZone == nil)
    }

    @Test func rejectsWrongValueTypes() {
        #expect(throws: HostCreationDefaultsError.wrongValueType(
            field: .linuxLogin,
            expected: "a string"
        )) {
            try HostCreationDefaults(accountDefaults: document([
                (.linuxLogin, .bool(true)),
            ]))
        }
        #expect(throws: HostCreationDefaultsError.wrongValueType(
            field: .tailscale,
            expected: "a boolean"
        )) {
            try HostCreationDefaults(accountDefaults: document([
                (.tailscale, .string("yes")),
            ]))
        }
        #expect(throws: HostCreationDefaultsError.wrongValueType(
            field: .modules,
            expected: "a string list"
        )) {
            try HostCreationDefaults(accountDefaults: document([
                (.modules, .string("desktop")),
            ]))
        }
        #expect(throws: HostCreationDefaultsError.wrongValueType(
            field: .secretReferences,
            expected: "a string map"
        )) {
            try HostCreationDefaults(accountDefaults: document([
                (.secretReferences, .strings(["home"])),
            ]))
        }
    }

    @Test func rejectsInlineWhitespaceAndMultilineValues() {
        #expect(throws: HostCreationDefaultsError.invalidValue(field: .linuxLogin)) {
            try HostCreationDefaults(accountDefaults: document([
                (.linuxLogin, .string("two words")),
            ]))
        }
        #expect(throws: HostCreationDefaultsError.invalidValue(field: .projectsDir)) {
            try HostCreationDefaults(accountDefaults: document([
                (.projectsDir, .string("~/My Projects")),
            ]))
        }
        #expect(throws: HostCreationDefaultsError.invalidValue(field: .secretReferences)) {
            try HostCreationDefaults(accountDefaults: document([
                (.secretReferences, .stringMap(["home": "secrets/a\nb.yaml"])),
            ]))
        }
    }

    @Test func loginFollowsTheHostKind() throws {
        let defaults = HostCreationDefaults(
            linuxLogin: "wi",
            macLogin: "winona"
        )

        #expect(defaults.login(for: .nixos) == "wi")
        #expect(defaults.login(for: .nixosWSL) == "wi")
        #expect(defaults.login(for: .ios) == "wi")
        #expect(defaults.login(for: .darwin) == "winona")
        #expect(defaults.login(for: .windows) == nil)
    }

    @Test func createsAnImmutableSeedForANewHost() throws {
        let defaults = HostCreationDefaults(
            linuxLogin: "wi",
            macLogin: "winona",
            projectsDir: "~/Projects",
            timeZone: "UTC",
            modules: ["desktop"],
            secretReferences: ["home": "secrets/aphone.yaml"],
            tailscale: true,
            rex: false,
            cache: true,
            remoteBuilders: ["builder-one"]
        )
        let seed = try HostCreationSeeder.seed(
            defaults: defaults,
            hostName: " awsl-linux ",
            kind: .nixosWSL,
            existingHostNames: ["aphone", "awsl"]
        )

        #expect(seed.hostName == "awsl-linux")
        #expect(seed.modules == ["desktop"])
        #expect(seed.secretReferences == ["home": "secrets/aphone.yaml"])
        #expect(seed.preferences.login == "wi")
        #expect(seed.preferences.projectsDir == "~/Projects")
        #expect(seed.preferences.timeZone == "UTC")
        #expect(seed.preferences.remoteMac == nil)
        #expect(seed.preferences.tailscale == true)
        #expect(seed.preferences.rex == false)
        #expect(seed.preferences.cache == true)
        #expect(seed.preferences.remoteBuilders == ["builder-one"])
    }

    @Test func windowsSeedLeavesLoginUnset() throws {
        let defaults = HostCreationDefaults(linuxLogin: "wi", macLogin: "winona")
        let seed = try HostCreationSeeder.seed(
            defaults: defaults,
            hostName: "awin",
            kind: .windows
        )

        #expect(seed.preferences.login == nil)
    }

    @Test func rejectsReservedDuplicateAndMalformedHostNames() {
        #expect(throws: HostCreationDefaultsError.invalidHostName(.reserved)) {
            try HostCreationSeeder.seed(
                defaults: HostCreationDefaults(),
                hostName: "anix",
                kind: .nixos
            )
        }
        #expect(throws: HostCreationDefaultsError.duplicateHostName("aphone")) {
            try HostCreationSeeder.seed(
                defaults: HostCreationDefaults(),
                hostName: " aphone ",
                kind: .ios,
                existingHostNames: ["aphone"]
            )
        }
        #expect(throws: HostCreationDefaultsError.invalidHostName(.invalidFormat)) {
            try HostCreationSeeder.seed(
                defaults: HostCreationDefaults(),
                hostName: "host",
                kind: .nixos
            )
        }
    }

    @Test func laterDefaultChangesDoNotRewriteAnExistingSeed() throws {
        var accountDefaults = document([
            (.linuxLogin, .string("wi")),
            (.projectsDir, .string("~/Projects")),
        ])
        let first = try HostCreationSeeder.seed(
            defaults: HostCreationDefaults(accountDefaults: accountDefaults),
            hostName: "aphone",
            kind: .ios,
            existingHostNames: []
        )

        accountDefaults.set(.string("changed"), field: .linuxLogin, date: Date(timeIntervalSince1970: 2_000))
        let second = try HostCreationSeeder.seed(
            defaults: HostCreationDefaults(accountDefaults: accountDefaults),
            hostName: "asecond",
            kind: .ios,
            existingHostNames: ["aphone"]
        )

        #expect(first.preferences.login == "wi")
        #expect(second.preferences.login == "changed")
    }
}
#endif
