import SwiftUI
import UniformTypeIdentifiers

/// Home's All PDFs: every PDF in the app's folder and the folders picked (PdfIndex), found by Home's
/// search (in memory), in the order chosen (remembered); a row opens it as a recent does. With no
/// folder picked, why (iOS shows an app only the folders one chooses) beside Add folder.
struct AllPDFsView: View {
    let pdfs: PdfIndex
    let window: WindowModel
    /// Home's search, trimmed.
    let query: String
    /// Add folder: Home's importer, in folder mode (one importer a view chain).
    let addFolder: () -> Void
    @State private var sorted: [PdfIndex.Item] = []
    @AppStorage("all-pdfs-sort") private var sort = Order.date
    @AppStorage("all-pdfs-ascending") private var ascending = false
    @Environment(\.scenePhase) private var phase
    @Environment(\.horizontalSizeClass) private var sizeClass

    enum Order: String, CaseIterable {
        case name, date, size, folder

        var title: String {
            switch self {
            case .name: Strings.sortName
            case .date: Strings.sortDate
            case .size: Strings.sortSize
            case .folder: Strings.sortFolder
            }
        }
    }

    private var shown: [PdfIndex.Item] {
        query.isEmpty ? sorted : sorted.filter { $0.name.localizedStandardContains(query) }
    }

    var body: some View {
        let shown = self.shown
        Group {
            // No folder and nothing listed: what Add folder does, centred.
            if pdfs.folders.isEmpty, query.isEmpty, shown.isEmpty {
                HomeEmpty {
                    Text(Strings.allPdfsAboutIos)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.bottom, 24)
                    Button(Strings.allPdfsAddFolder) { addFolder() }.buttonStyle(HomeButton(primary: false))
                }
            } else {
                list(shown)
            }
        }
        .onAppear {
            order()
            pdfs.refresh()
        }
        .onChange(of: phase) { _, p in if p == .active { pdfs.refresh() } }
        .onChange(of: pdfs.items) { order() }
        .onChange(of: pdfs.hidden) { order() }
        .onChange(of: sort) { order() }
        .onChange(of: ascending) { order() }
    }

    private func list(_ shown: [PdfIndex.Item]) -> some View {
        List {
            Section {
                if pdfs.folders.isEmpty, query.isEmpty {
                    VStack(alignment: .leading, spacing: 10) {
                        Text(Strings.allPdfsAboutIos)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                        Button(Strings.allPdfsAddFolder, systemImage: "folder.badge.plus") { addFolder() }
                            .buttonStyle(.bordered)
                    }
                    .padding(.vertical, 6)
                }
                if shown.isEmpty {
                    Text(query.isEmpty ? Strings.allPdfsNone : Strings.allPdfsNoMatch(query))
                        .foregroundStyle(.secondary)
                }
                ForEach(shown) { i in
                    Button { if let url = pdfs.url(of: i) { window.open(url: url) } } label: { PdfRow(item: i, folder: pdfs.folderName(i)) }
                }
            }
        }
        .listStyle(.plain)
        // Recents' column on the iPad, so the three tabs line up.
        .frame(maxWidth: sizeClass == .regular ? 680 : .infinity)
        .frame(maxWidth: .infinity)
    }

    /// The list in the order chosen, made again only when the list or the order changes (a search
    /// filters it as it is).
    private func order() {
        let folder = { (i: PdfIndex.Item) in pdfs.folderName(i) }
        let up: (PdfIndex.Item, PdfIndex.Item) -> Bool
        switch sort {
        case .name: up = { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        case .date: up = { $0.modified < $1.modified }
        case .size: up = { $0.size < $1.size }
        case .folder: up = { a, b in
            let c = folder(a).localizedStandardCompare(folder(b))
            return c == .orderedSame ? a.name.localizedStandardCompare(b.name) == .orderedAscending : c == .orderedAscending
        }
        }
        let asc = ascending
        sorted = pdfs.shown.sorted { asc ? up($0, $1) : up($1, $0) }
    }
}

/// Home's Scans: the PDFs in the app's Scans folder (scans made with no document open), newest first,
/// as All PDFs lists them (PdfIndex, read again as the tab appears or the app comes back), found by
/// Home's search. With none, what goes here (Scan a document in the bar). A swipe or the menu deletes
/// one, with Undo.
struct ScansView: View {
    let pdfs: PdfIndex
    let window: WindowModel
    /// Home's search, trimmed.
    let query: String
    /// Delete, with Undo in Home's pill.
    let delete: (PdfIndex.Item) -> Void
    @Environment(\.scenePhase) private var phase
    @Environment(\.horizontalSizeClass) private var sizeClass

