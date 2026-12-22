#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Notifications")
struct NotificationTests {
    @Test func policyTrimsAndValidatesNotificationText() throws {
        let validated = try NotificationPolicy.validate(
            title: "  anix \n",
            body: "  Bootstrap finished. "
        )
        #expect(validated.title == "anix")
        #expect(validated.body == "Bootstrap finished.")

        do {
            _ = try NotificationPolicy.validate(title: "   ", body: "Body")
            Issue.record("an empty title should fail")
        } catch let error as NotificationError {
            #expect(error == .emptyTitle)
        }

        do {
            _ = try NotificationPolicy.validate(
                title: String(
                    repeating: "t",
                    count: NotificationPolicy.maxTitleLength + 1
                ),
                body: "Body"
            )
            Issue.record("an oversized title should fail")
        } catch let error as NotificationError {
            #expect(error == .titleTooLong(NotificationPolicy.maxTitleLength))
        }

        do {
            _ = try NotificationPolicy.validate(title: "Title", body: "  ")
            Issue.record("an empty body should fail")
        } catch let error as NotificationError {
            #expect(error == .emptyBody)
        }

        do {
            _ = try NotificationPolicy.validate(
                title: "Title",
                body: String(
                    repeating: "b",
                    count: NotificationPolicy.maxBodyLength + 1
                )
            )
            Issue.record("an oversized body should fail")
        } catch let error as NotificationError {
            #expect(error == .bodyTooLong(NotificationPolicy.maxBodyLength))
        }
    }

    @Test func fixtureAuthorizationRequestsPermissionOnce() async throws {
        let service = FixtureNotificationService()
        #expect(await service.authorization() == .notDetermined)

        let status = try await service.requestAuthorization()
        #expect(status == .authorized)
        #expect(await service.authorization() == .authorized)

        let denied = FixtureNotificationService(authorization: .denied)
        let deniedStatus = try await denied.requestAuthorization()
        #expect(deniedStatus == .denied)
        #expect(await denied.authorization() == .denied)
    }

    @Test func modelRequestsPermissionSendsAndClearsNotifications() async {
        let service = FixtureNotificationService()
        let model = NotificationModel(service: service)
        let now = Date(timeIntervalSince1970: 3_000)

        await model.refresh()
        #expect(model.authorization == .notDetermined)

        await model.requestAuthorization()
        #expect(model.authorization == .authorized)
        #expect(model.errorMessage == nil)

        #expect(await model.send(at: now))
        #expect(model.entries.count == 1)
        #expect(model.entries.first?.title == "anix")
        #expect(model.entries.first?.body == "Bootstrap finished.")
        #expect(model.entries.first?.createdAt == now)

        model.title = "   "
        #expect(await model.send(at: now) == false)
        #expect(model.errorMessage == "Enter a notification title.")
        #expect(model.entries.count == 1)

        model.title = "Build"
        model.body = "Completed."
        #expect(await model.send(at: now.addingTimeInterval(1)))
        #expect(model.entries.map(\.title) == ["Build", "anix"])
        #expect(model.entries.first?.body == "Completed.")

        model.clearHistory()
        #expect(model.entries.isEmpty)
    }

    @Test func unavailableServiceReportsLinkError() async {
        let model = NotificationModel(service: UnavailableNotificationService())

        await model.requestAuthorization()
        #expect(
            model.errorMessage
                == "The notification service is not linked in this build."
        )

        #expect(await model.send() == false)
        #expect(
            model.errorMessage
                == "The notification service is not linked in this build."
        )
        #expect(model.entries.isEmpty)
    }

    @Test func fixtureContainerSeedsNotificationPermissionAsNotDetermined() async {
        let container = FixtureContainer(
            arguments: ["-anixFixture", "-anixSkipBootstrap"]
        )

        #expect(await container.notifications.authorization() == .notDetermined)
        #expect(container.notifications.history().isEmpty)
    }
}
#endif
