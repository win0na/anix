import Testing
@testable import AnixCore

@Test func runtimeStatusStartsUnavailable() {
    #expect(AnixCore.runtimeStatus == .unavailable)
}

@Test func versionIsNotEmpty() {
    #expect(!AnixCore.version.isEmpty)
}
