#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Terminal tabs")
struct TerminalTabsTests {
    private func makeModel(
        service: any TerminalSessionServicing = FixtureTerminalService()
    ) -> TerminalTabsModel {
        TerminalTabsModel(service: service)
    }

    private func expectServiceError(
        _ operation: () async throws -> Void
    ) async -> Bool {
        do {
            try await operation()
            return false
        } catch is AnixServiceError {
            return true
        } catch {
            return false
        }
    }

    // MARK: Opening and selection

    @Test func startsEmptyAndOpensALocalShellTab() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)

        #expect(model.isEmpty)
        #expect(model.tabs.isEmpty)
        #expect(model.activeTabID == nil)
        #expect(model.activeTab == nil)
        #expect(!model.activeTabIsRunning)

        let opened = await model.openLocalTab()
        let id = try #require(opened)

        #expect(!model.isEmpty)
        #expect(model.tabs.map(\.id) == [id])
        #expect(model.activeTabID == id)
        #expect(model.activeTab?.kind == .local)
        #expect(model.activeTab?.title == "Local Shell")
        #expect(model.activeTab?.state == .running)
        #expect(model.activeTab?.exitCode == nil)
        #expect(model.activeTab?.output == FixtureTerminalService.localTranscript)
        #expect(model.errorMessage == nil)

        let localIDs = await service.openedLocalIDs
        #expect(localIDs == [id])
    }

    @Test func opensSSHTabsAndValidatesTargets() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)

        let empty = await model.openSSHTab(target: "   ")
        #expect(empty == nil)
        #expect(model.errorMessage == "Enter an SSH target.")
        #expect(model.tabs.isEmpty)

        let missingHost = await model.openSSHTab(target: "user@")
        #expect(missingHost == nil)
        #expect(model.errorMessage == "Enter a valid SSH host.")
        #expect(model.tabs.isEmpty)

        let missingUser = await model.openSSHTab(target: "@awsl")
        #expect(missingUser == nil)
        #expect(model.errorMessage == "Enter a valid SSH user.")

        let spaces = await model.openSSHTab(target: "user @awsl")
        #expect(spaces == nil)
        #expect(model.errorMessage == "SSH targets cannot contain spaces.")

        let multipleAt = await model.openSSHTab(target: "user@host@extra")
        #expect(multipleAt == nil)
        #expect(model.errorMessage == "Use user@host or host.")

        let invalidHost = await model.openSSHTab(target: "user@-host")
        #expect(invalidHost == nil)
        #expect(model.errorMessage == "Enter a valid SSH host.")

        let recordedTargets = await service.openedSSHTargets
        #expect(recordedTargets.isEmpty)

        let bareTarget = await model.openSSHTab(target: "  awsl  ")
        let bareID = try #require(bareTarget)
        #expect(model.activeTabID == bareID)
        #expect(model.activeTab?.kind == .ssh)
        #expect(model.activeTab?.target == "awsl")
        #expect(model.activeTab?.title == "awsl")
        #expect(model.activeTab?.state == .running)
        #expect(
            model.activeTab?.output == FixtureTerminalService.sshTranscript(for: "awsl")
        )
        #expect(model.errorMessage == nil)

        let userTarget = await model.openSSHTab(target: "guest@192.168.1.10")
        let userID = try #require(userTarget)
        #expect(model.activeTab?.target == "guest@192.168.1.10")
        #expect(model.activeTab?.title == "guest@192.168.1.10")
        #expect(model.tabs.map(\.id) == [bareID, userID])

        let targets = await service.openedSSHTargets
        #expect(targets[bareID] == "awsl")
        #expect(targets[userID] == "guest@192.168.1.10")
    }

    @Test func targetValidationAcceptsHostsAndRejectsInvalidForms() async {
        #expect(TerminalTarget.isValid("awsl"))
        #expect(TerminalTarget.isValid("guest@awsl"))
        #expect(TerminalTarget.isValid("guest@host.example.com"))
        #expect(TerminalTarget.isValid("root@10.0.0.5"))

        #expect(!TerminalTarget.isValid(""))
        #expect(!TerminalTarget.isValid("user@"))
        #expect(!TerminalTarget.isValid("@host"))
        #expect(!TerminalTarget.isValid("a@b@c"))
        #expect(!TerminalTarget.isValid("user host"))
        #expect(!TerminalTarget.isValid("user@host/path"))
        #expect(!TerminalTarget.isValid("-host"))
        #expect(!TerminalTarget.isValid("host-"))
        #expect(!TerminalTarget.isValid("host..name"))

        let throwsServiceError = await expectServiceError {
            _ = try TerminalTarget.normalized("")
        }
        #expect(throwsServiceError)
    }

    @Test func selectRenameAndCloseTabs() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)

        let opened139 = await model.openLocalTab()
        let first = try #require(opened139)
        let opened140 = await model.openSSHTab(target: "awsl")
        let second = try #require(opened140)
        let opened141 = await model.openLocalTab()
        let third = try #require(opened141)

        #expect(model.activeTabID == third)
        #expect(model.tabs.map(\.id) == [first, second, third])

        model.selectTab(first)
        #expect(model.activeTabID == first)

        model.selectTab(TerminalTabID())
        #expect(model.activeTabID == first)

        let renamed = model.renameTab(first, to: "  Build  ")
        #expect(renamed)
        #expect(model.tabs.first?.title == "Build")
        #expect(model.errorMessage == nil)

        let emptyRename = model.renameTab(first, to: "   ")
        #expect(!emptyRename)
        #expect(model.tabs.first?.title == "Build")
        #expect(model.errorMessage == "Enter a tab name.")

        let missingRename = model.renameTab(TerminalTabID(), to: "Other")
        #expect(!missingRename)
        #expect(model.errorMessage == "The terminal tab no longer exists.")

        model.selectTab(second)
        await model.closeTab(second)
        #expect(model.tabs.map(\.id) == [first, third])
        #expect(model.activeTabID == third)

        await model.closeTab(third)
        #expect(model.tabs.map(\.id) == [first])
        #expect(model.activeTabID == first)

        await model.closeTab(TerminalTabID())
        #expect(model.tabs.map(\.id) == [first])

        await model.closeTab(first)
        #expect(model.isEmpty)
        #expect(model.tabs.isEmpty)
        #expect(model.activeTabID == nil)
        #expect(model.activeTab == nil)

        let closed = await service.closedIDs
        #expect(closed == [second, third, first])
        let openCount = await service.openSessionCount
        #expect(openCount == 0)
    }

    // MARK: Input and output

    @Test func submitInputEchoesLinesAndDrainsFixtureOutput() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)
        let opened195 = await model.openLocalTab()
        let id = try #require(opened195)

        model.inputText = "echo hello"
        let submitted = await model.submitInput()
        #expect(submitted)
        #expect(model.inputText.isEmpty)
        #expect(
            model.activeTab?.output
                == FixtureTerminalService.localTranscript
                + "echo hello\nhello\n"
                + FixtureTerminalService.localPrompt
        )
        #expect(model.errorMessage == nil)

        let echoed = await model.submitInput("pwd")
        #expect(echoed)
        #expect(model.activeTab?.output.hasSuffix("/home/guest\n\(FixtureTerminalService.localPrompt)") == true)

        let inputs = await service.writtenInputs[id]
        #expect(inputs == ["echo hello\n", "pwd\n"])
    }

    @Test func emptySubmissionSendsANewlineAndNextPrompt() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)
        let opened220 = await model.openLocalTab()
        let id = try #require(opened220)
        let before = try #require(model.activeTab).output

        let submitted = await model.submitInput("")
        #expect(submitted)
        #expect(model.activeTab?.output == before + "\n" + FixtureTerminalService.localPrompt)

        let inputs = await service.writtenInputs[id]
        #expect(inputs == ["\n"])
    }

    @Test func controlKeysSendControlSequences() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)
        let opened234 = await model.openLocalTab()
        let id = try #require(opened234)

        #expect(TerminalKey.controlC.sequence == "\u{03}")
        #expect(TerminalKey.tab.sequence == "\t")
        #expect(TerminalKey.escape.sequence == "\u{1B}")

        await model.sendKey(.controlC)
        #expect(
            model.activeTab?.output
                == FixtureTerminalService.localTranscript
                + "^C\n"
                + FixtureTerminalService.localPrompt
        )

        let beforeTab = model.activeTab?.output
        await model.sendKey(.tab)
        #expect(model.activeTab?.output == beforeTab)
        await model.sendKey(.escape)
        #expect(model.activeTab?.output == beforeTab)

        let inputs = await service.writtenInputs[id]
        #expect(inputs == ["\u{03}", "\t", "\u{1B}"])
    }

    @Test func exitCommandsSetExitStateAndStopInput() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)
        let opened261 = await model.openLocalTab()
        let id = try #require(opened261)

        let exited = await model.submitInput("exit")
        #expect(exited)
        #expect(model.activeTab?.state == .exited(0))
        #expect(model.activeTab?.exitCode == 0)
        #expect(model.activeTab?.output.hasSuffix("exit\nlogout\n") == true)

        let rejected = await model.submitInput("ls")
        #expect(!rejected)
        #expect(model.errorMessage == "This terminal tab is not running.")
        #expect(model.activeTab?.state == .exited(0))

        await model.sendKey(.controlC)
        #expect(model.errorMessage == "This terminal tab is not running.")
        let inputs = await service.writtenInputs[id]
        #expect(inputs == ["exit\n"])
    }

    @Test func exitCodeIsCarriedFromTheService() async throws {
        let model = makeModel()
        _ = await model.openLocalTab()

        let submitted = await model.submitInput("exit 7")
        #expect(submitted)
        #expect(model.activeTab?.state == .exited(7))
        #expect(model.activeTab?.exitCode == 7)
    }

    @Test func drainPollsBufferedOutputWithoutDuplicates() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)
        let opened293 = await model.openLocalTab()
        let id = try #require(opened293)
        let before = try #require(model.activeTab).output

        try await service.write("pwd\n", to: id)
        #expect(model.activeTab?.output == before)

        await model.drainOutput(for: id)
        let drained = try #require(model.activeTab).output
        #expect(
            drained
                == before + "/home/guest\n" + FixtureTerminalService.localPrompt
        )

        await model.drainOutput(for: id)
        #expect(model.activeTab?.output == drained)

        await model.drainOutput()
        #expect(model.activeTab?.output == drained)
    }

    @Test func pollingDrainsEveryRunningTab() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)
        let opened316 = await model.openLocalTab()
        let first = try #require(opened316)
        let opened317 = await model.openSSHTab(target: "awsl")
        let second = try #require(opened317)

        try await service.write("pwd\n", to: first)
        try await service.write("pwd\n", to: second)

        await model.drainOutput()

        #expect(model.tabs[0].output.hasSuffix("/home/guest\n\(FixtureTerminalService.localPrompt)"))
        #expect(
            model.tabs[1].output.hasSuffix(
                "/home/guest\n\(FixtureTerminalService.sshPrompt(for: "awsl"))"
            )
        )
    }

    // MARK: Resize

    @Test func resizeUpdatesTabGeometryAndReportsToService() async throws {
        let service = FixtureTerminalService()
        let model = makeModel(service: service)
        let opened337 = await model.openLocalTab()
        let id = try #require(opened337)

        #expect(model.activeTab?.size == TerminalSize(columns: 80, rows: 24))

        await model.resize(id, columns: 120, rows: 40)
        #expect(model.activeTab?.size == TerminalSize(columns: 120, rows: 40))
        #expect(model.errorMessage == nil)

        await model.resize(id, columns: 120, rows: 40)
        await model.resizeActive(columns: 100, rows: 30)
        #expect(model.activeTab?.size == TerminalSize(columns: 100, rows: 30))

        let sizes = await service.resizedSizes[id]
        #expect(
            sizes == [
                TerminalSize(columns: 120, rows: 40),
                TerminalSize(columns: 100, rows: 30),
            ]
        )

        await model.resize(id, columns: 0, rows: 40)
        #expect(model.errorMessage == "Terminal size must be positive.")
        #expect(model.activeTab?.size == TerminalSize(columns: 100, rows: 30))
    }

    // MARK: Errors

    @Test func unavailableServiceReportsFailureWithoutFakeSuccess() async throws {
        let model = makeModel(service: UnavailableTerminalService())

        let opened = await model.openLocalTab()
        let id = try #require(opened)
        let unavailable = "The terminal service is not linked in this build."

        #expect(model.activeTab?.state == .failed(unavailable))
        #expect(model.activeTab?.exitCode == nil)
        #expect(model.errorMessage == unavailable)
        #expect(model.tabs.count == 1)

        let submitted = await model.submitInput("ls")
        #expect(!submitted)
        #expect(model.errorMessage == "This terminal tab is not running.")

        let sshOpened = await model.openSSHTab(target: "awsl")
        let sshID = try #require(sshOpened)
        #expect(model.activeTabID == sshID)
        #expect(model.activeTab?.state == .failed(unavailable))
        #expect(model.errorMessage == unavailable)

        await model.closeTab(id)
        await model.closeTab(sshID)
        #expect(model.isEmpty)
    }

    @Test func fixtureOpenFailureCreatesFailedTab() async throws {
        let service = FixtureTerminalService(
            behavior: FixtureTerminalBehavior(failsOpen: true)
        )
        let model = makeModel(service: service)

        let opened = await model.openLocalTab()
        let id = try #require(opened)
        #expect(model.activeTab?.state == .failed("The fixture terminal could not open a local shell."))
        #expect(model.errorMessage == "The fixture terminal could not open a local shell.")

        let sshOpened = await model.openSSHTab(target: "awsl")
        let sshID = try #require(sshOpened)
        #expect(model.activeTab?.state == .failed("The fixture terminal could not open an SSH session."))
        #expect(model.errorMessage == "The fixture terminal could not open an SSH session.")

        await model.closeTab(id)
        await model.closeTab(sshID)
        #expect(model.isEmpty)
        let closed = await service.closedIDs
        #expect(closed.isEmpty)
    }

    @Test func fixtureWriteFailureMarksTabFailed() async throws {
        let service = FixtureTerminalService(
            behavior: FixtureTerminalBehavior(failsWrite: true)
        )
        let model = makeModel(service: service)
        let opened419 = await model.openLocalTab()
        let id = try #require(opened419)
        let before = try #require(model.activeTab).output

        let submitted = await model.submitInput("ls")
        #expect(!submitted)
        #expect(model.activeTab?.state == .failed("The fixture terminal could not write input."))
        #expect(model.errorMessage == "The fixture terminal could not write input.")
        #expect(model.activeTab?.output == before)
        #expect(model.activeTab?.exitCode == nil)

        await model.closeTab(id)
        #expect(model.isEmpty)
        let closed = await service.closedIDs
        #expect(closed == [id])
    }

    @Test func fixtureReadFailureMarksTabFailedAndCloseStillCleansUp() async throws {
        let service = FixtureTerminalService(
            behavior: FixtureTerminalBehavior(failsRead: true)
        )
        let model = makeModel(service: service)
        let opened = await model.openLocalTab()
        let id = try #require(opened)

        #expect(model.activeTab?.state == .failed("The fixture terminal could not read output."))
        #expect(model.errorMessage == "The fixture terminal could not read output.")

        await model.closeTab(id)
        #expect(model.isEmpty)
        let closed = await service.closedIDs
        #expect(closed == [id])
        let openCount = await service.openSessionCount
        #expect(openCount == 0)
    }

    @Test func fixtureResizeFailureIsReportedButSessionStaysRunning() async throws {
        let service = FixtureTerminalService(
            behavior: FixtureTerminalBehavior(failsResize: true)
        )
        let model = makeModel(service: service)
        let opened459 = await model.openLocalTab()
        let id = try #require(opened459)

        await model.resize(id, columns: 132, rows: 43)

        #expect(model.errorMessage == "The fixture terminal could not resize.")
        #expect(model.activeTab?.state == .running)
        #expect(model.activeTab?.size == TerminalSize(columns: 132, rows: 43))
    }

    @Test func fixtureCloseFailureRemovesTabAndReportsTheError() async throws {
        let service = FixtureTerminalService(
            behavior: FixtureTerminalBehavior(failsClose: true)
        )
        let model = makeModel(service: service)
        let opened473 = await model.openLocalTab()
        let id = try #require(opened473)

        await model.closeTab(id)

        #expect(model.isEmpty)
        #expect(model.activeTabID == nil)
        #expect(model.errorMessage == "The fixture terminal could not close the session.")
        let closed = await service.closedIDs
        #expect(closed.isEmpty)
        let openCount = await service.openSessionCount
        #expect(openCount == 1)
    }

    @Test func inputWithoutATabReportsAnError() async {
        let model = makeModel()

        let submitted = await model.submitInput("ls")
        #expect(!submitted)
        #expect(model.errorMessage == "Open a terminal tab first.")

        model.dismissError()
        await model.sendKey(.escape)
        #expect(model.errorMessage == "Open a terminal tab first.")
    }

    // MARK: Fixture behavior

    @Test func fixtureServiceValidatesRequestsAndRecordsCalls() async throws {
        let service = FixtureTerminalService()
        let id = TerminalTabID()
        let unknown = TerminalTabID()
        let missingTarget = await expectServiceError {
            try await service.openSSH(id: TerminalTabID(), target: " ")
        }
        #expect(missingTarget)

        try await service.openLocalShell(id: id)
        let duplicate = await expectServiceError {
            try await service.openLocalShell(id: id)
        }
        #expect(duplicate)

        let firstRead = try await service.readOutput(from: id)
        #expect(firstRead == TerminalSessionOutput(output: FixtureTerminalService.localTranscript))
        let emptyRead = try await service.readOutput(from: id)
        #expect(emptyRead == TerminalSessionOutput())

        try await service.write("echo hi\n", to: id)
        let echoRead = try await service.readOutput(from: id)
        #expect(
            echoRead
                == TerminalSessionOutput(
                    output: "hi\n\(FixtureTerminalService.localPrompt)"
                )
        )

        try await service.resize(id: id, size: TerminalSize(columns: 90, rows: 25))
        let sizes = await service.resizedSizes[id]
        #expect(sizes == [TerminalSize(columns: 90, rows: 25)])

        let unknownWrite = await expectServiceError {
            try await service.write("ls\n", to: unknown)
        }
        #expect(unknownWrite)
        let unknownRead = await expectServiceError {
            _ = try await service.readOutput(from: unknown)
        }
        #expect(unknownRead)
        let unknownResize = await expectServiceError {
            try await service.resize(id: unknown, size: TerminalSize(columns: 80, rows: 24))
        }
        #expect(unknownResize)

        try await service.close(id: id)
        let inputs = await service.writtenInputs[id]
        #expect(inputs == ["echo hi\n"])
        let closed = await service.closedIDs
        #expect(closed == [id])

        let readAfterClose = await expectServiceError {
            _ = try await service.readOutput(from: id)
        }
        #expect(readAfterClose)

        try await service.close(id: id)
        let closedAgain = await service.closedIDs
        #expect(closedAgain == [id])
    }

    @Test func fixtureTranscriptsAreDeterministicAcrossInstances() async throws {
        let first = FixtureTerminalService()
        let second = FixtureTerminalService()
        let firstID = TerminalTabID()
        let secondID = TerminalTabID()

        try await first.openSSH(id: firstID, target: "guest@awsl")
        try await second.openSSH(id: secondID, target: "guest@awsl")

        let firstBanner = try await first.readOutput(from: firstID)
        let secondBanner = try await second.readOutput(from: secondID)
        #expect(firstBanner == secondBanner)
        #expect(
            firstBanner.output
                == FixtureTerminalService.sshTranscript(for: "guest@awsl")
        )

        try await first.write("whoami\n", to: firstID)
        try await second.write("whoami\n", to: secondID)
        let firstReply = try await first.readOutput(from: firstID)
        let secondReply = try await second.readOutput(from: secondID)
        #expect(firstReply == secondReply)
        #expect(
            firstReply.output
                == "guest\n\(FixtureTerminalService.sshPrompt(for: "guest@awsl"))"
        )
    }

    @Test func fixtureExitCreatesExitedState() async throws {
        let service = FixtureTerminalService()
        let id = TerminalTabID()
        try await service.openLocalShell(id: id)
        _ = try await service.readOutput(from: id)

        try await service.write("exit 42\n", to: id)
        let output = try await service.readOutput(from: id)
        #expect(output == TerminalSessionOutput(output: "logout\n", exitCode: 42))

        let writeAfterExit = await expectServiceError {
            try await service.write("ls\n", to: id)
        }
        #expect(writeAfterExit)
    }

    @Test func fixtureTerminalLaunchArgumentOptsIn() async throws {
        let options = LaunchOptions(arguments: ["anix", "-anixFixtureTerminal"])
        #expect(options.fixtureTerminal)
        #expect(options.useFixtures)

        let fixtures = FixtureContainer(arguments: ["anix", "-anixFixtureTerminal"])
        let model = fixtures.makeModel()
        let tabs = TerminalTabsModel(service: model.terminal)
        let opened614 = await tabs.openLocalTab()
        let id = try #require(opened614)
        #expect(tabs.activeTabID == id)
        #expect(tabs.activeTab?.state == .running)

        let plainFixtures = FixtureContainer(arguments: ["anix", "-anixFixture"])
        let plainModel = plainFixtures.makeModel()
        let plainTabs = TerminalTabsModel(service: plainModel.terminal)
        _ = await plainTabs.openLocalTab()
        #expect(plainTabs.activeTab?.state == .failed("The terminal service is not linked in this build."))
    }

    @Test func existingLaunchArgumentsStillSelectFixtures() {
        let options = LaunchOptions(arguments: [
            "anix",
            "-anixFixture",
            "-anixSkipBootstrap",
            "-anixFixtureInventory",
            "-anixDisableNetwork",
        ])
        #expect(options.useFixtures)
        #expect(!options.fixtureTerminal)
        #expect(options.skipBootstrap)
        #expect(options.fixtureInventory)
        #expect(options.disableNetwork)
    }
}
#endif
