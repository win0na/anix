import XCTest

final class AnixUITests: XCTestCase {
    override func setUpWithError() throws {
        continueAfterFailure = false
    }

    @discardableResult
    private func openManagementSidebar(in app: XCUIApplication) -> Bool {
        let managementButton = app.buttons["managementSidebarButton"]
        let usesCompactHub = !managementButton.waitForExistence(timeout: 3)
        if usesCompactHub {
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
        } else {
            managementButton.tap()
        }

        let sidebar = app.staticTexts["Config Repository"]
        if !sidebar.waitForExistence(timeout: 8) {
            if usesCompactHub, app.buttons["Management"].exists {
                app.buttons["Management"].tap()
            } else if managementButton.exists {
                managementButton.tap()
            }
        }
        XCTAssertTrue(
            sidebar.waitForExistence(timeout: 20),
            "the management sidebar did not appear"
        )
        return usesCompactHub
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

        _ = openManagementSidebar(in: app)

        let hostLink = app.buttons["management-host-awsl"]
        XCTAssertTrue(
            hostLink.waitForExistence(timeout: 10),
            "the host settings link did not appear"
        )
        hostLink.tap()
        XCTAssertTrue(
            app.staticTexts.matching(
                NSPredicate(format: "label CONTAINS '100.64.0.21'")
            ).firstMatch.waitForExistence(timeout: 20),
            "the host manager did not select the linked host"
        )
    }

