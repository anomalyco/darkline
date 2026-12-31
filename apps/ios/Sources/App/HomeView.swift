import SwiftUI
import UniformTypeIdentifiers

/// Home (docs: first start, Home and Settings, direction A): the first time, three ways in (Open a
/// PDF, Scan a document, Try a sample); then the scans left unfinished, the documents opened before
/// (their first page, where they were left, a lock on a protected one), and Open and Scan in the
/// bottom bar (in the top bar on iPad, the list a readable column). Settings in the top bar. Under the
/// title a search field, then the tabs: Recents, Scans (the Scans folder) and All PDFs (every PDF in
/// the app's folder and the folders picked); what's typed filters every tab by name.
struct HomeView: View {
    let library: Library
    let pdfs: PdfIndex
    @Bindable var window: WindowModel
    @State private var importing = false
    /// The importer picks a folder for All PDFs (Add folder), not a PDF to open.
    @State private var pickingFolder = false
    @State private var settings = false
    /// Home's tabs: Recents (0), All PDFs (1) or Scans (2), shown in the order Recents, Scans, All PDFs.
    @SceneStorage("home-tab") private var tab = 0
    /// Home's search: filters every tab by name as it's typed, in memory.
    @State private var query = ""
    @FocusState private var searching: Bool
    /// What the pill can take back while it shows: a removal from the recents, or a scan deleted.
    @State private var pending: Pending?
    /// Rename…: the sheet's recent; the name chosen (renamed once the sheet's gone); one it couldn't take.
    @State private var renaming: Renaming?
    @State private var renamed: Renaming?
    @State private var renameFailed: Renaming?
    /// Share: the recent's file (its access held till the sheet goes); a copy by a new name to put somewhere.
    @State private var sharing: Shared?
    @State private var copyToPlace: URL?
    @Environment(\.openWindow) private var openWindow
    @Environment(\.horizontalSizeClass) private var sizeClass

    private var empty: Bool { library.entries.isEmpty && window.drafts.isEmpty }
    private var needle: String { query.trimmingCharacters(in: .whitespaces) }

    /// The recents whose names match the search (all of them with none typed).
    private var recents: [Library.Entry] { needle.isEmpty ? library.entries : library.entries.filter { $0.name.localizedStandardContains(needle) } }

    /// How many the tab shown lists for the search.
    private var matches: Int {
        switch tab {
        case 1: pdfs.shown.count { $0.name.localizedStandardContains(needle) }
        case 2: pdfs.shown.count { $0.isScan && $0.name.localizedStandardContains(needle) }
        default: recents.count
        }
    }

    var body: some View {
        Group {
            if tab == 1 {
                AllPDFsView(pdfs: pdfs, window: window, query: needle) {
                    pickingFolder = true
                    importing = true
                }
            } else if tab == 2 {
                ScansView(pdfs: pdfs, window: window, query: needle, delete: delete)
            } else if empty, needle.isEmpty {
                // The maker's wordmark gives way to the pill and the keyboard.
                FirstRun(open: { pickingFolder = false; importing = true }, scan: { window.scan(ScanTarget()) }, sample: { window.openSample() }, signed: pending == nil && window.opening == nil && !searching)
            } else {
                list
            }
        }
        .overlay(alignment: .bottom) {
            VStack(spacing: 8) {
                if let p = pending {
                    UndoPill(text: p.text) { undo(p) } gone: {
                        // Leaving may fade (DESIGN.md).
                        if pending?.id == p.id { withAnimation(.easeOut(duration: 0.2)) { settle() } }
                    }
                    .id(p.id)
                    .transition(.asymmetric(insertion: .identity, removal: .opacity))
                }
                if let name = window.opening {
                    Label(Strings.opening(name), systemImage: "doc")
                        .font(.subheadline)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .padding(.horizontal, 16)
                        .frame(minHeight: 44)
                        .surface(in: .capsule)
                }
            }
            .padding(.bottom, 16)
        }
        // The phone's Open and Scan float over the lists' foot: the rows fade under them, not cut.
        .scrollEdgeEffectStyle(.soft, for: .bottom)
        // At the top, where the title was: the screen shows none (`header`).
        .safeAreaInset(edge: .top, spacing: 0) { header }
        // VoiceOver hears how many match once typing stops, not at every key.
        .task(id: needle) {
            guard !needle.isEmpty else { return }
            try? await Task.sleep(for: .seconds(1))
            if !Task.isCancelled { AccessibilityNotification.Announcement(Strings.searchResults(matches)).post() }
        }
        // The app's name names the window (the app switcher) unshown: no navigation bar, its buttons
        // in the search's row.
        .navigationTitle(About.name)
        .toolbar(.hidden, for: .navigationBar)
        .onAppear {
            window.loadDrafts()
            library.readThumbnails()
        }
        .toolbar { toolbar }
        .sheet(isPresented: $settings) { SettingsView().presentationSizing(.page) }
        .fileImporter(isPresented: $importing, allowedContentTypes: pickingFolder ? [.folder] : FileName.openDocumentTypes) { result in
            if case let .success(url) = result { if pickingFolder { pdfs.add(url) } else { window.open(url: url) } }
            pickingFolder = false
        }
    }

