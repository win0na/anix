#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("App URL routes")
struct AppURLRouteTests {
    private func url(_ string: String) throws -> URL {
        try #require(URL(string: string))
    }

    @Test func mapsForegroundActions() throws {
        #expect(try AnixURLRoute.request(for: url("anix://hosts")) == .openHosts)
        #expect(try AnixURLRoute.request(for: url("anix://host/AWSL")) == .openHost("awsl"))
        #expect(try AnixURLRoute.request(for: url("anix://files")) == .openFiles)
        #expect(try AnixURLRoute.request(for: url("anix://terminal")) == .openTerminal)
        #expect(try AnixURLRoute.request(for: url("anix://secrets")) == .openSecrets)
        #expect(
            try AnixURLRoute.request(for: url("anix://quick-settings"))
                == .openQuickSettings
        )
        #expect(
            try AnixURLRoute.request(for: url("anix://command-palette"))
                == .openCommandPalette
        )
    }

    @Test func rejectsInvalidSchemesActionsAndComponents() throws {
        do {
            _ = try AnixURLRoute.request(for: url("https://example.com/files"))
            Issue.record("an https link should be rejected")
        } catch let error as AnixURLRouteError {
            #expect(error == .invalidScheme)
        } catch {
            Issue.record("unexpected error \(error)")
        }

        do {
            _ = try AnixURLRoute.request(for: url("anix:files"))
            Issue.record("a link without an action host should be rejected")
        } catch let error as AnixURLRouteError {
            #expect(error == .missingAction)
        } catch {
            Issue.record("unexpected error \(error)")
        }

        do {
            _ = try AnixURLRoute.request(for: url("anix://reboot"))
            Issue.record("an unknown action should be rejected")
        } catch let error as AnixURLRouteError {
            #expect(error == .unsupportedAction("reboot"))
            #expect(error.errorDescription == "The link action \"reboot\" is not supported.")
        } catch {
            Issue.record("unexpected error \(error)")
        }

        for link in [
            "anix://files?token=secret",
            "anix://files#section",
            "anix://files/extra",
            "anix://user@files",
            "anix://files:443",
            "anix://hosts/awsl",
            "anix://host",
        ] {
            do {
                _ = try AnixURLRoute.request(for: url(link))
                Issue.record("\(link) should be rejected")
            } catch let error as AnixURLRouteError {
                #expect(error == .unexpectedComponents)
            } catch {
                Issue.record("unexpected error \(error)")
            }
        }
    }

    @Test func validatesHostLinks() throws {
        do {
            _ = try AnixURLRoute.request(for: url("anix://host/newbox"))
            Issue.record("an invalid host should be rejected")
        } catch let error as HostNameError {
            #expect(error == .invalidFormat)
        } catch {
            Issue.record("unexpected error \(error)")
        }

        do {
            _ = try AnixURLRoute.request(for: url("anix://host/anix"))
            Issue.record("the reserved host should be rejected")
        } catch let error as HostNameError {
            #expect(error == .reserved)
        } catch {
            Issue.record("unexpected error \(error)")
        }
    }

    @Test func routerSurfacesURLErrorsAndRoutesValidLinks() throws {
        let router = AppIntentRouter()

        #expect(!router.openURL(try url("anix://reboot")))
        #expect(router.pendingRequest == nil)
        #expect(router.urlError == "The link action \"reboot\" is not supported.")

        #expect(!router.openURL(try url("anix://host/newbox")))
        #expect(
            router.urlError
                == "Use a lowercase a followed by letters, digits, or hyphens, with no trailing hyphen."
        )
        router.dismissURLError()
        #expect(router.urlError == nil)

        #expect(router.openURL(try url("anix://host/AWSL")))
        #expect(router.urlError == nil)
        #expect(router.consume() == .openHost("awsl"))
    }
}
#endif
