import XCTest

final class AnixUITests: XCTestCase {
    override func setUpWithError() throws {
        continueAfterFailure = false
    }

    func testLaunch() throws {
        let app = XCUIApplication()
        app.launchArguments = [
            "-anixFixture",
            "-anixSkipBootstrap",
            "-anixFixtureInventory",
        ]
        app.launch()

        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the desktop launcher did not appear"
        )
        XCTAssertTrue(
            app.buttons["Terminal"].waitForExistence(timeout: 10),
            "the dock terminal button did not appear"
        )

        let attachment = XCTAttachment(screenshot: app.screenshot())
        attachment.name = "launch"
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