    /// The search field with Settings (and All PDFs' sort and folders, the iPad's Scan and Open) beside
    /// it, then the tabs, on the list's background; ⌘F comes back to the field. VoiceOver hears the app's
    /// name first, as the screen's heading, though it isn't shown.
    private var header: some View {
        VStack(spacing: 10) {
            HStack(spacing: 8) {
                HomeSearch(query: $query, focused: $searching)
                HStack(spacing: 8) {
                    Button(Strings.settings, systemImage: "gearshape") { settings = true }
                    if tab == 1 { AllPDFsControls(pdfs: pdfs) { pickingFolder = true; importing = true } }
                    if sizeClass == .regular, !empty || tab != 0 {
                        Button(Strings.scanDocument, systemImage: "doc.viewfinder") { window.scan(ScanTarget()) }
                    }
                }
                .labelStyle(.iconOnly)
                .buttonStyle(.glass)
                .buttonBorderShape(.circle)
                .menuStyle(.button)
                .controlSize(.large)
                // One height across the row: Open as large as the circles beside it.
                if sizeClass == .regular, !empty || tab != 0 { openButton.controlSize(.large) }
            }
            // The tabs fit the width; where even title-wide segments can't (German at the largest text
            // sizes on an iPhone SE), they scroll.
            ViewThatFits(in: .horizontal) {
                tabs
                ScrollView(.horizontal) { tabs.fixedSize() }.scrollIndicators(.hidden)
            }
        }
        .padding(.horizontal, 16)
        .padding(.top, 4)
        .padding(.bottom, 8)
        .frame(maxWidth: sizeClass == .regular ? 680 : .infinity)
        .frame(maxWidth: .infinity)
        // Its own height only: a colour reaching into the safe area would cover the large title.
        .background(Color(.systemBackground), ignoresSafeAreaEdges: [])
        .background { Button(Strings.allPdfsSearch) { searching = true }.keyboardShortcut("f").hidden().accessibilityHidden(true) }
        .background(alignment: .topLeading) {
            Color.clear.frame(width: 1, height: 1).accessibilityElement().accessibilityLabel(About.name).accessibilityAddTraits(.isHeader)
        }
    }

    private var tabs: some View {
        HomeTabs(titles: [Strings.tabRecents, Strings.scans, Strings.tabAllPdfs], selected: Binding(get: { [0, 2, 1][min(max(tab, 0), 2)] }, set: { tab = [0, 2, 1][$0] }))
    }

