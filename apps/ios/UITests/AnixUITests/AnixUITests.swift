import XCTest

final class AnixUITests: XCTestCase {
    override func setUpWithError() throws {
        continueAfterFailure = false
    }

    func testLaunch() throws {
        let app = XCUIApplication()
        app.launch()

        XCTAssertTrue(
            app.staticTexts["anix"].waitForExistence(timeout: 20),
            "the app title did not appear"
        )
        XCTAssertTrue(
            app.staticTexts["Runtime status: unavailable"].waitForExistence(timeout: 10),
            "the runtime status placeholder did not appear"
        )

        let attachment = XCTAttachment(screenshot: app.screenshot())
        attachment.name = "launch"
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
