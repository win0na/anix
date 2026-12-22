import AnixShell
import CoreTransferable
import SwiftUI
import UIKit

/// The unified native Files-style browser opened from the dock and hub.
///
/// The layout follows iOS and iPadOS Files: a sidebar of locations, a
/// breadcrumb path with back and up controls, grid and list layouts, search,
/// sorting, multi-selection actions, and drag and drop friendly rows.
struct FilesBrowserView: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @State private var model: FilesBrowserModel
    @State private var preferredCompactColumn: NavigationSplitViewColumn = .detail
    @State private var renamePath = ""
    @State private var renameText = ""
    @State private var isRenamePresented = false
    @State private var pendingDeletePaths: [String] = []
    @State private var isDeleteConfirmationPresented = false
    @State private var transferAction: FileTransferAction?
    @State private var transferPaths: [String] = []
    @State private var sharePayload: FileSharePayload?
    @State private var shareCleanupPayload: FileSharePayload?

    init(service: any FileBrowserServicing) {
        _model = State(initialValue: FilesBrowserModel(service: service))
    }

    init(model: FilesBrowserModel) {
        _model = State(initialValue: model)
    }

    var body: some View {
        NavigationSplitView(preferredCompactColumn: $preferredCompactColumn) {
            sidebar
        } detail: {
            detail
        }
        .navigationSplitViewStyle(.balanced)
        .searchable(
            text: searchBinding,
            placement: .navigationBarDrawer(displayMode: .automatic),
            prompt: "Search \(model.activeLocation.title)"
        )
        .task {
            await model.start()
        }
        .task(id: model.searchQuery) {
            await model.performSearch()
        }
        .confirmationDialog(
            deleteTitle,
            isPresented: $isDeleteConfirmationPresented,
            titleVisibility: .visible
        ) {
            Button("Delete", role: .destructive) {
                let paths = pendingDeletePaths
                Task { _ = await model.delete(paths) }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Deleted items cannot be recovered.")
        }
        .sheet(item: $transferAction) { action in
            FilesDestinationPicker(
                model: model,
                title: action.title,
                confirmTitle: action.confirmTitle
            ) { destination in
                let paths = transferPaths
                Task {
                    switch action {
                    case .move:
                        _ = await model.move(paths, to: destination)
                    case .copy:
                        _ = await model.copy(paths, to: destination)
                    }
                }
            }
        }
        .alert("Share Failed", isPresented: shareErrorPresented) {
            Button("OK") {
                model.dismissShareError()
            }
        } message: {
            Text(model.shareErrorMessage ?? "The items could not be prepared for sharing.")
        }
    }

    private var shareErrorPresented: Binding<Bool> {
        Binding(
            get: { model.shareErrorMessage != nil },
            set: { isPresented in
                if !isPresented {
                    model.dismissShareError()
                }
            }
        )
    }

    // MARK: Bindings

    private var searchBinding: Binding<String> {
        Binding(
            get: { model.searchQuery },
            set: { model.searchQuery = $0 }
        )
    }

    private var sortFieldBinding: Binding<FileSortField> {
        Binding(
            get: { model.sortField },
            set: { model.sortField = $0 }
        )
    }

    // MARK: Sidebar

    private var sidebar: some View {
        List {
            Section("Locations") {
                ForEach(model.locations) { location in
                    Button {
                        preferredCompactColumn = .detail
                        Task { await model.openLocation(location) }
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: location.systemImage)
                                .foregroundStyle(
                                    location == model.activeLocation
                                        ? Color.accentColor
                                        : Color.secondary
                                )
                                .frame(width: 22)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(location.title)
                                    .foregroundStyle(.primary)
                                    .lineLimit(1)
                                Text(location.subtitle)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                            Spacer(minLength: 4)
                            if location == model.activeLocation {
                                Image(systemName: "checkmark.circle.fill")
                                    .foregroundStyle(.tint)
                            }
                        }
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .listStyle(.sidebar)
        .navigationTitle("Files")
    }

    // MARK: Detail

    private var detail: some View {
        VStack(spacing: 0) {
            breadcrumbBar
            Divider()
            if model.loadState == .loaded, let message = model.errorMessage {
                errorBanner(message)
            }
            detailBody
        }
        .navigationTitle(detailTitle)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            toolbarContent
        }
        .alert("Rename", isPresented: $isRenamePresented) {
            TextField("Name", text: $renameText)
            Button("Rename") {
                let path = renamePath
                let name = renameText
                Task { _ = await model.rename(path, to: name) }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Enter a new name for the item.")
        }
        .safeAreaInset(edge: .bottom) {
            if model.loadState == .loaded && model.hasSelection {
                selectionBar
            }
        }
        .sheet(item: $sharePayload, onDismiss: finishShareDismissal) { payload in
            FileShareSheet(urls: payload.urls) {
                dismissShare(payload)
            }
        }
    }

    private var detailTitle: String {
        if model.currentPath.isEmpty || model.currentPath == model.rootPath {
            return model.activeLocation.title
        }
        return FileBrowserPath.name(of: model.currentPath)
    }

    private var breadcrumbBar: some View {
        HStack(spacing: 6) {
            Button {
                Task { await model.goBack() }
            } label: {
                Image(systemName: "chevron.left")
                    .frame(width: 28, height: 28)
            }
            .buttonStyle(.plain)
            .disabled(!model.canGoBack)
            .accessibilityLabel("Back")

            Button {
                Task { await model.goUp() }
            } label: {
                Image(systemName: "arrow.up")
                    .frame(width: 28, height: 28)
            }
            .buttonStyle(.plain)
            .disabled(!model.canGoUp)
            .accessibilityLabel("Parent folder")

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 4) {
                    let crumbs = model.breadcrumbs
                    if crumbs.isEmpty {
                        Text(model.activeLocation.title)
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(Array(crumbs.enumerated()), id: \.element.id) { index, crumb in
                            if index > 0 {
                                Image(systemName: "chevron.right")
                                    .font(.caption2)
                                    .foregroundStyle(.tertiary)
                            }
                            Button(crumb.title) {
                                Task { await model.openDirectory(crumb.path) }
                            }
                            .buttonStyle(.plain)
                            .font(
                                index == crumbs.count - 1
                                    ? Font.subheadline.weight(.semibold)
                                    : Font.subheadline
                            )
                            .foregroundStyle(
                                index == crumbs.count - 1
                                    ? Color.primary
                                    : Color.secondary
                            )
                            .lineLimit(1)
                        }
                    }
                }
                .padding(.vertical, 4)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 4)
        .background(.bar)
    }

    @ToolbarContentBuilder
    private var toolbarContent: some ToolbarContent {
        ToolbarItem(placement: .topBarLeading) {
            if horizontalSizeClass == .compact {
                Button("Locations", systemImage: "sidebar.left") {
                    preferredCompactColumn = .sidebar
                }
                .accessibilityLabel("Locations")
            }
            if model.loadState == .loaded {
                Button(model.isSelecting ? "Done" : "Select") {
                    if model.isSelecting {
                        model.endSelecting()
                    } else {
                        model.beginSelecting()
                    }
                }
            }
        }

        ToolbarItemGroup(placement: .topBarTrailing) {
            Button {
                model.displayMode = model.displayMode == .grid ? .list : .grid
            } label: {
                Image(systemName: model.displayMode == .grid ? "list.bullet" : "square.grid.2x2")
            }
            .accessibilityLabel(model.displayMode == .grid ? "Show as list" : "Show as grid")

            Menu {
                Picker("Sort By", selection: sortFieldBinding) {
                    ForEach(FileSortField.allCases) { field in
                        Text(field.title).tag(field)
                    }
                }
                Button(
                    model.sortAscending ? "Ascending" : "Descending",
                    systemImage: model.sortAscending ? "arrow.up" : "arrow.down"
                ) {
                    model.sortAscending.toggle()
                }
            } label: {
                Image(systemName: "arrow.up.arrow.down")
            }
            .accessibilityLabel("Sort")

            Button {
                beginShare(paths: shareTargetPaths)
            } label: {
                if model.isPreparingShare {
                    ProgressView()
                } else {
                    Image(systemName: "square.and.arrow.up")
                }
            }
            .disabled(model.isPreparingShare || shareTargetPaths.isEmpty)
            .accessibilityIdentifier("files-share")
            .accessibilityLabel("Share or export")
        }

        ToolbarItem(placement: .confirmationAction) {
            Button("Done") { dismiss() }
        }
    }

    @ViewBuilder
    private var detailBody: some View {
        switch model.loadState {
        case .idle, .loading:
            ProgressView("Loading files…")
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        case .failed(let message):
            ContentUnavailableView {
                Label("Can’t Open Folder", systemImage: "exclamationmark.triangle")
            } description: {
                Text(message)
            } actions: {
                Button("Retry") {
                    Task { await model.reload() }
                }
                if model.canGoBack {
                    Button("Back") {
                        Task { await model.goBack() }
                    }
                }
            }
        case .loaded:
            loadedContent
        }
    }

    @ViewBuilder
    private var loadedContent: some View {
        if model.isSearching && model.displayedEntries.isEmpty {
            ProgressView("Searching…")
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if model.displayedEntries.isEmpty {
            if model.isSearchActive {
                ContentUnavailableView(
                    "No Results",
                    systemImage: "magnifyingglass",
                    description: Text("No files match “\(trimmedQuery)”.")
                )
            } else {
                ContentUnavailableView(
                    "Empty Folder",
                    systemImage: "folder",
                    description: Text("This folder has no files.")
                )
            }
        } else {
            switch model.displayMode {
            case .grid:
                gridContent
            case .list:
                listContent
            }
        }
    }

    private var trimmedQuery: String {
        model.searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var gridContent: some View {
        ScrollView {
            LazyVGrid(
                columns: [GridItem(.adaptive(minimum: 112), spacing: 12)],
                spacing: 12
            ) {
                ForEach(model.displayedEntries) { entry in
                    FileGridCell(
                        entry: entry,
                        isSelected: model.isSelected(entry),
                        showsSelection: model.isSelecting || model.isSelected(entry),
                        model: model,
                        onTap: { handleTap(entry) },
                        onRename: { beginRename(entry) },
                        onMove: { beginTransfer(.move, paths: [entry.path]) },
                        onCopy: { beginTransfer(.copy, paths: [entry.path]) },
                        onDelete: { requestDelete(paths: [entry.path]) }
                    )
                }
            }
            .padding(12)
        }
    }

    private var listContent: some View {
        List {
            ForEach(model.displayedEntries) { entry in
                FileListRow(
                    entry: entry,
                    isSelected: model.isSelected(entry),
                    showsSelection: model.isSelecting || model.isSelected(entry),
                    model: model,
                    onTap: { handleTap(entry) },
                    onRename: { beginRename(entry) },
                    onMove: { beginTransfer(.move, paths: [entry.path]) },
                    onCopy: { beginTransfer(.copy, paths: [entry.path]) },
                    onDelete: { requestDelete(paths: [entry.path]) }
                )
            }
        }
        .listStyle(.plain)
    }

    private var selectionBar: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(selectionSummary)
                .font(.subheadline.weight(.medium))
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    if model.selectedEntries.count == 1 {
                        Button("Rename", systemImage: "pencil") {
                            if let entry = model.selectedEntries.first {
                                beginRename(entry)
                            }
                        }
                    }
                    Button("Move", systemImage: "folder") {
                        beginTransfer(.move, paths: model.selectedEntries.map(\.path))
                    }
                    Button("Copy", systemImage: "doc.on.doc") {
                        beginTransfer(.copy, paths: model.selectedEntries.map(\.path))
                    }
                    Button("Share", systemImage: "square.and.arrow.up") {
                        beginShare(paths: model.selectedEntries.map(\.path))
                    }
                    .disabled(model.isPreparingShare || model.selectedEntries.isEmpty)
                    .accessibilityIdentifier("files-share-selection")
                    Button("Delete", systemImage: "trash", role: .destructive) {
                        requestDelete(paths: model.selectedEntries.map(\.path))
                    }
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(.regularMaterial)
    }

    private var selectionSummary: String {
        let count = model.selectedEntries.count
        return count == 1 ? "1 item selected" : "\(count.formatted()) items selected"
    }

    private var deleteTitle: String {
        pendingDeletePaths.count == 1
            ? "Delete Item?"
            : "Delete \(pendingDeletePaths.count.formatted()) Items?"
    }

    private func errorBanner(_ message: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(.orange)
            Text(message)
                .font(.caption)
                .foregroundStyle(.primary)
                .lineLimit(3)
            Spacer(minLength: 8)
            Button("Dismiss") {
                model.dismissError()
            }
            .font(.caption)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(.orange.opacity(0.12))
    }

    // MARK: Actions

    private func handleTap(_ entry: FileEntry) {
        if model.isSelecting {
            model.toggleSelection(entry)
        } else if entry.isDirectory {
            Task { await model.open(entry) }
        } else {
            model.beginSelecting()
            model.toggleSelection(entry)
        }
    }

    private func beginRename(_ entry: FileEntry) {
        renamePath = entry.path
        renameText = entry.name
        isRenamePresented = true
    }

    private func beginTransfer(_ action: FileTransferAction, paths: [String]) {
        let items = paths.isEmpty ? model.selectedEntries.map(\.path) : paths
        guard !items.isEmpty else { return }
        transferPaths = items
        transferAction = action
    }

    private func requestDelete(paths: [String]) {
        let items = paths.isEmpty ? model.selectedEntries.map(\.path) : paths
        guard !items.isEmpty else { return }
        pendingDeletePaths = items
        isDeleteConfirmationPresented = true
    }

    private var shareTargetPaths: [String] {
        let selected = model.selectedEntries.map(\.path)
        if !selected.isEmpty {
            return selected
        }
        return model.displayedEntries.map(\.path)
    }

    private func beginShare(paths: [String]) {
        guard !paths.isEmpty, !model.isPreparingShare else { return }
        Task {
            let payload = await model.prepareShare(paths: paths)
            guard let payload else { return }
            if let stale = shareCleanupPayload {
                shareCleanupPayload = nil
                stale.cleanup()
            }
            shareCleanupPayload = payload
            sharePayload = payload
        }
    }

    private func dismissShare(_ payload: FileSharePayload) {
        cleanUpShare(payload)
        if sharePayload?.id == payload.id {
            sharePayload = nil
        }
    }

    private func finishShareDismissal() {
        if let payload = shareCleanupPayload {
            cleanUpShare(payload)
        }
        sharePayload = nil
    }

    private func cleanUpShare(_ payload: FileSharePayload) {
        guard shareCleanupPayload?.id == payload.id else { return }
        shareCleanupPayload = nil
        payload.cleanup()
    }
}

// MARK: - Destination picker

private enum FileTransferAction: String, Identifiable, Sendable {
    case move
    case copy

    var id: String { rawValue }

    var title: String {
        switch self {
        case .move: "Move To"
        case .copy: "Copy To"
        }
    }

    var confirmTitle: String {
        switch self {
        case .move: "Move Here"
        case .copy: "Copy Here"
        }
    }
}

private struct FilesDestinationPicker: View {
    let model: FilesBrowserModel
    let title: String
    let confirmTitle: String
    let onConfirm: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var path: String
    @State private var directories: [FileEntry] = []
    @State private var isLoading = false
    @State private var errorMessage: String?

    init(
        model: FilesBrowserModel,
        title: String,
        confirmTitle: String,
        onConfirm: @escaping (String) -> Void
    ) {
        self.model = model
        self.title = title
        self.confirmTitle = confirmTitle
        self.onConfirm = onConfirm
        _path = State(initialValue: model.currentPath)
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Button {
                        if let parent = parentPath {
                            Task { await load(parent) }
                        }
                    } label: {
                        Image(systemName: "arrow.up")
                    }
                    .buttonStyle(.plain)
                    .disabled(parentPath == nil)
                    .accessibilityLabel("Parent folder")

                    Image(systemName: "folder")
                        .foregroundStyle(.secondary)
                    Text(path)
                        .font(.subheadline)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer(minLength: 4)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
                .background(.bar)
                Divider()

                if let errorMessage {
                    Text(errorMessage)
                        .font(.caption)
                        .foregroundStyle(.red)
                        .padding(8)
                }

                if isLoading {
                    ProgressView()
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else if directories.isEmpty {
                    ContentUnavailableView(
                        "No Subfolders",
                        systemImage: "folder",
                        description: Text("Use this folder as the destination.")
                    )
                } else {
                    List(directories) { directory in
                        Button {
                            Task { await load(directory.path) }
                        } label: {
                            Label(directory.name, systemImage: "folder.fill")
                                .foregroundStyle(.primary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                        }
                        .buttonStyle(.plain)
                    }
                    .listStyle(.plain)
                }
            }
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(confirmTitle) {
                        onConfirm(path)
                        dismiss()
                    }
                }
            }
            .task {
                await load(path)
            }
        }
        .presentationDetents([.medium, .large])
    }

    private var parentPath: String? {
        guard !model.rootPath.isEmpty,
              let parent = FileBrowserPath.parent(of: path)
        else {
            return nil
        }
        let prefix = model.rootPath.hasSuffix("/") ? model.rootPath : model.rootPath + "/"
        guard parent == model.rootPath || parent.hasPrefix(prefix) else { return nil }
        return parent
    }

    private func load(_ newPath: String) async {
        isLoading = true
        errorMessage = nil
        do {
            directories = try await model.directories(in: newPath)
            path = newPath
        } catch {
            errorMessage = error.localizedDescription
        }
        isLoading = false
    }
}