    private var list: some View {
        List {
            // Unfinished scans have no name to find: they wait for the search to be cleared.
            if !window.drafts.isEmpty, needle.isEmpty {
                Section {
                    ForEach(window.drafts) { DraftRow(draft: $0, window: window) }
                }
            }
            if !needle.isEmpty, recents.isEmpty {
                Text(Strings.allPdfsNoMatch(needle)).foregroundStyle(.secondary)
            }
            if !recents.isEmpty {
                Section {
                    ForEach(recents) { e in
                        Button { window.open(entry: e.id) } label: { RecentRow(entry: e, thumb: library.thumbs[e.id]) }
                            .contextMenu {
                                if UIApplication.shared.supportsMultipleScenes {
                                    // A document in an iPad tab lives there: its window comes forward instead.
                                    Button(Strings.openInNewWindow, systemImage: "macwindow.badge.plus") {
                                        if let held = WindowTabs.holding(e.id) { held.tabs.reveal(held.id) } else { openWindow(value: DocumentRef(entry: e.id)) }
                                    }
                                    Divider()
                                }
                                Button(Strings.rename, systemImage: "pencil") { rename(e) }
                                Button(Strings.share, systemImage: "square.and.arrow.up") { share(e) }
                                Button(Strings.showInFiles, systemImage: "folder") { if let url = window.locate(e.id) { ReaderSession.reveal(url) } }
                                Divider()
                                Button(Strings.removeRecent, systemImage: "minus.circle", role: .destructive) { remove([e.id]) }
                            }
                            // A swipe shows Remove; only a tap on it removes (no full swipe).
                            .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                                Button(Strings.remove, role: .destructive) { remove([e.id]) }
                            }
                    }
                } header: {
                    Text(Strings.recent)
                }
            }
        }
        .listStyle(.plain)
        .frame(maxWidth: sizeClass == .regular ? 680 : .infinity)
        .frame(maxWidth: .infinity)
        .sheet(item: $renaming, onDismiss: renameChosen) { r in
            NameSheet(title: Strings.renameTitle, action: Strings.renameTitle, ext: r.url.pathExtension, name: r.name, taken: { FileName.taken(r.url, $0) }) { name, _ in
                var chosen = r
                chosen.to = name
                renamed = chosen
            }
        }
        .alert(Strings.cantRename, isPresented: Binding(get: { renameFailed != nil }, set: { if !$0 { renameFailed = nil } }), presenting: renameFailed) { r in
            Button(Strings.saveCopy) { copy(r) }
            Button(Strings.cancel, role: .cancel) {}
        } message: { _ in
            Text(Strings.cantRenameAbout)
        }
        .fileMover(isPresented: Binding(get: { copyToPlace != nil }, set: { if !$0 { copyToPlace = nil } }), file: copyToPlace) { result in
            if case let .success(placed) = result { window.open(url: placed, page: 0) }
        }
        .sheet(item: $sharing, onDismiss: { sharing = nil }) { s in
            ShareFile(url: s.url) { sharing = nil }
                .presentationDetents([.medium, .large])
                .ignoresSafeArea()
                .onDisappear { if s.scoped { s.url.stopAccessingSecurityScopedResource() } }
        }
    }

    /// Out of the list, Undo in a pill for a moment (the file stays where it is).
    private func remove(_ ids: [Library.Entry.ID]) {
        settle()
        pending = Pending(what: .removed(library.remove(ids)))
    }

    /// A scan deleted (Scans' swipe or menu): gone from every tab, its recent too, Undo in the pill;
    /// its file is deleted only when the pill goes (killed meanwhile, the app deletes nothing).
    private func delete(_ i: PdfIndex.Item) {
        guard let url = pdfs.url(of: i) else { return }
        settle()
        let path = url.standardizedFileURL.path
        let recent = library.entries.filter { $0.name == i.name && library.url(of: $0)?.standardizedFileURL.path == path }.map { $0.id }
        pdfs.hide(i)
        pending = Pending(what: .deleted(i, url, recent.isEmpty ? nil : library.remove(recent)))
    }

    /// Undo: the removal or the deletion taken back, each in its place.
    private func undo(_ p: Pending) {
        switch p.what {
        case let .removed(r): library.restore(r)
        case let .deleted(i, _, r):
            pdfs.unhide(i)
            if let r { library.restore(r) }
        }
        pending = nil
    }

    /// The pill's change made for good (its time up, or another taking its place): a removal's
    /// thumbnails let go of, a deleted scan's file deleted.
    private func settle() {
        guard let p = pending else { return }
        pending = nil
        switch p.what {
        case let .removed(r): library.forget(r)
        case let .deleted(i, url, r):
            pdfs.delete(i, at: url)
            if let r { library.forget(r) }
        }
    }

    private func rename(_ e: Library.Entry) {
        guard let url = window.locate(e.id) else { return }
        renaming = Renaming(id: e.id, url: url, name: e.name)
    }

    /// The name chosen, the sheet gone: the file renamed (or why not, with a copy offered).
    private func renameChosen() {
        guard let r = renamed else { return }
        renamed = nil
        window.rename(r.id, at: r.url, to: r.to) { ok in if !ok { renameFailed = r } }
    }

    /// Save a copy… where a recent can't be renamed: a copy by the new name, for the person to put
    /// somewhere (then opened there).
    private func copy(_ r: Renaming) {
        let to = FileName.target(URL.temporaryDirectory.appending(path: r.url.lastPathComponent), r.to)
        Task {
            let copied = await Task.detached(priority: .userInitiated) {
                let scoped = r.url.startAccessingSecurityScopedResource()
                defer { if scoped { r.url.stopAccessingSecurityScopedResource() } }
                try? FileManager.default.removeItem(at: to)
                return (try? FileManager.default.copyItem(at: r.url, to: to)) != nil
            }.value
            if copied { copyToPlace = to }
        }
    }

    private func share(_ e: Library.Entry) {
        guard let url = window.locate(e.id) else { return }
        sharing = Shared(url: url, scoped: url.startAccessingSecurityScopedResource())
    }

    @ToolbarContentBuilder private var toolbar: some ToolbarContent {
        // Open and Scan: beside the list, on Scans and All PDFs too (the first run has its own); on the
        // iPad in the search's row (`header`).
        if !empty || tab != 0 {
            if sizeClass != .regular {
                ToolbarItem(placement: .bottomBar) { openButton }
                ToolbarSpacer(.fixed, placement: .bottomBar)
                ToolbarItem(placement: .bottomBar) {
                    Button(Strings.scanDocument) { window.scan(ScanTarget()) }
                }
                ToolbarSpacer(.flexible, placement: .bottomBar)
            }
        }
    }

    private var openButton: some View {
        Button { pickingFolder = false; importing = true } label: {
            Text(Strings.openAPdf).onPrimaryInk()
        }
        .buttonStyle(.glassProminent)
        .primaryTint()
        .keyboardShortcut("o")
    }
}

