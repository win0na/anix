#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("App intent router")
struct AppIntentRouterTests {
    @Test func requestIsConsumedOnce() {
        let router = AppIntentRouter()

        router.request(.openFiles)
        #expect(router.pendingRequest == .openFiles)
        #expect(router.consume() == .openFiles)
        #expect(router.pendingRequest == nil)
        #expect(router.consume() == nil)
    }

    @Test func latestRequestReplacesPendingRequest() {
        let router = AppIntentRouter()

        router.request(.openTerminal)
        router.request(.openSecrets)

        #expect(router.pendingRequest == .openSecrets)
        #expect(router.consume() == .openSecrets)
    }

    @Test func hostRequestNormalizesAndValidatesName() throws {
        let router = AppIntentRouter()

        try router.requestOpenHost(named: "  AWSL \n")
        #expect(router.pendingRequest == .openHost("awsl"))
        #expect(router.consume() == .openHost("awsl"))

        do {
            try router.requestOpenHost(named: "newbox")
            Issue.record("a host without the a prefix should fail")
        } catch let error as AppIntentRequestError {
            #expect(
                error == .invalidHostName(
                    "Use a lowercase a followed by letters, digits, or hyphens, with no trailing hyphen."
                )
            )
        }

        do {
            try router.requestOpenHost(named: "anix")
            Issue.record("the reserved host name should fail")
        } catch let error as AppIntentRequestError {
            #expect(
                error == .invalidHostName(
                    "The name anix is reserved for the app and project."
                )
            )
        }

        do {
            try router.requestOpenHost(named: "   ")
            Issue.record("an empty host name should fail")
        } catch let error as AppIntentRequestError {
            #expect(error == .invalidHostName("Enter a host name."))
        }

        #expect(router.pendingRequest == nil)
    }
}
#endif
