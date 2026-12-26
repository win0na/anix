import Foundation
import Observation

/// Editable account defaults with local save and entitlement-gated sync.
@MainActor
@Observable
public final class AccountDefaultsModel {
    private let store: any AccountDefaultsStoring
    private let clock: (any Clock)?
    private var savedDocument = AccountDefaultsDocument()

    public private(set) var document = AccountDefaultsDocument()
    public private(set) var availability: AccountDefaultsSyncAvailability =
        .localOnly(reason: AccountDefaultsSync.localOnlyReason)
    public private(set) var lastSyncResult: AccountDefaultsSyncResult?
    public private(set) var errorMessage: String?
    public private(set) var isLoading = false
    public private(set) var isSaving = false
    public private(set) var isSyncing = false
    public private(set) var hasLoaded = false

    public init(store: any AccountDefaultsStoring, clock: (any Clock)? = nil) {
        self.store = store
        self.clock = clock
    }

    public var isDirty: Bool {
        document != savedDocument
    }

    public var isBusy: Bool {
        isLoading || isSaving || isSyncing
    }

    public var conflictCopyKeys: [String] {
        lastSyncResult?.conflictCopyKeys ?? []
    }

    public func value(for field: AccountDefaultField) -> AccountDefaultValue? {
        document.value(for: field)
    }

    public func load() async {
        guard !isBusy else { return }
        isLoading = true
        errorMessage = nil
        defer {
            isLoading = false
            hasLoaded = true
        }
        do {
            let loaded = try await store.load()
            try AccountDefaultsSync.validate(loaded, source: "local")
            document = loaded
            savedDocument = loaded
            availability = await store.syncAvailability()
        } catch {
            errorMessage = Self.message(for: error)
        }
    }

    public func set(_ value: AccountDefaultValue, for field: AccountDefaultField) {
        document.set(value, for: field, at: clock?.now ?? Date())
        errorMessage = nil
    }

    public func clear(_ field: AccountDefaultField) {
        document.entries.removeValue(forKey: field.rawValue)
        errorMessage = nil
    }

    @discardableResult
    public func save() async -> Bool {
        guard !isBusy else { return false }
        isSaving = true
        errorMessage = nil
        defer { isSaving = false }
        do {
            try AccountDefaultsSync.validate(document, source: "local")
            let snapshot = document
            try await store.save(snapshot)
            savedDocument = snapshot
            return true
        } catch {
            errorMessage = Self.message(for: error)
            return false
        }
    }

    @discardableResult
    public func sync() async -> Bool {
        guard !isBusy else { return false }
        isSyncing = true
        errorMessage = nil
        defer { isSyncing = false }
        do {
            let currentAvailability = await store.syncAvailability()
            availability = currentAvailability
            let result = try await store.sync(local: document)
            try AccountDefaultsSync.validate(result.document, source: "merged")
            document = result.document
            savedDocument = result.document
            lastSyncResult = result
            if result.didSync {
                try await store.save(result.document)
            }
            return true
        } catch {
            errorMessage = Self.message(for: error)
            return false
        }
    }

    public func displayValue(for field: AccountDefaultField) -> String {
        guard let value = document.value(for: field) else { return "Unset" }
        switch value {
        case .string(let string):
            let trimmed = string.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.isEmpty ? "Unset" : trimmed
        case .bool(let flag):
            return flag ? "Enabled" : "Disabled"
        case .strings(let strings):
            return strings.isEmpty ? "Unset" : strings.joined(separator: ", ")
        case .stringMap(let map):
            guard !map.isEmpty else { return "Unset" }
            return map.keys.sorted()
                .map { "\($0)=\(map[$0] ?? "")" }
                .joined(separator: ", ")
        }
    }

    private static func message(for error: Error) -> String {
        if let localized = error as? LocalizedError,
           let description = localized.errorDescription
        {
            return description
        }
        return error.localizedDescription
    }
}