/// Home's search, above its tabs: filters them by name as one types (Clear empties it); Return or
/// Escape ends it.
private struct HomeSearch: View {
    @Binding var query: String
    var focused: FocusState<Bool>.Binding

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass").foregroundStyle(.secondary).accessibilityHidden(true)
            // One line: a growing field stayed three lines tall, its placeholder askew, after the text size
            // changed.
            TextField(Strings.allPdfsSearch, text: $query)
                .focused(focused)
                .submitLabel(.search)
                .autocorrectionDisabled()
                .textInputAutocapitalization(.never)
                .accessibilityLabel(Strings.allPdfsSearch)
                .accessibilityAddTraits(.isSearchField)
                .onKeyPress(.escape) {
                    focused.wrappedValue = false
                    return .handled
                }
            if !query.isEmpty {
                Button(Strings.clearSearch, systemImage: "xmark.circle.fill") { query = "" }
                    .labelStyle(.iconOnly)
                    .foregroundStyle(.secondary)
                    .buttonStyle(.plain)
                    .frame(minWidth: 44, minHeight: 44)
            }
        }
        .padding(.leading, 12)
        // Level with the header's large circles (48) beside it.
        .frame(minHeight: 48)
        .background(.fill.tertiary, in: .capsule)
    }
}

/// Home's tabs, the system's segmented control marked as tabs, so VoiceOver reads "Scans, tab 2 of
/// 3" (SwiftUI's segmented picker reads as buttons). Its words follow the reader's text size up to
/// XXXL (one line each: past that they'd be cut); a long press shows them large.
private struct HomeTabs: UIViewRepresentable {
    let titles: [String]
    @Binding var selected: Int