// MARK: - Rows

private struct FileListRow: View {
    let entry: FileEntry
    let isSelected: Bool
    let showsSelection: Bool
    let model: FilesBrowserModel
    let onTap: () -> Void
    let onRename: () -> Void
    let onMove: () -> Void
    let onCopy: () -> Void
    let onDelete: () -> Void

    var body: some View {
        Button(action: onTap) {
            HStack(spacing: 10) {
                Image(systemName: entry.kind.systemImage)
                    .font(.title3)
                    .foregroundStyle(entry.isDirectory ? Color.accentColor : Color.secondary)
                    .frame(width: 30)
                VStack(alignment: .leading, spacing: 2) {
                    Text(entry.name)
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Text(subtitle)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                Spacer(minLength: 8)
                Text(entry.modifiedAt.formatted(date: .abbreviated, time: .shortened))
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                if showsSelection {
                    Image(systemName: isSelected ? "checkmark.circle.fill" : "circle")
                        .foregroundStyle(isSelected ? Color.accentColor : Color.secondary)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("file-entry-\(entry.path)")
        .listRowBackground(isSelected ? Color.accentColor.opacity(0.12) : Color.clear)
        .draggable(entry.path)
        .dropDestination(for: String.self) { items, _ in
            handleDrop(items)
        }
        .contextMenu {
            Button("Rename", systemImage: "pencil") { onRename() }
            Button("Move To…", systemImage: "folder") { onMove() }
            Button("Copy To…", systemImage: "doc.on.doc") { onCopy() }
            Divider()
            Button("Delete", systemImage: "trash", role: .destructive) { onDelete() }
        }
    }

    private var subtitle: String {
        if entry.isDirectory {
            return entry.kind.displayName
        }
        let size = ByteCountFormatter.string(fromByteCount: entry.sizeBytes, countStyle: .file)
        return "\(entry.kind.displayName) · \(size)"
    }

    private func handleDrop(_ items: [String]) -> Bool {
        guard entry.isDirectory, !items.isEmpty else { return false }
        Task { @MainActor in
            _ = await model.move(items, to: entry.path)
        }
        return true
    }
}

private struct FileGridCell: View {
    let entry: FileEntry
    let isSelected: Bool
    let showsSelection: Bool
    let model: FilesBrowserModel
    let onTap: () -> Void
    let onRename: () -> Void
    let onMove: () -> Void
    let onCopy: () -> Void
    let onDelete: () -> Void

    var body: some View {
        Button(action: onTap) {
            VStack(spacing: 8) {
                ZStack(alignment: .topTrailing) {
                    Image(systemName: entry.kind.systemImage)
                        .font(.system(size: 34))
                        .foregroundStyle(entry.isDirectory ? Color.accentColor : Color.secondary)
                        .frame(width: 64, height: 56)
                        .frame(maxWidth: .infinity)
                    if showsSelection {
                        Image(systemName: isSelected ? "checkmark.circle.fill" : "circle")
                            .font(.title3)
                            .foregroundStyle(isSelected ? Color.accentColor : Color.secondary)
                            .background(.thinMaterial, in: Circle())
                    }
                }
                Text(entry.name)
                    .font(.caption)
                    .foregroundStyle(.primary)
                    .lineLimit(2)
                    .multilineTextAlignment(.center)
                    .truncationMode(.middle)
                Text(detailText)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            .padding(10)
            .frame(maxWidth: .infinity)
            .background(
                RoundedRectangle(cornerRadius: 14)
                    .fill(
                        isSelected
                            ? Color.accentColor.opacity(0.16)
                            : Color(uiColor: .tertiarySystemFill)
                    )
            )
            .overlay(
                RoundedRectangle(cornerRadius: 14)
                    .stroke(isSelected ? Color.accentColor : Color.clear, lineWidth: 2)
            )
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("file-entry-\(entry.path)")
        .draggable(entry.path)
        .dropDestination(for: String.self) { items, _ in
            handleDrop(items)
        }
        .contextMenu {
            Button("Rename", systemImage: "pencil") { onRename() }
            Button("Move To…", systemImage: "folder") { onMove() }
            Button("Copy To…", systemImage: "doc.on.doc") { onCopy() }
            Divider()
            Button("Delete", systemImage: "trash", role: .destructive) { onDelete() }
        }
    }

    private var detailText: String {
        if entry.isDirectory {
            return entry.kind.displayName
        }
        return ByteCountFormatter.string(fromByteCount: entry.sizeBytes, countStyle: .file)
    }

    private func handleDrop(_ items: [String]) -> Bool {
        guard entry.isDirectory, !items.isEmpty else { return false }
        Task { @MainActor in
            _ = await model.move(items, to: entry.path)
        }
        return true
    }
}

#if DEBUG
#Preview {
    let fixtures = FixtureContainer(arguments: ["-anixFixture", "-anixSkipBootstrap"])
    FilesBrowserView(service: fixtures.fileBrowser)
}
#endif