    func testNewHostFromAccountDefaults() throws {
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

        _ = openManagementSidebar(in: app)

        let hostManager = app.buttons["management-host-manager"]
        XCTAssertTrue(
            hostManager.waitForExistence(timeout: 10),
            "the host manager link did not appear"
        )
        hostManager.tap()
        XCTAssertTrue(
            app.navigationBars["Hosts"].waitForExistence(timeout: 20),
            "the host manager sheet did not appear"
        )

        let newHost = app.buttons["new-host"]
        XCTAssertTrue(
            newHost.waitForExistence(timeout: 10),
            "the new host button did not appear"
        )
        newHost.tap()

        let name = app.textFields["host-creation-name"]
        XCTAssertTrue(
            name.waitForExistence(timeout: 10),
            "the host name field did not appear"
        )
        name.tap()
        name.typeText("anewhost")

        let create = app.buttons["host-creation-create"]
        XCTAssertTrue(
            create.waitForExistence(timeout: 10),
            "the create host button did not appear"
        )
        let enabled = XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "isEnabled == true"),
            object: create
        )
        XCTAssertEqual(
            XCTWaiter().wait(for: [enabled], timeout: 10),
            .completed,
            "the create host button stayed disabled"
        )
        create.tap()

        XCTAssertTrue(
            app.staticTexts["anewhost"].waitForExistence(timeout: 10),
            "the created host did not appear in the host list"
        )
    }

    func testProvisionHostFlow() throws {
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

        _ = openManagementSidebar(in: app)

        let hostManager = app.buttons["management-host-manager"]
        XCTAssertTrue(
            hostManager.waitForExistence(timeout: 10),
            "the host manager link did not appear"
        )
        hostManager.tap()
        XCTAssertTrue(
            app.navigationBars["Hosts"].waitForExistence(timeout: 20),
            "the host manager sheet did not appear"
        )

        let provision = app.buttons["provision-host"]
        XCTAssertTrue(
            provision.waitForExistence(timeout: 10),
            "the provision host button did not appear"
        )
        provision.tap()

        func reveal(_ element: XCUIElement, swipingUp: Bool = true) {
            if !element.waitForExistence(timeout: 3) {
                if swipingUp { app.swipeUp() } else { app.swipeDown() }
            }
            XCTAssertTrue(element.waitForExistence(timeout: 10), "field did not appear")
            if !element.isHittable {
                if swipingUp { app.swipeUp() } else { app.swipeDown() }
            }
            XCTAssertTrue(element.isHittable, "field stayed offscreen")
        }

        func waitUntilEnabled(_ element: XCUIElement) {
            let enabled = XCTNSPredicateExpectation(
                predicate: NSPredicate(format: "isEnabled == true"),
                object: element
            )
            XCTAssertEqual(
                XCTWaiter().wait(for: [enabled], timeout: 10),
                .completed,
                "the button stayed disabled"
            )
        }

        let hostName = app.textFields["provisioning-hostname"]
        reveal(hostName, swipingUp: false)
        hostName.tap()
        hostName.typeText("aprovhost")

        let diskPath = app.textFields["provisioning-disk-path"]
        reveal(diskPath)
        diskPath.tap()
        diskPath.typeText("/dev/disk0")

        let preflight = app.buttons["provisioning-preflight"]
        reveal(preflight)
        waitUntilEnabled(preflight)
        preflight.tap()

        let trustKey = app.buttons["provisioning-trust-key"]
        reveal(trustKey, swipingUp: false)
        trustKey.tap()

        let confirmHost = app.textFields["provisioning-confirm-host"]
        reveal(confirmHost, swipingUp: false)
        confirmHost.tap()
        confirmHost.typeText("aprovhost")

        let confirmDisk = app.textFields["provisioning-confirm-disk"]
        reveal(confirmDisk)
        confirmDisk.tap()
        confirmDisk.typeText("/dev/disk0")

        let start = app.buttons["provisioning-start"]
        reveal(start)
        waitUntilEnabled(start)
        start.tap()

        XCTAssertTrue(
            app.staticTexts["Provisioning complete"].waitForExistence(timeout: 15),
            "the provisioning flow did not complete"
        )
        XCTAssertTrue(
            app.staticTexts.matching(
                NSPredicate(format: "label CONTAINS 'anix-installer.sh'")
            ).firstMatch.waitForExistence(timeout: 10),
            "the verified installer was not shown"
        )
    }

    func testHostEnrollmentFlow() {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        _ = openManagementSidebar(in: app)
        let hostManager = app.buttons["management-host-manager"]
        XCTAssertTrue(hostManager.waitForExistence(timeout: 10), "the host manager link did not appear")
        hostManager.tap()
        XCTAssertTrue(
            app.navigationBars["Hosts"].waitForExistence(timeout: 20),
            "the host manager sheet did not appear"
        )

        let enroll = app.buttons["enroll-host"]
        XCTAssertTrue(enroll.waitForExistence(timeout: 10), "the enroll host button did not appear")
        enroll.tap()
        XCTAssertTrue(
            app.navigationBars["Enroll Host"].waitForExistence(timeout: 20),
            "the enrollment sheet did not appear"
        )

        func reveal(_ element: XCUIElement) {
            var swipes = 0
            while !element.exists && swipes < 4 {
                app.swipeUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 3)
            }
            XCTAssertTrue(element.waitForExistence(timeout: 10), "field did not appear")
            while !element.isHittable && swipes < 6 {
                app.swipeUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "field stayed offscreen")
        }

        let sshKey = app.textFields["enrollment-ssh-key"]
        reveal(sshKey)
        sshKey.tap()
        sshKey.typeText("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA")

        let ageKey = app.textFields["enrollment-age-key"]
        reveal(ageKey)
        ageKey.tap()
        ageKey.typeText("age1" + String(repeating: "q", count: 58))

        let issue = app.buttons["enrollment-issue"]
        reveal(issue)
        issue.tap()

        let joinToken = app.staticTexts["enrollment-join-token"]
        reveal(joinToken)
        XCTAssertTrue(joinToken.exists, "the generated join token did not appear")
    }

    func testCompactHubOpensQuickSettings() throws {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        let more = app.buttons["More"]
        guard more.waitForExistence(timeout: 5) else {
            throw XCTSkip("the compact hub layout only runs on iPhone")
        }
        XCTAssertTrue(
            app.navigationBars["anix"].waitForExistence(timeout: 10),
            "the compact hub navigation title did not appear"
        )
        XCTAssertTrue(
            app.buttons["commandPaletteButton"].exists,
            "the compact hub command palette button is missing"
        )

        more.tap()
        let quickSettings = app.buttons["compactMenuQuickSettings"]
        XCTAssertTrue(
            quickSettings.waitForExistence(timeout: 10),
            "the compact quick settings item did not appear"
        )
        quickSettings.tap()
        XCTAssertTrue(
            app.navigationBars["Quick Settings"].waitForExistence(timeout: 10),
            "Quick Settings did not open from the compact hub"
        )
    }

    func testSecretBrokerApprovalFlow() {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        _ = openManagementSidebar(in: app)
        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.72))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.32))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        func revealInPanel(_ element: XCUIElement, message: String) {
            var swipes = 0
            while !element.exists && swipes < 6 {
                scrollPanelUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 2)
            }
            XCTAssertTrue(element.waitForExistence(timeout: 10), message)
            while !element.isHittable && swipes < 10 {
                scrollPanelUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "\(message) (stayed offscreen)")
        }

        let brokerLink = app.buttons["management-secret-broker"]
        revealInPanel(brokerLink, message: "the secret broker link did not appear")
        brokerLink.tap()
        XCTAssertTrue(
            app.navigationBars["Secret Broker"].waitForExistence(timeout: 15),
            "the secret broker did not open"
        )

        let approve = app.buttons["broker-approve"]
        revealInPanel(approve, message: "the approve button did not appear")
        approve.tap()

        let token = app.staticTexts["broker-capability-token"]
        revealInPanel(token, message: "the issued capability token did not appear")
        XCTAssertTrue(token.exists)

        let redeem = app.buttons["broker-redeem"]
        revealInPanel(redeem, message: "the redeem button did not appear")
        redeem.tap()

        let redemption = app.staticTexts["broker-redemption"]
        revealInPanel(redemption, message: "the redemption result did not appear")
        XCTAssertEqual(redemption.label, "Authorized. The capability is consumed.")
    }

    func testSecretLifecycleEnrollmentFlow() {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        _ = openManagementSidebar(in: app)
        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.55))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.22))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        func revealInPanel(_ element: XCUIElement, message: String) {
            var swipes = 0
            while !element.exists && swipes < 8 {
                scrollPanelUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 2)
            }
            XCTAssertTrue(element.exists, message)
            while !element.isHittable && swipes < 12 {
                scrollPanelUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "\(message) (stayed offscreen)")
        }

        let secretsLink = app.buttons["management-secrets"]
        revealInPanel(secretsLink, message: "the secrets link did not appear")
        secretsLink.tap()
        XCTAssertTrue(
            app.navigationBars["Secrets"].waitForExistence(timeout: 20),
            "the secrets view did not open"
        )

        let hostField = app.textFields["recipient-host-name"]
        revealInPanel(hostField, message: "the recipient host field did not appear")
        hostField.tap()
        hostField.typeText("apc")

        let keyField = app.textFields["recipient-public-key"]
        revealInPanel(keyField, message: "the recipient key field did not appear")
        keyField.tap()
        keyField.typeText("age1" + String(repeating: "z", count: 58))

        let enroll = app.buttons["enroll-sops-recipient"]
        revealInPanel(enroll, message: "the enroll recipient button did not appear")
        enroll.tap()

        let applied = app.staticTexts["secret-lifecycle-change"]
        revealInPanel(applied, message: "the secret lifecycle receipt did not appear")
        XCTAssertEqual(applied.label, "Enrolled apc")
    }

    func testSecretMigrationFlow() {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        _ = openManagementSidebar(in: app)
        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.55))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.22))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        func revealInPanel(_ element: XCUIElement, message: String) {
            var swipes = 0
            while !element.exists && swipes < 8 {
                scrollPanelUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 2)
            }
            XCTAssertTrue(element.exists, message)
            while !element.isHittable && swipes < 12 {
                scrollPanelUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "\(message) (stayed offscreen)")
        }

        let secretsLink = app.buttons["management-secrets"]
        revealInPanel(secretsLink, message: "the secrets link did not appear")
        secretsLink.tap()
        XCTAssertTrue(
            app.navigationBars["Secrets"].waitForExistence(timeout: 20),
            "the secrets view did not open"
        )

        let migrate = app.buttons["migrate-legacy-secrets"]
        revealInPanel(migrate, message: "the legacy migration button did not appear")
        migrate.tap()

        let files = app.staticTexts["secret-migration-files"]
        revealInPanel(files, message: "the migration receipt did not appear")
        XCTAssertEqual(files.label, "Files: secrets/aphone.yaml, secrets/awsl.yaml")

        let hosts = app.staticTexts["secret-migration-hosts"]
        revealInPanel(hosts, message: "the verified hosts did not appear")
        XCTAssertEqual(hosts.label, "Verified Hosts: aphone, awsl")
    }

    func testBackupFlow() {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        _ = openManagementSidebar(in: app)
        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.55))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.22))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        func revealInPanel(_ element: XCUIElement, message: String) {
            var swipes = 0
            while !element.exists && swipes < 8 {
                scrollPanelUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 2)
            }
            XCTAssertTrue(element.exists, message)
            while !element.isHittable && swipes < 12 {
                scrollPanelUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "\(message) (stayed offscreen)")
        }

        let backupLink = app.buttons["management-backup"]
        revealInPanel(backupLink, message: "the backup link did not appear")
        backupLink.tap()
        XCTAssertTrue(
            app.navigationBars["Backup"].waitForExistence(timeout: 20),
            "the backup view did not open"
        )

        let create = app.buttons["create-backup"]
        revealInPanel(create, message: "the backup button did not appear")
        create.tap()

        let destination = app.staticTexts["backup-destination"]
        XCTAssertTrue(
            destination.waitForExistence(timeout: 20),
            "the backup receipt did not appear"
        )
        XCTAssertEqual(destination.label, "Destination: Local")

        let file = app.staticTexts["backup-file"]
        XCTAssertTrue(file.exists, "the backup file name did not appear")
        XCTAssertTrue(file.label.hasPrefix("File: anix-backup-"), file.label)
        XCTAssertTrue(file.label.hasSuffix(".json"), file.label)

        let count = app.staticTexts["backup-file-count"]
        XCTAssertEqual(count.label, "Files: 13")

        let fallback = app.staticTexts["backup-icloud-fallback"]
        XCTAssertTrue(fallback.exists, "the iCloud fallback explanation did not appear")
        XCTAssertTrue(
            fallback.label.contains("Local backup remains available."),
            fallback.label
        )
    }

    func testDriveBookmarkMountFlow() {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        _ = openManagementSidebar(in: app)
        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.55))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.22))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        func revealInPanel(_ element: XCUIElement, message: String) {
            var swipes = 0
            while !element.exists && swipes < 8 {
                scrollPanelUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 2)
            }
            XCTAssertTrue(element.exists, message)
            while !element.isHittable && swipes < 12 {
                scrollPanelUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "\(message) (stayed offscreen)")
        }

        let driveLink = app.buttons["management-drive-bookmarks"]
        revealInPanel(driveLink, message: "the drive mounts link did not appear")
        driveLink.tap()
        XCTAssertTrue(
            app.navigationBars["Drive Mounts"].waitForExistence(timeout: 20),
            "the drive mounts view did not open"
        )
        XCTAssertTrue(
            app.buttons["add-drive-bookmark"].waitForExistence(timeout: 10),
            "the folder bookmark button did not appear"
        )

        let documentMount = app.staticTexts["drive-mount-drive-documents"]
        XCTAssertTrue(
            documentMount.waitForExistence(timeout: 20),
            "the seeded Drive bookmark did not appear"
        )
        XCTAssertEqual(documentMount.label, "Drive Documents")

        let staleStatus = app.staticTexts["drive-status-drive-shared"]
        XCTAssertTrue(
            staleStatus.waitForExistence(timeout: 10),
            "the stale bookmark status did not appear"
        )
        XCTAssertEqual(staleStatus.label, "Bookmark is stale — refresh access.")

        let refresh = app.buttons["refresh-drive-drive-shared"]
        XCTAssertTrue(
            refresh.waitForExistence(timeout: 10),
            "the bookmark refresh button did not appear"
        )
        refresh.tap()

        let readyStatus = app.staticTexts.matching(
            NSPredicate(
                format: "identifier == 'drive-status-drive-shared' AND label == 'Security-scoped access ready'"
            )
        ).firstMatch
        XCTAssertTrue(
            readyStatus.waitForExistence(timeout: 20),
            "refreshing the bookmark did not clear its stale state"
        )
    }

    func testClipboardFlow() {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        _ = openManagementSidebar(in: app)
        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.55))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.22))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        func revealInPanel(_ element: XCUIElement, message: String) {
            var swipes = 0
            while !element.exists && swipes < 10 {
                scrollPanelUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 2)
            }
            XCTAssertTrue(element.exists, message)
            while !element.isHittable && swipes < 12 {
                scrollPanelUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "\(message) (stayed offscreen)")
        }

        let clipboardLink = app.buttons["management-clipboard"]
        revealInPanel(clipboardLink, message: "the clipboard link did not appear")
        clipboardLink.tap()
        XCTAssertTrue(
            app.navigationBars["Clipboard"].waitForExistence(timeout: 20),
            "the clipboard view did not open"
        )

        let current = app.staticTexts["clipboard-current"]
        XCTAssertTrue(
            current.waitForExistence(timeout: 20),
            "the shared clipboard text did not appear"
        )
        XCTAssertEqual(current.label, "Shared clipboard: anix fixture clipboard")

        let copyDraft = app.buttons["copy-draft"]
        XCTAssertTrue(copyDraft.waitForExistence(timeout: 10), "copy draft did not appear")
        copyDraft.tap()

        let clearClipboard = app.buttons["clear-clipboard"]
        XCTAssertTrue(
            clearClipboard.waitForExistence(timeout: 10),
            "clear clipboard did not appear"
        )
        clearClipboard.tap()

        let empty = app.staticTexts.matching(
            NSPredicate(format: "label == 'Shared clipboard is empty'")
        ).firstMatch
        XCTAssertTrue(
            empty.waitForExistence(timeout: 20),
            "clearing the shared clipboard was not reflected"
        )

        let entry = app.staticTexts["clipboard-entry-0"]
        var swipes = 0
        while !entry.exists && swipes < 8 {
            scrollPanelUp()
            swipes += 1
            _ = entry.waitForExistence(timeout: 2)
        }
        XCTAssertTrue(entry.exists, "the copied clipboard history entry did not appear")
        XCTAssertEqual(entry.label, "anix fixture clipboard")

        let source = app.staticTexts["clipboard-source-0"]
        XCTAssertTrue(source.exists, "the clipboard history source did not appear")
        XCTAssertEqual(source.label, "Host clipboard")
    }

    func testNotificationsFlow() {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        _ = openManagementSidebar(in: app)
        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.55))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.22))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        func revealInPanel(_ element: XCUIElement, message: String) {
            var swipes = 0
            while !element.exists && swipes < 10 {
                scrollPanelUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 2)
            }
            XCTAssertTrue(element.exists, message)
            while !element.isHittable && swipes < 14 {
                scrollPanelUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "\(message) (stayed offscreen)")
        }

        let notificationsLink = app.buttons["management-notifications"]
        revealInPanel(notificationsLink, message: "the notifications link did not appear")
        notificationsLink.tap()
        XCTAssertTrue(
            app.navigationBars["Notifications"].waitForExistence(timeout: 20),
            "the notifications view did not open"
        )

        let authorization = app.staticTexts["notification-authorization"]
        XCTAssertTrue(
            authorization.waitForExistence(timeout: 20),
            "the notification authorization status did not appear"
        )
        XCTAssertEqual(authorization.label, "Authorization: Not Determined")

        app.buttons["request-notifications"].tap()
        let authorized = NSPredicate(format: "label == 'Authorization: Authorized'")
        let authorizedExpectation = expectation(for: authorized, evaluatedWith: authorization)
        wait(for: [authorizedExpectation], timeout: 20)

        app.buttons["send-notification"].tap()
        let entry = app.staticTexts["notification-entry-0"]
        XCTAssertTrue(
            entry.waitForExistence(timeout: 20),
            "the delivered notification did not appear"
        )
        XCTAssertEqual(entry.label, "anix")
        XCTAssertEqual(
            app.staticTexts["notification-entry-body-0"].label,
            "Bootstrap finished."
        )

        let clear = app.buttons["clear-notifications"]
        if !clear.exists {
            scrollPanelUp()
        }
        XCTAssertTrue(clear.waitForExistence(timeout: 10), "the clear button did not appear")
        clear.tap()
        XCTAssertTrue(
            app.staticTexts["notifications-empty"].waitForExistence(timeout: 20),
            "the delivered notification was not cleared"
        )
    }

    func testCapabilityFallbackStates() throws {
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

        _ = openManagementSidebar(in: app)

        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.58))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.22))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        func revealInPanel(_ element: XCUIElement, message: String) {
            var swipes = 0
            while !element.exists && swipes < 8 {
                scrollPanelUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 2)
            }
            XCTAssertTrue(element.exists, message)
            while !element.isHittable && swipes < 12 {
                scrollPanelUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "\(message) (stayed offscreen)")
        }

        let runtimeLink = app.buttons["management-runtime-settings"]
        revealInPanel(runtimeLink, message: "the runtime settings link did not appear")
        runtimeLink.tap()
        XCTAssertTrue(
            app.navigationBars["Runtime Settings"].waitForExistence(timeout: 20),
            "the runtime settings view did not open"
        )

        func scrollSettingsUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.78))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.25))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        func revealCapability(_ identifier: String, message: String) -> XCUIElement {
            let element = app.descendants(matching: .any)
                .matching(identifier: identifier)
                .firstMatch
            var swipes = 0
            while !element.exists && swipes < 16 {
                scrollSettingsUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 1)
            }
            XCTAssertTrue(element.exists, message)
            while !element.isHittable && swipes < 20 {
                scrollSettingsUp()
                swipes += 1
            }
            XCTAssertTrue(element.isHittable, "\(message) (stayed offscreen)")
            return element
        }

        let cloudKit = revealCapability(
            "capability-cloudKit",
            message: "the CloudKit capability row did not appear"
        )
        XCTAssertTrue(cloudKit.label.contains("Unavailable"))
        XCTAssertTrue(cloudKit.label.contains("paid developer profile"))

        let appGroups = revealCapability(
            "capability-appGroups",
            message: "the App Groups capability row did not appear"
        )
        XCTAssertTrue(appGroups.label.contains("Degraded"))
        XCTAssertTrue(appGroups.label.contains("App container only"))
    }

    func testMediaSession() throws {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture", "-anixSkipBootstrap", "-anixFixtureInventory"]
        app.launch()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )

        _ = openManagementSidebar(in: app)
        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.72))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.32))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        let mediaLink = app.buttons["management-media"]
        var swipes = 0
        while !mediaLink.exists && swipes < 8 {
            scrollPanelUp()
            swipes += 1
            _ = mediaLink.waitForExistence(timeout: 2)
        }
        XCTAssertTrue(mediaLink.exists, "the media link did not appear")
        while !mediaLink.isHittable && swipes < 12 {
            scrollPanelUp()
            swipes += 1
            _ = mediaLink.waitForExistence(timeout: 1)
        }
        XCTAssertTrue(mediaLink.isHittable, "the media link stayed offscreen")
        mediaLink.tap()

        XCTAssertTrue(
            app.navigationBars["Media"].waitForExistence(timeout: 20),
            "the media view did not open"
        )

        let title = app.staticTexts["media-title"]
        XCTAssertTrue(
            title.waitForExistence(timeout: 10),
            "the fixture now playing title did not appear"
        )
        XCTAssertEqual(title.label, "Northwind Systems Theme")

        let state = app.descendants(matching: .any)
            .matching(identifier: "media-state")
            .firstMatch
        XCTAssertTrue(
            state.waitForExistence(timeout: 10),
            "the media playback state did not appear"
        )
        XCTAssertEqual(state.label, "Playing")

        let toggle = app.buttons["media-toggle-play"]
        XCTAssertTrue(toggle.waitForExistence(timeout: 10), "the play pause button did not appear")
        toggle.tap()

        let paused = XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "label == %@", "Paused"),
            object: state
        )
        XCTAssertEqual(
            XCTWaiter().wait(for: [paused], timeout: 10),
            .completed,
            "the media playback state did not pause"
        )

        let lastCommand = app.descendants(matching: .any)
            .matching(identifier: "media-last-command")
            .firstMatch
        XCTAssertTrue(
            lastCommand.waitForExistence(timeout: 10),
            "the remote command record did not appear"
        )
        XCTAssertTrue(
            lastCommand.label.contains("Toggle Play/Pause"),
            "the remote command record did not name the toggle command: \(lastCommand.label)"
        )

        let mediaAttachment = XCTAttachment(screenshot: app.screenshot())
        mediaAttachment.name = "media-session"
        mediaAttachment.lifetime = .keepAlways
        add(mediaAttachment)

        let clear = app.buttons["media-clear"]
        XCTAssertTrue(clear.waitForExistence(timeout: 10), "the clear now playing button did not appear")
        var clearSwipes = 0
        while !clear.isHittable && clearSwipes < 10 {
            scrollPanelUp()
            clearSwipes += 1
            _ = clear.waitForExistence(timeout: 1)
        }
        XCTAssertTrue(clear.isHittable, "the clear now playing button stayed offscreen")
        clear.tap()

        let empty = app.descendants(matching: .any)
            .matching(identifier: "media-empty")
            .firstMatch
        XCTAssertTrue(
            empty.waitForExistence(timeout: 10),
            "the empty media state did not appear after clearing"
        )
    }

    func testWorstCaseLayout() throws {
        let app = XCUIApplication()
        app.launchArguments = [
            "-anixFixture",
            "-anixSkipBootstrap",
            "-anixFixtureInventory",
            "-anixWorstCase",
        ]
        app.launch()

        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the shell did not appear"
        )
        XCTAssertTrue(
            app.staticTexts["awsl"].waitForExistence(timeout: 10),
            "the worst-case host list did not load"
        )

        let launcherAttachment = XCTAttachment(screenshot: app.screenshot())
        launcherAttachment.name = "worst-case-launcher"
        launcherAttachment.lifetime = .keepAlways
        add(launcherAttachment)

        XCTAssertTrue(
            app.buttons["commandPaletteButton"].waitForExistence(timeout: 10),
            "the command palette button did not appear"
        )
        if !app.buttons["managementSidebarButton"].waitForExistence(timeout: 3) {
            XCTAssertTrue(
                app.buttons["More"].waitForExistence(timeout: 10),
                "the compact more menu did not appear"
            )
        }

        // The workspace card is a Button, so SwiftUI may flatten its label
        // into the button instead of exposing a separate static text. Match
        // any element whose accessibility label contains the workspace name
        // rather than depending on the exact element type or truncation.
        let activeWorkspace = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS %@", "Aleksandra"))
            .firstMatch
        XCTAssertTrue(
            activeWorkspace.waitForExistence(timeout: 10),
            "the long active workspace name did not appear"
        )
        XCTAssertTrue(
            activeWorkspace.label.contains("研究と開発"),
            "the active workspace label lost its Unicode name: \(activeWorkspace.label)"
        )

        _ = openManagementSidebar(in: app)
        XCTAssertTrue(
            app.staticTexts["Config Repository"].exists,
            "the management sidebar did not show the config repository section"
        )
        XCTAssertTrue(
            app.buttons["management-host-manager"].waitForExistence(timeout: 10),
            "the host manager link did not appear"
        )

        let sidebarAttachment = XCTAttachment(screenshot: app.screenshot())
        sidebarAttachment.name = "worst-case-management-sidebar"
        sidebarAttachment.lifetime = .keepAlways
        add(sidebarAttachment)

        func scrollPanelUp() {
            let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.72))
            let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.32))
            start.press(forDuration: 0.05, thenDragTo: end)
        }

        let repositories = app.buttons["management-repositories"]
        var swipes = 0
        while !repositories.exists && swipes < 6 {
            scrollPanelUp()
            swipes += 1
            _ = repositories.waitForExistence(timeout: 2)
        }
        XCTAssertTrue(
            repositories.waitForExistence(timeout: 10),
            "the manage repositories link did not appear"
        )
        while !repositories.isHittable && swipes < 10 {
            scrollPanelUp()
            swipes += 1
        }
        XCTAssertTrue(
            repositories.isHittable,
            "the manage repositories link stayed offscreen"
        )
    }
    func testFilesShareFlow() throws {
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

        let filesButton = app.buttons["Files"]
        XCTAssertTrue(
            filesButton.waitForExistence(timeout: 10),
            "the Files button did not appear"
        )
        filesButton.tap()

        let readme = app.buttons.matching(identifier: "file-entry-/home/guest/README.md").firstMatch
        XCTAssertTrue(
            readme.waitForExistence(timeout: 15),
            "the fixture guest home did not load"
        )

        let share = app.buttons["files-share"]
        XCTAssertTrue(
            share.waitForExistence(timeout: 10),
            "the toolbar share button did not appear"
        )
        XCTAssertTrue(share.isEnabled, "the toolbar share button was disabled")
        share.tap()

        let shareSheet = app.otherElements["ActivityListView"]
        XCTAssertTrue(
            shareSheet.waitForExistence(timeout: 15),
            "the system share list did not appear"
        )

        let attachment = XCTAttachment(screenshot: app.screenshot())
        attachment.name = "files-share-sheet"
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    func testWizardRecoveryQRFlow() throws {
        let app = XCUIApplication()
        app.launchArguments = ["-anixFixture"]
        app.launch()

        XCTAssertTrue(
            app.staticTexts["Choose a config repository"].waitForExistence(timeout: 20),
            "the first-run wizard did not open"
        )
        let createRepository = app.buttons["Create Repository"]
        XCTAssertTrue(
            createRepository.waitForExistence(timeout: 10),
            "the create repository button did not appear"
        )
        createRepository.tap()

        XCTAssertTrue(
            app.staticTexts["Name this device"].waitForExistence(timeout: 10),
            "the host name step did not appear"
        )
        let hostContinue = app.buttons["wizard-host-continue"]
        XCTAssertTrue(
            hostContinue.waitForExistence(timeout: 10),
            "the host name continue button did not appear"
        )
        hostContinue.tap()

        XCTAssertTrue(
            app.staticTexts["Device age key"].waitForExistence(timeout: 10),
            "the device key step did not appear"
        )
        func reveal(_ element: XCUIElement, _ message: String) {
            var swipes = 0
            while !element.isHittable && swipes < 6 {
                app.swipeUp()
                swipes += 1
                _ = element.waitForExistence(timeout: 1)
            }
            XCTAssertTrue(element.isHittable, message)
        }

        let generateKey = app.buttons["Generate Device Key"]
        XCTAssertTrue(
            generateKey.waitForExistence(timeout: 10),
            "the generate device key button did not appear"
        )
        reveal(generateKey, "the generate device key button stayed offscreen")
        generateKey.tap()

        let qrCode = app.descendants(matching: .any)
            .matching(identifier: "recovery-qr-code")
            .firstMatch
        XCTAssertTrue(
            qrCode.waitForExistence(timeout: 15),
            "the recovery QR code did not appear"
        )
        XCTAssertEqual(
            app.staticTexts["recovery-code-payload"].label,
            "anix-age:fixture-device-key",
            "the recovery payload was not shown"
        )
        let qrAttachment = XCTAttachment(screenshot: app.screenshot())
        qrAttachment.name = "wizard-recovery-qr"
        qrAttachment.lifetime = .keepAlways
        add(qrAttachment)

        let keyContinue = app.buttons["wizard-continue"]
        XCTAssertTrue(
            keyContinue.waitForExistence(timeout: 10),
            "the device key continue button did not appear"
        )
        reveal(keyContinue, "the device key continue button stayed offscreen")
        keyContinue.tap()

        XCTAssertTrue(
            app.buttons["Open anix"].waitForExistence(timeout: 20),
            "the wizard did not finish bootstrapping"
        )
        XCTAssertFalse(qrCode.exists, "the recovery QR remained visible after continue")
        app.buttons["Open anix"].tap()
        XCTAssertTrue(
            app.staticTexts["Workspaces"].waitForExistence(timeout: 20),
            "the desktop did not open after the wizard"
        )
    }

}