    func makeUIView(context: Context) -> UISegmentedControl {
        let c = UISegmentedControl(items: titles)
        c.accessibilityTraits.insert(.tabBar)
        c.showsLargeContentViewer = true
        c.addTarget(context.coordinator, action: #selector(Coordinator.changed(_:)), for: .valueChanged)
        Self.font(c)
        c.registerForTraitChanges([UITraitPreferredContentSizeCategory.self]) { (c: UISegmentedControl, _: UITraitCollection) in Self.font(c) }
        return c
    }

    func updateUIView(_ c: UISegmentedControl, context: Context) {
        context.coordinator.selected = $selected
        if c.selectedSegmentIndex != selected { c.selectedSegmentIndex = selected }
    }

    func makeCoordinator() -> Coordinator { Coordinator(selected: $selected) }

    /// The width Home gives it, never its own: equal segments while every title fits them, else each
    /// as wide as its title ("Zuletzt verwendet"). Left to its intrinsic width, three equal segments of
    /// the longest title outgrew the screen and widened the header, the search with it. Asked for its
    /// ideal width (`header`'s ViewThatFits, or the scroll that follows), the narrowest with every
    /// title whole: each segment as wide as its title.
    func sizeThatFits(_ proposal: ProposedViewSize, uiView c: UISegmentedControl, context: Context) -> CGSize? {
        c.apportionsSegmentWidthsByContent = false
        guard let width = proposal.width, width.isFinite else {
            c.apportionsSegmentWidthsByContent = true
            return c.intrinsicContentSize
        }
        c.apportionsSegmentWidthsByContent = c.intrinsicContentSize.width > width
        return CGSize(width: width, height: c.intrinsicContentSize.height)
    }

    private static func font(_ c: UISegmentedControl) {
        let size = min(c.traitCollection.preferredContentSizeCategory, .extraExtraExtraLarge)
        c.setTitleTextAttributes([.font: UIFont.preferredFont(forTextStyle: .subheadline, compatibleWith: UITraitCollection(preferredContentSizeCategory: size))], for: .normal)
    }

    @MainActor
    final class Coordinator: NSObject {
        var selected: Binding<Int>
        init(selected: Binding<Int>) { self.selected = selected }
        @objc func changed(_ c: UISegmentedControl) { selected.wrappedValue = c.selectedSegmentIndex }
    }
}

/// Home the first time (and with every recent removed): the app icon's stroke, dimmed, over what it's
/// for, Open a PDF in the contrast colour, Scan a document and Try a sample under it, one width,
/// centred, and the maker's wordmark at the foot (`HomeEmpty`). Home with anything in it has neither.
private struct FirstRun: View {
    let open: () -> Void
    let scan: () -> Void
    let sample: () -> Void
    /// The wordmark shows (its room is kept while it doesn't).
    let signed: Bool
    @Environment(\.colorScheme) private var scheme
    @Environment(\.verticalSizeClass) private var vertical

    var body: some View {
        HomeEmpty(signature: true, signed: signed) {
            // The app icon's stroke in the text colour at a whisper, smaller on a phone on its side.
            Image(.brandStroke)
                .resizable()
                .aspectRatio(contentMode: .fit)
                .frame(maxWidth: vertical == .compact ? 160 : 240)
                .foregroundStyle(Color.primary.opacity(scheme == .dark ? 0.08 : 0.07))
                .padding(.bottom, vertical == .compact ? 20 : 28)
                .accessibilityHidden(true)
            Text(Strings.nothingToRead)
                .font(.title2.weight(.semibold))
                .padding(.bottom, 8)
            Text(Strings.nothingToReadBodyScan)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.bottom, 28)
            VStack(spacing: 12) {
                Button(Strings.openAPdf, action: open).buttonStyle(HomeButton(primary: true)).keyboardShortcut("o")
                Button(Strings.scanDocument, action: scan).buttonStyle(HomeButton(primary: false))
                Button(Strings.trySample, action: sample).buttonStyle(HomeButton(primary: false))
            }
        }
    }
}

/// An empty tab's words and buttons: one column, 320 points wide at most, centred across and down
/// in the space it's given (scrolling when that's too short, a phone on its side), its words centred.
/// With a `signature`, the maker's wordmark under it at the foot, where the column leaves it room
/// (not on a phone on its side, nor at the largest text sizes); `signed` shows it, its room kept
/// while it's hidden so the column doesn't move.
struct HomeEmpty<Content: View>: View {
    var signature = false
    var signed = true
    @ViewBuilder let content: Content
    @State private var column: CGFloat = 0

    /// The wordmark's link and the room under it: its foot 20 points above the safe area.
    private static var foot: CGFloat { Signature.height + 12 }

