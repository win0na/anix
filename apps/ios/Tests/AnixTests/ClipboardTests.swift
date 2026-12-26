#if DEBUG
import Foundation
import Testing
@testable import AnixShell

@MainActor
@Suite("Clipboard")
struct ClipboardTests {
    @Test func policyRejectsEmptyAndOversizedText() throws {
        #expect(try ClipboardPolicy.validate("hello") == "hello")

        do {
            _ = try ClipboardPolicy.validate("")
            Issue.record("empty clipboard text should fail")
        } catch let error as ClipboardError {
            #expect(error == .emptyText)
        }

        do {
            _ = try ClipboardPolicy.validate(
                String(repeating: "a", count: ClipboardPolicy.maxTextBytes + 1)
            )
            Issue.record("oversized clipboard text should fail")
        } catch let error as ClipboardError {
            #expect(error == .textTooLarge(ClipboardPolicy.maxTextBytes))
        }

        let exact = String(repeating: "a", count: ClipboardPolicy.maxTextBytes)
        #expect(try ClipboardPolicy.validate(exact) == exact)
    }

    @Test func historyDedupesMovesToFrontAndCapsEntries() {
        var history = ClipboardHistory()
        let start = Date(timeIntervalSince1970: 1_000)

        let first = history.record("one", source: .guest, at: start)
        let second = history.record("two", source: .host, at: start.addingTimeInterval(1))
        #expect(history.entries.map(\.text) == ["two", "one"])
        #expect(first.source == .guest)
        #expect(second.source == .host)

        let moved = history.record(
            "one",
            source: .host,
            at: start.addingTimeInterval(2)
        )
        #expect(history.entries.map(\.text) == ["one", "two"])
        #expect(history.entries.first?.id == moved.id)
        #expect(history.entries.first?.source == .host)

        for index in 0..<(ClipboardPolicy.maxHistoryEntries + 5) {
            history.record(
                "item-\(index)",
                source: .guest,
                at: start.addingTimeInterval(Double(index) + 3)
            )
        }
        #expect(history.entries.count == ClipboardPolicy.maxHistoryEntries)
        #expect(history.entries.first?.text == "item-24")
        #expect(history.entries.last?.text == "item-5")

        let removed = history.entries[3].id
        history.remove(id: removed)
        #expect(history.entries.count == ClipboardPolicy.maxHistoryEntries - 1)
        #expect(!history.entries.contains { $0.id == removed })

        history.removeAll()
        #expect(history.entries.isEmpty)
    }

    @Test func modelCopiesPastesAndClearsSharedClipboard() {
        let service = FixtureClipboardService(initialText: "seed")
        let model = ClipboardModel(service: service)
        let now = Date(timeIntervalSince1970: 2_000)

        #expect(model.clipboardText == "seed")
        #expect(model.draftText == "seed")
        #expect(model.entries.isEmpty)

        model.draftText = "hello from host"
        #expect(model.copyDraft(at: now))
        #expect(model.clipboardText == "hello from host")
        #expect(model.entries.map(\.text) == ["hello from host"])
        #expect(model.entries.first?.source == .host)

        _ = try? service.writeText(
            "from guest",
            source: .guest,
            at: now.addingTimeInterval(1)
        )
        model.refresh()
        model.draftText = "second"
        #expect(model.copyDraft(at: now.addingTimeInterval(2)))
        #expect(model.entries.map(\.text) == ["second", "from guest", "hello from host"])

        let older = model.entries[1]
        #expect(model.copyEntry(older, at: now.addingTimeInterval(3)))
        #expect(model.entries.map(\.text) == ["from guest", "second", "hello from host"])
        #expect(model.entries.first?.source == .guest)

        model.draftText = ""
        #expect(model.pasteLatest())
        #expect(model.draftText == "from guest")

        model.clearClipboard()
        #expect(model.clipboardText == nil)
        #expect(!model.hasClipboardText)

        model.draftText = ""
        #expect(!model.copyDraft())
        #expect(model.errorMessage == "Enter text before copying to the clipboard.")

        #expect(!model.pasteLatest())
        #expect(model.errorMessage == "The shared clipboard is empty.")

        if let id = model.entries.first?.id {
            model.removeEntry(id: id)
        }
        model.clearHistory()
        #expect(model.entries.isEmpty)
    }

    @Test func unavailableClipboardReportsLinkError() {
        let model = ClipboardModel(service: UnavailableClipboardService())
        model.draftText = "cannot copy"

        #expect(model.clipboardText == nil)
        #expect(!model.copyDraft())
        #expect(
            model.errorMessage
                == "The clipboard service is not linked in this build."
        )
    }

    @Test func fixtureContainerStartsWithSharedClipboardText() {
        let container = FixtureContainer(
            arguments: ["-anixFixture", "-anixSkipBootstrap"]
        )

        #expect(container.clipboard.clipboardText() == "anix fixture clipboard")
        #expect(container.clipboard.entries().isEmpty)
    }
}
#endif
