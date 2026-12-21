import AnixShell
import SwiftUI

/// Explicit host clipboard controls and bounded history. Text moves between
/// the system pasteboard and the guest only when the user taps a button.
struct ClipboardView: View {
    @State private var model: ClipboardModel
    @Environment(\.dismiss) private var dismiss

    init(service: any ClipboardServicing) {
        _model = State(initialValue: ClipboardModel(service: service))
    }

    var body: some View {
        Form {
            sharedSection
            historySection
        }
        .navigationTitle("Clipboard")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") { dismiss() }
            }
        }
        .onAppear {
            model.refresh()
        }
    }

    private var draftBinding: Binding<String> {
        Binding(
            get: { model.draftText },
            set: { model.draftText = $0 }
        )
    }

    private var sharedSection: some View {
        Section("Shared Clipboard") {
            Text(
                model.clipboardText.map { "Shared clipboard: \($0)" }
                    ?? "Shared clipboard is empty"
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            .lineLimit(3)
            .accessibilityIdentifier("clipboard-current")

            TextEditor(text: draftBinding)
                .frame(minHeight: 110)
                .accessibilityIdentifier("clipboard-draft")

            HStack(spacing: 12) {
                Button("Copy Draft", systemImage: "doc.on.doc") {
                    _ = model.copyDraft()
                }
                .accessibilityIdentifier("copy-draft")

                Button("Paste Latest", systemImage: "doc.on.clipboard") {
                    _ = model.pasteLatest()
                }
                .accessibilityIdentifier("paste-latest")
            }
            .buttonStyle(.bordered)

            Button("Clear Shared Clipboard", systemImage: "xmark.circle") {
                model.clearClipboard()
            }
            .accessibilityIdentifier("clear-clipboard")

            if let error = model.errorMessage {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .lineLimit(4)
                    .accessibilityIdentifier("clipboard-error")
            }
        }
    }

    private var historySection: some View {
        Section("Clipboard History") {
            if model.entries.isEmpty {
                Text("No clipboard history yet.")
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("clipboard-empty")
            } else {
                ForEach(Array(model.entries.enumerated()), id: \.element.id) { index, entry in
                    VStack(alignment: .leading, spacing: 6) {
                        Text(entry.text)
                            .lineLimit(3)
                            .accessibilityIdentifier("clipboard-entry-\(index)")

                        HStack(spacing: 8) {
                            Text("\(entry.source.displayName) clipboard")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .accessibilityIdentifier("clipboard-source-\(index)")
                            Spacer(minLength: 4)
                            Button("Copy", systemImage: "doc.on.doc") {
                                _ = model.copyEntry(entry)
                            }
                            .accessibilityIdentifier("clipboard-copy-\(index)")
                            Button("Remove", systemImage: "trash", role: .destructive) {
                                model.removeEntry(id: entry.id)
                            }
                            .accessibilityIdentifier("clipboard-remove-\(index)")
                        }
                        .buttonStyle(.bordered)
                    }
                    .padding(.vertical, 2)
                }

                Button("Clear History", systemImage: "trash", role: .destructive) {
                    model.clearHistory()
                }
                .accessibilityIdentifier("clipboard-clear-history")
            }
        }
    }
}