    var body: some View {
        GeometryReader { space in
            let foot = signature && column + Self.foot <= space.size.height ? Self.foot : 0
            ScrollView {
                VStack(spacing: 0) {
                    VStack(spacing: 0) { content }
                        .multilineTextAlignment(.center)
                        .frame(maxWidth: 320)
                        .padding(.horizontal, 24)
                        .padding(.vertical, 24)
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { column = $0 }
                        .frame(maxWidth: .infinity, minHeight: space.size.height - foot)
                    if foot > 0 {
                        Signature()
                            .padding(.bottom, 12)
                            .opacity(signed ? 1 : 0)
                            .allowsHitTesting(signed)
                            .accessibilityHidden(!signed)
                            .animation(.easeOut(duration: 0.2), value: signed)
                    }
                }
            }
        }
    }
}

/// Anomaly's wordmark, 64 points wide in the text colour, dimmed; it links to the maker. Its link
/// is 44 points tall.
private struct Signature: View {
    static let height: CGFloat = 44
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        Link(destination: About.makerURL) {
            Image(.anomalyWordmark)
                .resizable()
                .aspectRatio(contentMode: .fit)
                .frame(width: 64)
                .foregroundStyle(Color.primary.opacity(scheme == .dark ? 0.22 : 0.26))
                .frame(minWidth: 88, minHeight: Self.height)
                .contentShape(.rect)
        }
        .accessibilityLabel(About.maker)
    }
}

/// Home's buttons, Rune's: the contrast fill for the main one, the neutral raised button (a fill,
/// a fine ring, a soft shadow) for the others; at least 50 points tall, filling their share of the
/// row; the text's size follows the reader's, its name on more lines where it must.
struct HomeButton: ButtonStyle {
    let primary: Bool
    @Environment(\.homeButtonsOneLine) private var oneLine
    @Environment(\.themeColor) private var themeColor

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            // In a row each name keeps its whole width (the row is used only while all fit), never cut.
            .fixedSize(horizontal: oneLine, vertical: false)
            .font(.headline)
            .multilineTextAlignment(.center)
            .foregroundStyle(primary ? Palette.onPrimary(themeColor) : Color(.accent))
            .padding(.horizontal, 18)
            .padding(.vertical, 12)
            .frame(maxWidth: .infinity, minHeight: 50)
            .background(primary ? Palette.primary(themeColor) : Color(.buttonNeutral), in: .rect(cornerRadius: 12))
            .overlay { if !primary { RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.buttonNeutralRing), lineWidth: 0.5) } }
            .shadow(color: primary ? .clear : Color(.buttonNeutralShadow), radius: 1.5, y: 1)
            .opacity(configuration.isPressed ? 0.8 : 1)
            .contentShape(.rect(cornerRadius: 12))
    }
}

/// A scan left unfinished: its first page, how many and for what, Resume scan; Discard in its menu
/// (nothing else lets a draft go).
private struct DraftRow: View {
    let draft: ScanDraftInfo
    let window: WindowModel
    @State private var thumb: UIImage?
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // At the largest text sizes Resume scan goes under the words, which wrap as they need.
        let layout = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading, spacing: 10)) : AnyLayout(HStackLayout(spacing: 12))
        layout {
            HStack(spacing: 12) {
                Group {
                    if let thumb { Image(uiImage: thumb).resizable().aspectRatio(contentMode: .fit) } else { Color.white }
                }
                .frame(width: 28, height: 40)
                .background(.white)
                .overlay(Rectangle().stroke(Color(.separator), lineWidth: 0.5))
                .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(Strings.unfinishedScan).foregroundStyle(.primary)
                    Text(Strings.scanFor(draft.pages, draft.target.name ?? Strings.scanNewPdf))
                        .monospacedDigit()
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                }
                .fixedSize(horizontal: false, vertical: true)
            }
            if !typeSize.isAccessibilitySize { Spacer(minLength: 8) }
            Button(Strings.resumeScan) { window.resume(draft) }
                .buttonStyle(.glass)
                .font(.subheadline.weight(.semibold))
                .lineLimit(1)
                .fixedSize()
        }
        .frame(minHeight: 44)
        .contextMenu {
            Button(Strings.discard, systemImage: "trash", role: .destructive) { window.discard(draft) }
        }
        .task {
            let dir = draft.dir
            thumb = await Task.detached(priority: .utility) { ScanDraft.thumbnail(dir) }.value
        }
    }
}

extension EnvironmentValues {
    /// Home's buttons stand in a row, each name on one line.
    @Entry var homeButtonsOneLine = false
}

