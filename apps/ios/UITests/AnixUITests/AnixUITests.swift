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

        let paletteButton = app.buttons["Command palette"]
        XCTAssertTrue(
            paletteButton.waitForExistence(timeout: 10),
            "the command palette button did not appear"
        )
        paletteButton.tap()
        XCTAssertTrue(
            app.staticTexts["Open Launcher"].waitForExistence(timeout: 10),
            "the command palette did not list commands"
        )

        let attachment = XCTAttachment(screenshot: app.screenshot())
        attachment.name = "launch"
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    func testManagementSidebar() throws {
        let app = XCUIApplication()
        app.launchArguments = [
            "-anixFixture",
            "-anixSkipBootstrap",
            "-anixFixtureInventory",
        ]
        app.launch()

        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        let button = app.buttons["managementSidebarButton"]
        if button.waitForExistence(timeout: 3) {
            button.tap()
        } else {
            let more = app.buttons["More"]
            XCTAssertTrue(
                more.waitForExistence(timeout: 10),
                "the compact more menu did not appear"
            )
            more.tap()
            let management = app.buttons["Management"]
            XCTAssertTrue(
                management.waitForExistence(timeout: 10),
                "the compact management item did not appear"
            )
            management.tap()
        }

        XCTAssertTrue(
            app.staticTexts["Config Repository"].waitForExistence(timeout: 10),
            "the management sidebar did not appear"
        )
    }
}