    var body: some View {
        let scans = pdfs.shown.filter { $0.isScan }
        let shown = (query.isEmpty ? scans : scans.filter { $0.name.localizedStandardContains(query) }).sorted { $0.modified > $1.modified }
        Group {
            // With none, what goes here, centred (Scan a document is in the bar below); a search with
            // none says it found none, as the other tabs do.
            if scans.isEmpty, query.isEmpty {
                HomeEmpty {
                    Text(Strings.scansEmpty)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            } else {
                rows(shown)
            }
        }
        .onAppear { pdfs.refresh() }
        .onChange(of: phase) { _, p in if p == .active { pdfs.refresh() } }
    }

    private func rows(_ shown: [PdfIndex.Item]) -> some View {
        List {
            if shown.isEmpty {
                Text(Strings.allPdfsNoMatch(query)).foregroundStyle(.secondary)
            }
            ForEach(shown) { i in
                Button { if let url = pdfs.url(of: i) { window.open(url: url) } } label: { PdfRow(item: i, folder: pdfs.folderName(i)) }
                    .contextMenu {
                        Button(Strings.delete, systemImage: "trash", role: .destructive) { delete(i) }
                    }
                    // A swipe shows Delete; only a tap on it deletes (no full swipe).
                    .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                        Button(Strings.delete, role: .destructive) { delete(i) }
                    }
            }
        }
        .listStyle(.plain)
        // Recents' column on the iPad, as All PDFs.
        .frame(maxWidth: sizeClass == .regular ? 680 : .infinity)
        .frame(maxWidth: .infinity)
    }
}

/// A PDF in All PDFs, as a recent's row: an icon where the recent's page is (no page drawn), its name,
/// and its folder, date and size.
private struct PdfRow: View {
    let item: PdfIndex.Item
    let folder: String

    var body: some View {
        HStack(spacing: 12) {
            Rectangle().fill(Color(.layer01))
                .aspectRatio(1 / 1.414, contentMode: .fit)
                .overlay(Rectangle().strokeBorder(Color(uiColor: Palette.border), lineWidth: 0.5))
                .overlay { Image(systemName: "doc.text").font(.system(size: 13)).foregroundStyle(Color(uiColor: Palette.icon)) }
                .frame(width: Library.thumbWidth, height: 44)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(item.name)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .foregroundStyle(.primary)
                Text("\(folder) · \(item.modified.formatted(.dateTime.day().month().year().locale(Strings.locale))) · \(item.size.formatted(.byteCount(style: .file).locale(Strings.locale)))")
                    .monospacedDigit()
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
        }
        .frame(minHeight: 56)
        .accessibilityElement(children: .combine)
    }
}

/// All PDFs' sort and folders: in Home's top row, beside Settings (Home shows no navigation bar).
struct AllPDFsControls: View {
    let pdfs: PdfIndex
    let addFolder: () -> Void
    @State private var foldersShown = false
    @AppStorage("all-pdfs-sort") private var sort = AllPDFsView.Order.date
    @AppStorage("all-pdfs-ascending") private var ascending = false

    var body: some View {
        HStack(spacing: 8) {
            sortMenu
            Menu(Strings.allPdfsFoldersTitle, systemImage: "folder") {
                Button(Strings.allPdfsAddFolder, systemImage: "folder.badge.plus") { addFolder() }
                Button(Strings.allPdfsFolders, systemImage: "list.bullet") { foldersShown = true }
            }
        }
        .sheet(isPresented: $foldersShown) { FoldersSheet(pdfs: pdfs, add: addFolder) }
    }

    /// Sort: by name, date, size or folder, either way; said to VoiceOver as it stands.
    private var sortMenu: some View {
        Menu {
            Picker(Strings.allPdfsSort, selection: $sort) {
                ForEach(AllPDFsView.Order.allCases, id: \.self) { Text($0.title).tag($0) }
            }
            Picker(Strings.allPdfsSort, selection: $ascending) {
                Text(Strings.sortAscending).tag(true)
                Text(Strings.sortDescending).tag(false)
            }
        } label: {
            Label(Strings.allPdfsSort, systemImage: "arrow.up.arrow.down")
        }
        .accessibilityValue("\(sort.title), \(ascending ? Strings.sortAscending : Strings.sortDescending)")
    }
}

/// The folders whose PDFs are listed: the app's own, and each one picked with Remove (its files stay);
/// Add folder.
private struct FoldersSheet: View {
    let pdfs: PdfIndex
    let add: () -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                Section {
                    Label(About.name, systemImage: "folder")
                    ForEach(pdfs.folders) { f in
                        HStack {
                            Label(f.name, systemImage: "folder")
                            Spacer()
                            Button(Strings.remove, role: .destructive) { pdfs.remove(f) }
                                .buttonStyle(.borderless)
                        }
                    }
                } footer: {
                    Text(Strings.allPdfsFoldersAbout)
                }
            }
            .navigationTitle(Strings.allPdfsFoldersTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(Strings.done) { dismiss() } }
                ToolbarItem(placement: .primaryAction) {
                    Button(Strings.allPdfsAddFolder, systemImage: "folder.badge.plus") {
                        dismiss()
                        add()
                    }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }
}