/// A recent document being renamed: its entry, where its file is, its name, and the name chosen.
private struct Renaming: Identifiable {
    let id: Library.Entry.ID
    let url: URL
    let name: String
    var to = ""
}

/// What Home's pill can take back: a removal from the recents, or a scan deleted (where its file is,
/// and its recent if it had one).
private struct Pending: Identifiable {
    enum What {
        case removed(Library.Removal)
        case deleted(PdfIndex.Item, URL, Library.Removal?)
    }

    let id = UUID()
    let what: What

    var text: String {
        if case .removed = what { Strings.removedRecent } else { Strings.scanDeleted }
    }
}

/// A recent document's file shared: whether its access was started for it.
private struct Shared: Identifiable {
    let url: URL
    let scoped: Bool
    var id: URL { url }
}

/// What was just done ("Removed from recents", "Scan deleted") with Undo, for five seconds: a thin
/// bar along its foot drains over them, stopping while a finger or VoiceOver is on the pill (under
/// Reduce Motion, no bar: only the time). It appears whole and is said to VoiceOver; `gone` when its
/// time is up.
private struct UndoPill: View {
    let text: String
    let undo: () -> Void
    let gone: () -> Void
    private static let life: TimeInterval = 5
    @State private var left = life
    @State private var since = Date.now
    @State private var held = false
    @AccessibilityFocusState private var onText: Bool
    @AccessibilityFocusState private var onUndo: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var paused: Bool { held || onText || onUndo }

    var body: some View {
        HStack(spacing: 12) {
            Text(text)
                .lineLimit(2)
                .accessibilityFocused($onText)
            Divider().frame(height: 20)
            Button(Strings.undo, action: undo)
                .fontWeight(.semibold)
                .foregroundStyle(Color(.accent))
                .frame(minHeight: 44)
                .contentShape(.rect)
                .buttonStyle(.plain)
                .accessibilityFocused($onUndo)
        }
        .font(.subheadline)
        .padding(.horizontal, 16)
        .frame(minHeight: 44)
        .overlay(alignment: .bottom) {
            if !reduceMotion {
                Drain(life: Self.life, paused: paused) { paused ? left : max(left - Date.now.timeIntervalSince(since), 0) }
            }
        }
        .surface(in: .capsule)
        .simultaneousGesture(DragGesture(minimumDistance: 0).onChanged { _ in held = true }.onEnded { _ in held = false })
        .padding(.horizontal, 16)
        .onAppear { AccessibilityNotification.Announcement(text).post() }
        .onChange(of: paused) { _, now in
            if now { left = max(left - Date.now.timeIntervalSince(since), 0) } else { since = .now }
        }
        .task(id: paused) {
            guard !paused else { return }
            try? await Task.sleep(for: .seconds(left))
            if !Task.isCancelled { gone() }
        }
    }
}

/// A document opened before: its first page (a lock over it if it needs a password), its name,
/// the page it was left on and when.
private struct RecentRow: View {
    let entry: Library.Entry
    let thumb: UIImage?

    var body: some View {
        HStack(spacing: 12) {
            ZStack {
                if let thumb, entry.locked != true {
                    Image(uiImage: thumb).resizable().aspectRatio(contentMode: .fit)
                        .overlay(Rectangle().strokeBorder(Color(uiColor: Palette.border), lineWidth: 0.5))
                } else {
                    Rectangle().fill(Color(.layer01))
                        .aspectRatio(1 / 1.414, contentMode: .fit)
                        .overlay(Rectangle().strokeBorder(Color(uiColor: Palette.border), lineWidth: 0.5))
                }
                if entry.locked == true {
                    Image(systemName: "lock.fill").font(.system(size: 13, weight: .semibold)).foregroundStyle(Color(uiColor: Palette.icon))
                }
            }
            .frame(width: Library.thumbWidth, height: 44)
            .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(entry.name)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .foregroundStyle(.primary)
                Text("\(Strings.recentMeta((entry.shown ?? entry.page) + 1, entry.pages)) · \(entry.opened.formatted(.relative(presentation: .named).locale(Strings.locale)))")
                    .monospacedDigit()
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
        }
        .frame(minHeight: 56)
        .accessibilityElement(children: .combine)
        .accessibilityValue(entry.locked == true ? Strings.passwordProtected : "")
    }
}
