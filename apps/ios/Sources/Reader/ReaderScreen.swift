import PhotosUI
import SwiftUI

extension EnvironmentValues {
    @Entry var pageTheme = PageTheme.original
}

/// A document's screen: the pages, with the bars and sheets around them. The top bar has Share,
/// Undo, Search (one field for the document's text and the app's commands) and ⋯. At compact width
/// (iPhone, a narrow Split View) the tools are a bar under the pages (Pages, Highlight, Draw, Sign,
/// Add) and the thumbnails and outline a sheet; at regular width (iPad) the tools are a group in
/// the top bar, customisable (their words dropped where they don't fit), and the thumbnails and
/// outline a sidebar beside the pages. Drawing, the pill with its tools takes the bar's place
/// (under the pages on the iPad).
struct ReaderScreen: View {
    @Bindable var session: ReaderSession
    /// The iPad's tabs, whose document this is (nil on the phone): Back with one tab closes it as
    /// they decide, with two or more goes Home keeping them; with their strip, a tab mutes its own
    /// sound.
    var tabs: WindowTabs?
    /// Whether the window's tabs are in the strip on top (false: in the rail beside the pages).
    var tabsOnTop = true
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.verticalSizeClass) private var heightClass
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.colorScheme) private var scheme
    @SceneStorage("sidebar") private var sidebarShown = true
    /// The sidebar's width as dragged, for the window (shown as it fits: `sidebarWidth`).
    @SceneStorage(DocumentSidebar.widthKey) private var sidebarAsked = Double(DocumentSidebar.width)
    @AppStorage(PageThemePrefs.themeKey) private var themeRaw = ""
    @AppStorage(PageThemePrefs.legacyDarkKey) private var legacyDark = false
    @AppStorage(PageThemePrefs.paperKey) private var paperRaw = ""
    @AppStorage(PageThemePrefs.inkKey) private var inkRaw = ""
    @AppStorage(PageThemePrefs.keepImagesKey) private var keepImagesStored = true
    /// Bumped on PageThemePrefs.didChange so changes saved elsewhere land in the same frame.
    @State private var prefsTick = 0
    /// The global default appearance: @AppStorage observes its keys, the prefs read the fresh values.
    private var defaultAppearance: PageAppearance {
        _ = themeRaw; _ = legacyDark
        return PageThemePrefs.appearance
    }
    /// The custom pair and image switch, observed through @AppStorage so edits update live.
    private var customPaper: UInt32 {
        _ = paperRaw
        return PageThemePrefs.customPaper
    }
    private var customInk: UInt32 {
        _ = inkRaw
        return PageThemePrefs.customInk
    }
    private var keepImages: Bool {
        _ = keepImagesStored
        return PageThemePrefs.keepImages
    }
    private var defaultPageTheme: PageTheme {
        _ = prefsTick
        return defaultAppearance.resolve(appDark: scheme == .dark, paper: customPaper, ink: customInk, keepImages: keepImages)
    }
    private var pageTheme: PageTheme {
        _ = prefsTick
        if let preset = session.pageThemeOverride {
            return preset.resolve(paper: customPaper, ink: customInk, keepImages: keepImages)
        }
        return defaultPageTheme
    }
    /// Any open document pinned to Custom: its Settings editor shows too.
    private var anyDocumentUsesCustom: Bool {
        session.pageThemeOverride == .custom || (tabs?.sessions.values.contains { $0.pageThemeOverride == .custom } ?? false)
    }
    /// Dim original pages only, keeping the preference when switching paper.
    @AppStorage("dim-pages") private var dimmed = false
    /// Fit page (a whole page in view) rather than fit width, for every document.
    @AppStorage("fit-page") private var fitPage = false
    @AppStorage(NoteDriver.shownKey) private var showNotes = true
    @Environment(\.scenePhase) private var phase
    @Environment(\.dismiss) private var dismiss
    /// Back with the person's edits unsaved: Save, Don't Save or Cancel (the desktop's question);
    /// and, saved, the reader goes once the signed-file alert is read.
    @State private var asking = false
    @State private var leaving = false
    /// The file notices' height under the top bar, the pages' room under them.
    @State private var notices: CGFloat = 0
    /// Search's field's height under the top bar: the pages' room under it (the commands it offers
    /// float over them).
    @State private var searchHeight: CGFloat = 0
    @State private var goToText = ""
    /// Rename…: its sheet shows; the name chosen (renamed once the sheet's gone); one it couldn't take.
    @State private var renaming = false
    @State private var newName: String?
    @State private var renameFailed: String?
    @State private var pagesShown = false
    /// Reading mode's size, font and theme (Aa), for every document.
    @State private var readingStyle = ReadingStyle.saved
    @State private var readingPanelShown = false
    @State private var readingPanelHeight: CGFloat = 300
    /// A reflowable book's Aa panel and its height.
    @State private var bookPanelShown = false
    @State private var bookPanelHeight: CGFloat = 380
    @State private var contentsShown = false
    @State private var photo: PhotosPickerItem?
    /// The screen's width, for whether the iPad's tools fit with their words.
    @State private var width: CGFloat = 0

    private var regular: Bool { sizeClass == .regular }
    /// A document with sound or video: its Mute in the top bar takes the place of one button there
    /// (Page ⇄ text on the phone, Share on the iPad), which goes into ⋯ where the other has it: with
    /// one more, iOS drops the title from the bar instead of cutting it short.
    private var muteInBar: Bool { session.media.enabled && session.hasMedia && !(tabs?.stripShown ?? false) }
    private var readingInBar: Bool { !regular && !muteInBar && !session.isReflowable }
    private var shareInBar: Bool { regular && !muteInBar }
    private var sidebarWidth: CGFloat { DocumentSidebar.width(sidebarAsked, screen: width) }
    /// Back asks first: edited, and the only document (with more tabs it goes Home, the edits kept).
    private var asksOnBack: Bool { session.editState.unsaved && !(tabs?.stripShown ?? false) }
    /// The pages' and the flow's room under the top bar: the file notices, and search's field (8
    /// over it, 8 under it) while it's open, so it covers no heading.
    private var topRoom: CGFloat { notices + (session.searchShown && !session.chromeHidden ? searchHeight + 16 : 0) }
    /// A script's dialog is over the reader: the bars under its scrim don't show.
    private var scriptDialog: Bool { session.scripts.prompt != nil || session.scripts.ask != nil }
    /// The phone at the accessibility text sizes: the bar drops its title (its own, or one put in its
    /// middle) for its buttons, so the title shows under it.
    private var ownTitle: Bool { !regular && typeSize.isAccessibilitySize }

    private var renameItem: some View {
        Button(Strings.rename, systemImage: "pencil") { renaming = true }
    }

    /// The name chosen, the sheet gone: the file renamed (or why not, with a copy offered).
    private func renameChosen() {
        guard let name = newName else { return }
        newName = nil
        session.rename(to: name) { ok in if !ok { renameFailed = name } }
    }

    // The screen is built in steps (the pages, their bar, what editing and sharing show over them),
    // each its own expression: as one chain of some 30 modifiers it took the type checker 11 s on
    // Xcode 27, and Xcode 26's gave up ("unable to type-check this expression in reasonable time").
    var body: some View {
        sharing
            .environment(\.pageTheme, pageTheme)
            .onReceive(NotificationCenter.default.publisher(for: PageThemePrefs.didChange)) { _ in prefsTick &+= 1 }
            .onChange(of: readingStyle) { _, s in s.save() }
            // Another tab's document: what this screen had open over the last one goes.
            .onChange(of: ObjectIdentifier(session)) {
                (asking, renaming, pagesShown, readingPanelShown, bookPanelShown, contentsShown, goToText) = (false, false, false, false, false, false, "")
            }
            // The iPad's screen goes on from tab to tab: only a nudge of the same document's counts.
            .onChange(of: Nudge(session: ObjectIdentifier(session), nudge: session.readingSizeNudge)) { old, n in
                guard old.session == n.session else { return }
                readingStyle.step = min(max(readingStyle.step + n.nudge.by, ReadingStyle.steps.lowerBound), ReadingStyle.steps.upperBound)
            }

            // A reading theme other than Auto: the bars over the flow take its light or dark, so their
            // words stay legible over its paper (Sepia under a dark system's white words otherwise); not
            // with the iPad's sidebar, whose paper (the app's) is under the title.
            .toolbarColorScheme(session.readingText && readingStyle.theme != .auto && !(regular && sidebarShown) ? (readingStyle.theme == .dark ? .dark : .light) : nil, for: .navigationBar)
            .focusedSceneValue(\.reader, session)
            // With the document, in one go: the menu bar is made once as the reader shows.
            .focusedSceneValue(\.tabs, tabs)
            // A tab's document lives as long as its tab.
            .onDisappear { if tabs == nil { session.close() } }
    }

    /// The pages beside the iPad's sidebar, with the document's bars and pills over them.
    private var pages: some View {
        // The pages keep their place in the tree whether or not the sidebar shows, so a change of
        // width re-lays them out instead of making them again.
        HStack(spacing: 0) {
            if regular, sidebarShown {
                // Its thumbnails are its document's (the iPad's screen goes on from tab to tab).
                DocumentSidebar(session: session)
                    .id(session)
                    .frame(width: sidebarWidth)
                // Its edge lands at once as it's dragged (as the sidebar's button does), over the
                // pages beside it (a target wider than the line).
                Divider()
                    .overlay {
                        SidebarEdge(width: sidebarWidth) { w in
                            var t = Transaction()
                            t.disablesAnimations = true
                            withTransaction(t) { sidebarAsked = Double(DocumentSidebar.width(Double(w), screen: width)) }
                        }
                        .frame(width: 24)
                    }
                    .zIndex(1)
                    .ignoresSafeArea()
            }
            // Reading mode's flow lies over the pages, which keep their place under it.
            ZStack {
                if let tabs {
                    TabSurface(session: session, tabs: tabs, dimmed: dimmed, fitPage: fitPage, showNotes: showNotes, strip: ((tabs.stripShown && tabsOnTop) ? TabStrip.height : 0) + topRoom)
                } else {
                    PageSurface(session: session, dimmed: dimmed, fitPage: fitPage, showNotes: showNotes, top: topRoom)
                }
                if session.readingText {
                    FlowSurface(session: session, style: readingStyle, top: topRoom)
                        .id(session)
                        // Aa's sheet leaves the flow live, to see each change; a tap on it closes the sheet.
                        .simultaneousGesture(TapGesture().onEnded { if readingPanelShown { readingPanelShown = false } })
                }
            }
            .ignoresSafeArea()
            // A file gone, edits the journal couldn't keep: said under the top bar, the pages under them.
            .safeAreaInset(edge: .top, spacing: 0) {
                VStack(spacing: 0) { FileNotices(session: session) }
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { notices = $0 }
            }
            // The document's bars and pills over its pages, not the iPad's sidebar: centred on the pages
            // and moving with the sidebar's edge.
            .safeAreaInset(edge: .bottom) {
                VStack(spacing: 8) {
                    // An action that failed, above the dock till it's closed or its fix works (bars hidden too).
                    if let e = session.actionError {
                        ErrorPill(error: e) { session.actionError = nil }.frame(maxWidth: 640).id(e.id)
                    }
                    // The document's scripts paused, or a request of theirs refused (it stays till closed).
                    ScriptsPill.Slot(scripts: session.scripts)
                    // A page's sound, playing on while the pages are read (bars hidden too).
                    if let clip = session.media.audio { AudioBar(media: session.media, clip: clip) }
                    if session.typing != nil {
                        FieldBar(session: session)
                    } else if let b = session.textBox, b.selected || b.problem != nil {
                        TextBoxBar(session: session, state: b).frame(maxWidth: 640)
                    } else if let e = session.textEdit {
                        TextEditBar(entry: e, session: session).frame(maxWidth: 640)
                    } else if session.closeUp != nil {
                        CloseUpBar(session: session).frame(maxWidth: 640)
                    } else {
                        if session.searchShown, session.searched {
                            // What a replace did, the replace row (its chevron opens it), then the count.
                            if let n = session.replaceNotice { ReplaceNoticePill(notice: n, session: session).frame(maxWidth: 640).id(n.id) }
                            if session.replaceShown, session.isEditable { ReplaceBar(session: session).frame(maxWidth: 640) }
                            SearchBar(session: session)
                        }
                        if !session.chromeHidden {
                            if session.drawing {
                                // The iPad's: as wide as its items, not stretched with blank cells before Done.
                                DrawPill(session: session).fixedSize(horizontal: regular, vertical: false)
                            } else if !regular, !session.searchShown, !session.readingText {
                                // Search's own bar takes its place (not riding up on the keyboard).
                                ToolBar(session: session) { pagesShown = true }
                            }
                        }
                    }
                }
                .padding(.bottom, 8)
                // A script's dialog over the reader: the dock and pills don't show under its scrim.
                .opacity(scriptDialog ? 0 : 1)
                .accessibilityHidden(scriptDialog)
            }
            .overlay(alignment: .bottom) {
                if let n = session.added { AddedPill(count: n) { session.undo() }.padding(.bottom, 96) }
            }
            .overlay(alignment: .top) {
                // Over the pages, under the bar: it moves nothing as it comes and goes.
                VStack(spacing: 8) {
                    if ownTitle, !session.searchShown, !session.chromeHidden { Menu { renameItem } label: { ReaderTitle(session: session) }.buttonStyle(.plain) }
                    if session.searchShown, !session.chromeHidden { SearchPanel(session: session, covered: readingPanelShown || bookPanelShown) { searchHeight = $0 }.frame(maxWidth: 560) }
                    if session.repaired, !session.chromeHidden { RepairedBanner(session: session) }
                    if !session.isEditable, !session.isPdf, !session.readOnlyDismissed, !session.chromeHidden {
                        ReadOnlyBanner(session: session) { session.readOnlyDismissed = true }
                    }
                    // A document that asks to open as a presentation: Present offered, for this time.
                    if session.presentOffered, !session.chromeHidden, !session.searchShown { PresentNotice(session: session) }
                    if !session.chromeHidden { ScriptsNotice.Slot(scripts: session.scripts) }
                    if session.certifiedNotice, session.certification > 0, !session.chromeHidden { CertifiedPill(level: session.certification) }
                    if let h = session.hint, !session.chromeHidden { HintPill(text: h, time: session.hintTime, hold: session.holdHint) }
                }
                .padding(.horizontal, 12)
                .padding(.top, 8)
            }
        }
        .background(Color(Palette.canvas).ignoresSafeArea())
    }

    /// The pages under the top bar: the title, its buttons and the iPad's tools.
    private var barred: some View {
        pages
            // The page number is read only by this small view, so a page change while scrolling
            // re-evaluates it and not this whole screen.
            .navigationTitle(session.title)
            .navigationBarTitleDisplayMode(.inline)
            // In dark mode the bar's glass tinted dark: over a white page its words keep their contrast
            // (on hardware the glass lightens there); elsewhere the system's own.
            .toolbarBackground(Color.black.opacity(Surface.barTint), for: .navigationBar)
            .toolbarBackgroundVisibility(scheme == .dark ? .visible : .hidden, for: .navigationBar)
            .toolbar(session.chromeHidden ? .hidden : .visible, for: .navigationBar)
            .statusBarHidden(session.chromeHidden)
            // Edited, Back closes the document by asking first: the system's Back (and its swipe, which
            // goes with it) gives way to one that asks.
            .navigationBarBackButtonHidden(asksOnBack)
            .toolbar { barItems }
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
            .modifier(ToolGroup(session: session, regular: regular, labels: labelsFit))
    }

    @ToolbarContentBuilder private var barItems: some ToolbarContent {
        if asksOnBack {
            ToolbarItem(placement: .topBarLeading) {
                Button(Strings.back, systemImage: "chevron.backward") { if let tabs { tabs.closeActive() } else { asking = true } }
                    .accessibilityIdentifier("reader-back")
            }
        }
        // The title, a menu: a tap or a long press offers Rename…. Drawn here (not the system's title
        // menu, which keeps its width and pushed Search and ⋯ into the overflow on a 390-point
        // phone): it's cut short as the plain title was.
        if !ownTitle {
            ToolbarItem(placement: .principal) { BarTitle(session: session) { renaming = true } }
            .sharedBackgroundVisibility(.hidden)
        }
        if regular {
            ToolbarItem(placement: .topBarLeading) {
                Button(sidebarShown ? Strings.hideSidebar : Strings.showSidebar, systemImage: "sidebar.leading") {
                    // Lands at once: animating it would lay the pages out on every frame.
                    var t = Transaction()
                    t.disablesAnimations = true
                    withTransaction(t) { sidebarShown.toggle() }
                }
            }
        }
        // Page ⇄ text in the phone's top bar (the iPad's is in ⋯ and its tool group).
        if readingInBar {
            ToolbarItem(placement: .topBarTrailing) { readingToggle }
        }
        // On the phone Share is in ⋯, so the title keeps its room beside Page ⇄ text.
        if shareInBar {
            ToolbarItem(placement: .topBarTrailing) {
                Button(Strings.share, systemImage: "square.and.arrow.up") { session.shareShown = true }
                    .accessibilityIdentifier("share")
                    .popover(isPresented: Binding(get: { shareInBar && session.shareShown }, set: { session.shareShown = $0 })) {
                        ShareFile(url: session.url, activities: session.shareActivities) { session.shareShown = false }
                            .frame(minWidth: 340, idealWidth: 380, minHeight: 520)
                    }
            }
        }
        // Undo beside Search wherever the document can be edited: always there (it says so
        // when there's nothing to undo), never greyed. Redo is in ⋯.
        if session.isEditable, !session.readingText {
            ToolbarItem(placement: .topBarTrailing) {
                Button(Strings.undo, systemImage: "arrow.uturn.backward") { session.undoOrSay() }
                    .accessibilityIdentifier("undo")
            }
        }
        // Aa while reading: size, font, theme. A popover from it on the iPad and a phone held
        // sideways; on a phone held upright a sheet from the screen, as Share's: one from the bar's
        // button there hid the bar's whole group of buttons while it was up (iOS 26 turns the
        // button into what it presents). Sideways a sheet from the screen fills it, its height
        // ignored, where the button's stays a card under the bar.
        // Aa while reading or for a reflowable book (its text options, never PDF reading mode).
        if session.readingText || session.isReflowable {
            ToolbarItem(placement: .topBarTrailing) {
                Button(Strings.textOptions, systemImage: "textformat") {
                    if session.isReflowable { bookPanelShown = true } else { readingPanelShown = true }
                }
                .accessibilityLabel(Strings.textOptions)
                .accessibilityIdentifier(session.isReflowable ? "book-options" : "reading-options")
                .popover(isPresented: session.isReflowable ? bookPanelOn(popover: true) : readingPanelOn(popover: true)) {
                    if session.isReflowable { bookPanel } else { readingPanel }
                }
            }
        }
        // With the iPad's strip, each tab's speaker mutes it instead.
        if muteInBar {
            ToolbarItem(placement: .topBarTrailing) {
                Button(
                    session.media.muted ? Strings.mediaUnmute : Strings.mediaMute,
                    systemImage: session.media.muted ? "speaker.slash.fill" : "speaker.wave.2.fill"
                ) { session.media.toggleMute() }
                    .accessibilityIdentifier("media-global-mute")
            }
        }
        ToolbarItem(placement: .topBarTrailing) {
            Button(Strings.search, systemImage: "magnifyingglass") { session.searchShown = true }
                .accessibilityIdentifier("search")
        }
        ToolbarItem(placement: .topBarTrailing) { moreMenu }
    }

    /// What editing asks and shows over the reader: text entry, choices, signing, stamps, saving,
    /// renaming.
    private var editing: some View {
        barred
            .sheet(item: $session.textEntry) { TextEntrySheet(entry: $0, session: session) }
            .alert(Strings.textSavedSigned, isPresented: $session.keptText) {
                Button(Strings.ok) {
                    if leaving { dismiss() }
                    tabs?.signedAlertRead()
                }
            } message: {
                Text(Strings.textSavedSignedAbout)
            }
            .sheet(item: $session.choosing) { ChoiceSheet(entry: $0, session: session) }
            .modifier(ScriptsLayer(scripts: session.scripts))
            .modifier(FileFitLayer(session: session))
            .sheet(item: $session.signing) { _ in SignSheet(session: session) }
            .sheet(item: $session.stamping) { StampSheet(entry: $0, session: session) }
            .sheet(isPresented: $session.stampsOpen) { StampsSheet(session: session) }
            .alert(Strings.goToPage, isPresented: $session.goToShown) {
                TextField(Strings.pageNumber(session.document.pageCount), text: $goToText)
                    .keyboardType(.numberPad)
                Button(Strings.go) { goToTyped() }
                Button(Strings.cancel, role: .cancel) { goToText = "" }
            }
            .alert(Strings.saveFailed(session.name), isPresented: Binding(get: { session.saveFailure != nil }, set: { if !$0 { session.saveFailure = nil } }), presenting: session.saveFailure) { f in
                Button(Strings.saveCopy) { session.saveCopy() }
                if !f.readOnly { Button(Strings.tryAgain) { session.saveNow() } }
                Button(Strings.cancel, role: .cancel) {}
            } message: { f in
                Text(f.readOnly ? Strings.saveReadOnly : Strings.saveFailedAbout)
            }
            // Save leaves once it's saved (a failure's alert shows, and the reader stays); Don't Save
            // drops the edits as it closes.
            .alert(Strings.saveChanges(session.title), isPresented: $asking) {
                Button(Strings.save) {
                    session.saveNow { ok in
                        guard ok else { return }
                        if session.keptText { leaving = true } else { dismiss() }
                    }
                }
                .accessibilityIdentifier("close-save")
                Button(Strings.dontSave, role: .destructive) {
                    session.discarding = true
                    dismiss()
                }
                .accessibilityIdentifier("close-dont-save")
                Button(Strings.cancel, role: .cancel) {}
                    .accessibilityIdentifier("close-cancel")
            } message: {
                Text(Strings.saveChangesAbout)
            }
            .sheet(isPresented: $renaming, onDismiss: renameChosen) {
                NameSheet(title: Strings.renameTitle, action: Strings.renameTitle, ext: session.url.pathExtension, name: session.name, taken: { FileName.taken(session.url, $0) }) { name, _ in
                    newName = name
                }
            }
            .alert(Strings.cantRename, isPresented: Binding(get: { renameFailed != nil }, set: { if !$0 { renameFailed = nil } }), presenting: renameFailed) { name in
                Button(Strings.saveCopy) { session.saveCopy(as: name) }
                Button(Strings.cancel, role: .cancel) {}
            } message: { _ in
                Text(Strings.cantRenameAbout)
            }
            .fileMover(isPresented: Binding(get: { session.copyToPlace != nil }, set: { if !$0 { session.copyToPlace = nil } }), file: session.copyToPlace) { result in
                if case let .success(placed) = result { session.copyPlaced(placed) } else { session.copyEnded() }
            } onCancellation: {
                session.copyEnded()
            }
            .onChange(of: phase) { _, p in
                if p != .active { session.media.backgrounded() }
                if p == .background { session.backgrounded() }
            }
    }

    /// Results, pages, export, share and media over the reader.
    private var sharing: some View {
        editing
            .sheet(isPresented: $session.resultsShown) { ResultsSheet(session: session) }
            .sheet(isPresented: $pagesShown) { PagesSheet(session: session) }
            // Change page colours…: Settings with the custom colour editor open; it changes no preset.
            .sheet(isPresented: $session.settingsShown) {
                SettingsView(revealCustomColours: true, anyDocumentUsesCustom: anyDocumentUsesCustom)
                    .presentationSizing(.page)
            }
            // Share's export: its progress over the reader (the Export sheet's is in its button).
            .overlay { if let job = session.exporting, !job.toFiles { ExportProgress(job: job) { session.cancelExport() } } }
            .sheet(isPresented: $session.exportShown) { ExportSheet(session: session) }
            .sheet(item: $session.reducing) { ReduceSheet(model: $0, folder: session.revealable ? session.url.deletingLastPathComponent() : nil) }
            // Share on the phone (the iPad's is a popover by its button).
            .sheet(isPresented: Binding(get: { !shareInBar && session.shareShown }, set: { session.shareShown = $0 })) {
                ShareFile(url: session.url, activities: session.shareActivities) { session.shareShown = false }
                    .presentationDetents([.medium, .large])
                    .ignoresSafeArea()
            }
            .onChange(of: session.shareShown) { _, shown in if !shown { session.shareClosed() } }
            .sheet(isPresented: $session.sharePagesShown) { PagesSheet(session: session) }
            .sheet(item: $session.exported, onDismiss: { session.exportShared() }) { f in
                ShareFile(url: f.url) { session.exportShared() }
                    .presentationDetents([.medium, .large])
                    .ignoresSafeArea()
            }
            // Share's Excel with no tables: a choice, Word instead (a failure is the error pill's).
            .alert(session.exportProblem?.message ?? "", isPresented: Binding(get: { session.exportProblem != nil }, set: { if !$0 { session.exportProblem = nil } }), presenting: session.exportProblem) { _ in
                Button(Strings.exportToWord) { session.export(.word, toFiles: false) }
                Button(Strings.cancel, role: .cancel) {}
            }
            .sheet(isPresented: $contentsShown) { ContentsSheet(session: session) }
            .sheet(isPresented: readingPanelOn(popover: false)) { readingPanel }
            .sheet(isPresented: bookPanelOn(popover: false)) { bookPanel }
            // A page's media on the web: asked before the browser opens it (never fetched here).
            .alert(Strings.mediaExternalTitle, isPresented: Binding(get: { session.media.remote != nil }, set: { if !$0 { session.media.remote = nil } }), presenting: session.media.remote) { _ in
                Button(Strings.mediaExternalOpen) { session.media.openRemote() }
                Button(Strings.cancel, role: .cancel) {}
            } message: { r in
                Text(Strings.mediaExternalBody(r.host))
            }
            // Save media…: its file, for the share sheet; gone with it.
            .sheet(item: Binding(get: { session.media.shared }, set: { session.media.shared = $0 }), onDismiss: { session.media.sharedDone() }) { f in
                ShareFile(url: f.url) { session.media.shared = nil }
                    .presentationDetents([.medium, .large])
                    .ignoresSafeArea()
            }
            .photosPicker(isPresented: $session.imagePicking, selection: $photo, matching: .images)
            .onChange(of: photo) { _, item in
                guard let item else { return }
                photo = nil
                Task { if let data = try? await item.loadTransferable(type: Data.self) { session.addImage(data) } }
            }
    }

    private struct Nudge: Equatable {
        let session: ObjectIdentifier
        let nudge: ReaderSession.SizeNudge
    }

    /// The iPad's tools fit the top bar with their words: what's left between its ends (about 380
    /// points with the sidebar's button, Share, Search and ⋯) and the sidebar, as the desktop
    /// drops its tools' words when they don't fit.
    private var labelsFit: Bool {
        let room = width - 380 - (sidebarShown ? sidebarWidth : 0)
        let words = [Strings.highlight, Strings.note, Strings.draw, Strings.textBox, Strings.sign]
        return room >= words.reduce(0) { $0 + 44 + CGFloat($1.count) * 8.5 }
    }

    /// Aa's panel shown, as the button's popover or the upright phone's sheet.
    private func readingPanelOn(popover: Bool) -> Binding<Bool> {
        Binding(get: { (regular || heightClass == .compact) == popover && readingPanelShown }, set: { readingPanelShown = $0 })
    }

    /// Aa's panel, as tall as what it holds (the text size changes it), the flow live above it to see
    /// each change.
    private var readingPanel: some View {
        ReadingPanel(style: $readingStyle)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { readingPanelHeight = max($0 + 16, 200) }
            .presentationCompactAdaptation(.sheet)
            .presentationDetents([.height(readingPanelHeight)])
            .presentationBackgroundInteraction(.enabled(upThrough: .height(readingPanelHeight)))
    }

    /// A book's Aa panel shown, as the button's popover or the upright phone's sheet.
    private func bookPanelOn(popover: Bool) -> Binding<Bool> {
        Binding(get: { (regular || heightClass == .compact) == popover && bookPanelShown }, set: { bookPanelShown = $0 })
    }

    /// A book's Aa panel, as tall as what it holds, the pages live above it to see each change.
    private var bookPanel: some View {
        BookTextPanel(style: Binding(get: { session.bookStyle }, set: { session.setBookStyle($0) }),
                      rtl: session.document.layoutHints.rightToLeft)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { bookPanelHeight = max($0 + 16, 240) }
            .presentationCompactAdaptation(.sheet)
            .presentationDetents([.height(bookPanelHeight)])
            .presentationBackgroundInteraction(.enabled(upThrough: .height(bookPanelHeight)))
    }

    /// Reading mode on or off, the same on every platform: one toggle with the reader's icon (a page
    /// of text lines, as Safari's Reader), the bar's selected state while on; Aa only while on.
    private var readingOn: Binding<Bool> {
        Binding(get: { session.readingText }, set: { session.setReadingText($0) })
    }

    private var readingToggle: some View {
        Toggle(isOn: readingOn) { Label(Strings.readingMode, systemImage: "doc.plaintext") }
            .toggleStyle(.button)
            .accessibilityIdentifier("reading-toggle")
    }

    /// The page typed (in the app's language's digits too), within the document.
    private func goToTyped() {
        let f = NumberFormatter()
        f.locale = Locale(identifier: Bundle.main.preferredLocalizations.first ?? "en")
        defer { goToText = "" }
        guard let n = f.number(from: goToText.trimmingCharacters(in: .whitespaces))?.intValue ?? Int(goToText) else { return }
        session.go(to: .page(min(max(n, 1), session.document.pageCount) - 1, nil))
    }

    /// What's done less often than reading: one menu, so the bars stay small. Its contents are
    /// made once the first page is in (building a menu costs the first page time): until then the
    /// same button, looking the same.
    @ViewBuilder
    private var moreMenu: some View {
        if session.firstPageIn { moreMenuReady } else { Button(Strings.more, systemImage: "ellipsis") {} }
    }

    private var moreMenuReady: some View {
        // Every platform's ⋯ alike (Android's android-export c1cb5d26): an icon on every command, the
        // same symbols for the same commands, groups between dividers, the view's toggles and fit
        // choices each marked while on, and only what applies.
        Menu {
            // iOS 26 stops a bar button's menu at about 520 points, however tall the screen, and cuts
            // the row there: the commands and the view's toggles go three to a row (a fourth and more
            // as rows under them) and the fit is one row, so the whole menu shows, Save included, on the phone and the
            // iPad (a phone held sideways, shorter than that, scrolls it).
            // Save while the person's edits aren't saved (Android's); Redo when there's something to
            // redo (Undo is in the bar).
            ControlGroup {
                if session.editState.unsaved { Button(Strings.save, systemImage: "square.and.arrow.down") { session.saveNow() }.accessibilityIdentifier("save") }
                if session.editState.canRedo { Button(Strings.redo, systemImage: "arrow.uturn.forward") { session.redo() } }
                // The document full screen, a page at a time, from the page in view.
                Button(Strings.present, systemImage: "play.rectangle") { session.present() }
                    .accessibilityIdentifier("present")
                Button(Strings.goToPage, systemImage: "arrow.turn.down.right") { session.goToShown = true }
                if session.readingText {
                    Button(Strings.contents, systemImage: "list.bullet") { contentsShown = true }
                }
                Button(Strings.copyPageText, systemImage: "doc.on.clipboard") { session.copyPageText() }
            }
            Section {
                ControlGroup {
                    if session.canConvertToPdf {
                        Button(Strings.convertToPdf, systemImage: "doc.badge.arrow.up") { session.convertToPdf() }
                            .accessibilityIdentifier("convert-to-pdf")
                    }
                    Button(Strings.exportMenu, systemImage: "arrow.up.doc") { session.showExport() }
                    // The iPad's Share is in the top bar (unless Mute took its place).
                    if !shareInBar {
                        Button(Strings.share, systemImage: "square.and.arrow.up") { session.shareShown = true }
                    }
                    if session.isPdf || session.canConvertToPdf {
                        Button(Strings.printDialog, systemImage: "printer") { session.print() }
                    }
                    if session.isEditable {
                        Button(Strings.reduceFileSize, systemImage: "arrow.down.right.and.arrow.up.left") { session.beginReducing() }
                            .accessibilityIdentifier("reduce-open")
                    }
                }
                // Its folder under it, the row's second line.
                if let folder = session.folderName, session.revealable {
                    Button { session.revealInFiles() } label: {
                        Image(systemName: "folder")
                        Text(Strings.showInFiles)
                        Text(Strings.inFolder(folder))
                    }
                }
            }
            // The iPad's tool group has no Add: what it holds is here, one row (five would push the
            // menu past its height).
            if regular, !session.readingText, session.isEditable {
                Section { Menu(Strings.add, systemImage: "plus.circle") { AddItems(session: session) } }
            }
            if !readingInBar || !session.readingText {
                ControlGroup {
                    if !readingInBar, !session.isReflowable {
                        Toggle(isOn: readingOn) { Label(Strings.readingMode, systemImage: "doc.plaintext") }
                    }
                    if !session.readingText {
                        if !pageTheme.isDark {
                            Toggle(isOn: $dimmed) { Label(Strings.dimPages, systemImage: "sun.min") }
                        }
                        // Notes' markers on the pages (highlights stay: they're the page's marks).
                        Toggle(isOn: $showNotes) { Label(Strings.showNotes, systemImage: "text.bubble") }
                    }
                }
                // Per-tab page appearance: a radio group of its own, outside any ControlGroup.
                if !session.readingText {
                    Menu {
                        Button {
                            session.pageThemeOverride = nil
                        } label: {
                            if session.pageThemeOverride == nil { Label(Strings.pageAppearanceUseDefault, systemImage: "checkmark") } else { Text(Strings.pageAppearanceUseDefault) }
                        }
                        Divider()
                        ForEach(PagePreset.allCases) { preset in
                            Button {
                                session.pageThemeOverride = preset
                            } label: {
                                if session.pageThemeOverride == preset { Label(preset.name, systemImage: "checkmark") } else { Text(preset.name) }
                            }
                        }
                        Divider()
                        Button(Strings.pageAppearanceChangeColours, systemImage: "paintpalette") { session.settingsShown = true }
                    } label: {
                        Label(Strings.pageAppearance, systemImage: "circle.lefthalf.filled")
                    }
                    .accessibilityIdentifier("page-appearance")
                }
            }
            // Complementary toggles in a ControlGroup rather than .pickerStyle(.palette): iOS 26's
            // palette menu sizes a text-only selected item's backdrop as a ~38×38 icon square on
            // open instead of wrapping the button, whereas ControlGroup gives each choice an equal
            // full-width cell and matching full-cell selection pill.
            ControlGroup {
                Toggle(isOn: Binding(get: { !fitPage }, set: { if $0 { fitPage = false } })) {
                    Label(Strings.fitWidth, systemImage: "arrow.left.and.right")
                }
                .accessibilityIdentifier("fit-width")
                Toggle(isOn: Binding(get: { fitPage }, set: { if $0 { fitPage = true } })) {
                    Label(Strings.fitPage, systemImage: "doc")
                }
                .accessibilityIdentifier("fit-page")
            }
            if regular, let tabs {
                Button(tabs.strip.layout.vertical ? TabText.switchHorizontalTabs : TabText.switchVerticalTabs, systemImage: tabs.strip.layout.vertical ? "rectangle.split.2x1" : "rectangle.split.1x2") {
                    tabs.setLayout(vertical: !tabs.strip.layout.vertical)
                }
                .accessibilityIdentifier("tab-layout-menu")
            }
        } label: {
            Label(Strings.more, systemImage: "ellipsis")
        }
        .accessibilityIdentifier("more")
        .menuOrder(.fixed)
    }
}

/// The iPad's tools in the top bar, labelled, the desktop's group by default (Highlight, Note,
/// Draw, Text box, Sign), and Image, Stamp and Scan pages to add with the system's toolbar
/// customisation. Not at
/// compact width, where the bar under the pages has them.
private struct ToolGroup: ViewModifier {
    let session: ReaderSession
    let regular: Bool
    let labels: Bool

    func body(content: Content) -> some View {
        if regular {
            content
                .toolbar(id: "tools") {
                    // While reading, the page tools step aside (the design's bar: Page, Aa, Search, ⋯); Text
                    // stays where the reader put it, to go back. A read-only document has no page tools.
                    if !session.readingText, session.isEditable {
                        ToolbarItem(id: "highlight", placement: .secondaryAction) {
                            tool(Strings.highlight, "highlighter", on: session.highlighting) { session.toggleHighlight() }
                                .accessibilityIdentifier("tool-highlight")
                        }
                        ToolbarItem(id: "note", placement: .secondaryAction) {
                            tool(Strings.note, "note.text", on: session.tool == .note) { session.place(.note) }
                        }
                        ToolbarItem(id: "draw", placement: .secondaryAction) {
                            tool(Strings.draw, "pencil.tip.crop.circle", on: session.drawing) { session.draw(!session.drawing) }
                                .accessibilityIdentifier("tool-draw")
                        }
                        ToolbarItem(id: "text-box", placement: .secondaryAction) {
                            tool(Strings.textBox, "character.textbox", on: session.tool == .textBox) { session.place(.textBox) }
                        }
                        ToolbarItem(id: "sign", placement: .secondaryAction) {
                            tool(Strings.sign, "signature") { session.sign() }
                        }
                        ToolbarItem(id: "stamps", placement: .secondaryAction) {
                            tool(Strings.stamps, "seal") { session.openStamps() }
                        }
                        ToolbarItem(id: "image", placement: .secondaryAction, showsByDefault: false) {
                            tool(Strings.image, "photo") { session.imagePicking = true }
                        }
                        ToolbarItem(id: "stamp", placement: .secondaryAction, showsByDefault: false) {
                            tool(Strings.watermark, "drop") { session.stamping = StampEntry() }
                        }
                    }
                    if !session.isReflowable {
                        ToolbarItem(id: "reading", placement: .secondaryAction, showsByDefault: false) {
                            Toggle(isOn: Binding(get: { session.readingText }, set: { session.setReadingText($0) })) {
                                HStack(spacing: 6) {
                                    Image(systemName: "doc.plaintext")
                                    if labels { Text(Strings.readingMode).lineLimit(1) }
                                }
                                .padding(.horizontal, labels ? 4 : 0)
                            }
                            .toggleStyle(.button)
                            .accessibilityLabel(Strings.readingMode)
                        }
                    }
                    if !session.readingText, session.isEditable {
                        ToolbarItem(id: "scan", placement: .secondaryAction, showsByDefault: false) {
                            tool(Strings.scanPages, "doc.viewfinder") { session.onScan?() }
                        }
                    }
                }
                .toolbarRole(.editor)
        } else {
            content
        }
    }

    /// A tool, its word beside its icon where they fit (a Label's title the bar would drop); on, in
    /// the theme's accent (DESIGN.md: the accent marks the active tool).
    @ViewBuilder
    private func tool(_ title: String, _ symbol: String, on: Bool = false, _ action: @escaping () -> Void) -> some View {
        let button = Button(action: action) {
            HStack(spacing: 6) {
                Image(systemName: symbol).symbolVariant(on ? .fill : .none)
                if labels { Text(title).lineLimit(1) }
            }
            .padding(.horizontal, labels ? 4 : 0)
        }
        .accessibilityLabel(title)
        .accessibilityAddTraits(on ? .isSelected : [])
        if on { button.accentInk() } else { button }
    }
}

/// Search: one field for the document's text and the app's commands, over the pages under the top
/// bar (the system's own field would sit under the pages on a phone). What's typed lists the
/// commands it matches, the desktop's (ReaderCommand); Return finds the text, and the bar under the
/// pages steps through what it found.
private struct SearchPanel: View {
    @Bindable var session: ReaderSession
    @Environment(\.colorScheme) private var scheme
    /// A panel came up over the pages (Aa's): the keyboard goes, or it would hide it.
    var covered = false
    /// The field's height, for the pages' room under it.
    var fieldHeight: (CGFloat) -> Void = { _ in }
    @FocusState private var focused: Bool

    var body: some View {
        VStack(spacing: 8) {
            HStack(spacing: 4) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.primary)
                    .accessibilityHidden(true)
                TextField(Strings.searchTextAndCommands, text: $session.query)
                    .focused($focused)
                    .submitLabel(.search)
                    .autocorrectionDisabled()
                    .onSubmit { session.runSearch() }
                    .accessibilityIdentifier("search-field")
                Button { session.searchShown = false } label: {
                    Image(systemName: "xmark").frame(width: 44, height: 44).contentShape(.rect)
                }
                .foregroundStyle(.primary)
                .accessibilityLabel(Strings.closeSearch)
            }
            .padding(.leading, 16)
            .padding(.trailing, 2)
            .surface(in: .capsule, interactive: true)
            .onGeometryChange(for: CGFloat.self, of: { $0.size.height }, action: fieldHeight)
            let found = focused ? session.commands(matching: session.query, appDark: scheme == .dark) : []
            if !found.isEmpty {
                VStack(alignment: .leading, spacing: 0) {
                    Text(Strings.commands)
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 6)
                        .accessibilityAddTraits(.isHeader)
                    ForEach(found) { c in
                        Button {
                            session.searchShown = false
                            c.run()
                        } label: {
                            Label(c.title, systemImage: c.symbol)
                                .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                                .padding(.horizontal, 12)
                                .contentShape(.rect)
                        }
                        .foregroundStyle(.primary)
                    }
                }
                .padding(.vertical, 6)
                .surface(in: .rect(cornerRadius: 22))
            }
        }
        .onAppear { focused = true }
        .onChange(of: covered) { if covered { focused = false } }
        // Page ⇄ text turned while it's open: the keyboard goes, as for Aa's panel, or it would hide
        // the text.
        .onChange(of: session.readingText) { focused = false }
    }
}

/// What the tool just turned on does, over the pages for a moment, its time draining along its foot
/// (held while a finger or VoiceOver is on it); it goes with a short fade.
private struct HintPill: View {
    let text: String
    let time: Countdown?
    let hold: (Bool) -> Void
    @State private var touched = false
    @AccessibilityFocusState private var focused: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Text(text)
            .font(.subheadline)
            .padding(.horizontal, 16)
            .frame(minHeight: 36)
            .overlay(alignment: .bottom) {
                if let c = time, !reduceMotion { Drain(life: c.life, paused: c.held) { c.remaining() } }
            }
            .surface(in: .capsule)
            .simultaneousGesture(DragGesture(minimumDistance: 0).onChanged { _ in touched = true }.onEnded { _ in touched = false })
            .accessibilityFocused($focused)
            .onChange(of: touched || focused) { _, on in hold(on) }
            .transition(.asymmetric(insertion: .identity, removal: .opacity))
            .accessibilityAddTraits(.isStaticText)
            .onAppear { UIAccessibility.post(notification: .announcement, argument: text) }
    }
}

/// The bar's title: the document's name over "Page 12 of 340", a view of its own so a page change
/// while scrolling re-evaluates it and not the whole screen.
private struct BarTitle: View {
    let session: ReaderSession
    let rename: () -> Void

    var body: some View {
        let page = Strings.pageOfCount(session.currentPage + 1, session.document.pageCount)
        Menu {
            Button(Strings.rename, systemImage: "pencil", action: rename)
        } label: {
            VStack(alignment: .leading, spacing: 0) {
                EditedTitle(session: session)
                // In the title's colour, smaller: .secondary went to 3.5:1 over a dark page, and Apple's
                // audit failed it dimmed.
                Text(page).font(.caption).monospacedDigit().lineLimit(1)
            }
            .foregroundStyle(.primary)
            // The menu's button is the one element: its words aren't read again.
            .accessibilityHidden(true)
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        // Read as the document's name (and Edited) and the page it's at, a heading; its menu is its
        // action. The bar grows its words only so far: a long press shows them large.
        .accessibilityLabel(EditedTitle.spoken(session))
        .accessibilityValue(page)
        .accessibilityAddTraits(.isHeader)
        .accessibilityIdentifier(session.editState.unsaved ? "title-edited" : "title")
        .accessibilityShowsLargeContentViewer { Text(session.title) }
    }
}

/// The document's name, with a dot after it while the person's edits aren't saved (Android's).
private struct EditedTitle: View {
    let session: ReaderSession

    var body: some View {
        HStack(spacing: 5) {
            Text(session.title).font(.headline).lineLimit(1).truncationMode(.middle)
            if session.editState.unsaved { Circle().frame(width: 7, height: 7).accessibilityLabel(Strings.edited) }
        }
    }

    static func spoken(_ session: ReaderSession) -> String { session.editState.unsaved ? "\(session.title), \(Strings.edited)" : session.title }
}

/// The title and the page line under the bar, for the phone at the accessibility text sizes (where
/// the bar drops its title for its buttons): grown only so far, shortened in its middle; a long
/// press shows the name large.
private struct ReaderTitle: View {
    let session: ReaderSession

    var body: some View {
        VStack(spacing: 0) {
            EditedTitle(session: session)
            Text(Strings.pageOfCount(session.currentPage + 1, session.document.pageCount))
                .font(.caption)
                .monospacedDigit()
                .lineLimit(1)
        }
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        .padding(.horizontal, 16)
        .padding(.vertical, 6)
        .surface(in: .capsule)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
        .accessibilityShowsLargeContentViewer { Text(session.title) }
    }
}

/// "3 of 27" with the previous and next hit, under the pages while a search shows. Its words and
/// buttons grow only so far (a long press shows the count large), so the count never crowds them.
private struct SearchBar: View {
    let session: ReaderSession

    var body: some View {
        HStack(spacing: 4) {
            // The replace row's chevron first, as the desktop's find bar, where the document can be edited.
            if session.isEditable {
                StepButton(label: Strings.replaceToggle, symbol: session.replaceShown ? "chevron.down" : "chevron.right") { session.replaceShown.toggle() }
                    .accessibilityIdentifier("replace-toggle")
            }
            Group {
                if let n = session.currentNumber {
                    // The hit's page beside it (the design's search decision): "3 of 27 · Page 7";
                    // the count alone where both don't fit.
                    ViewThatFits(in: .horizontal) {
                        Text(verbatim: Strings.matchCount(n, session.hitCount) + (session.currentHitRects.map { " · " + Strings.page($0.0 + 1) } ?? "")).lineLimit(1)
                        Text(verbatim: Strings.matchCount(n, session.hitCount)).lineLimit(1)
                    }
                } else if session.searching {
                    Text(verbatim: Strings.finding)
                } else {
                    Text(verbatim: Strings.noMatches)
                }
            }
            .monospacedDigit()
            .font(.subheadline)
            .padding(.leading, session.isEditable ? 0 : 16)
            .accessibilityIdentifier("search-count")
            .accessibilityAddTraits(.updatesFrequently)
            .accessibilityShowsLargeContentViewer()
            if session.hitCount > 0 {
                StepButton(label: Strings.previousMatch, symbol: "chevron.up") { session.step(-1) }
                StepButton(label: Strings.nextMatch, symbol: "chevron.down") { session.step(1) }
                StepButton(label: Strings.matches, symbol: "list.bullet") { session.resultsShown = true }
            }
        }
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        .frame(minHeight: 44)
        .padding(.leading, session.isEditable ? 4 : 0)
        .padding(.trailing, session.hitCount > 0 ? 4 : 16)
        // Taps anywhere on the bar stay on it; none fall through to the page (which hides the bars).
        .contentShape(.capsule)
        .surface(in: .capsule)
    }
}

/// The replace row, over the search bar while its chevron is open: the text matches become, and
/// once there's a match, Replace and Replace all at its trailing end, the app's bordered buttons as
/// capsules one inset in from the pill's edge (DESIGN.md: bars and pills). A running one keeps its
/// width, with a spinner.
private struct ReplaceBar: View {
    @Bindable var session: ReaderSession

    var body: some View {
        HStack(spacing: 4) {
            TextField(Strings.replaceWith, text: $session.replacement)
                .autocorrectionDisabled()
                .textInputAutocapitalization(.never)
                .submitLabel(.done)
                .padding(.leading, 12)
                .accessibilityIdentifier("replace-field")
            if session.hitCount > 0 {
                button(Strings.replaceMatch, all: false).accessibilityIdentifier("replace-one")
                button(Strings.replaceAll, all: true).accessibilityIdentifier("replace-all")
            }
        }
        .font(.subheadline)
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        // The search bar's height: items 36 high, 4 in.
        .frame(minHeight: 36)
        .padding(4)
        .contentShape(.capsule)
        .surface(in: .capsule)
        .padding(.horizontal, 16)
    }

    private func button(_ title: String, all: Bool) -> some View {
        let busy = session.replacing == all
        return Button { session.replace(all: all) } label: {
            Text(title).fontWeight(.medium).opacity(busy ? 0 : 1).overlay { if busy { ProgressView() } }
        }
        .buttonStyle(.bordered)
        .buttonBorderShape(.capsule)
        .tint(.primary)
    }
}

/// What a replace did, over the replace row: "Replaced 87 · 10 not replaced", close, and with
/// matches not replaced Show details (each reason once, its count and pages) and the warning's sign:
/// it stays until closed (DESIGN.md: an error stays until dismissed). With everything replaced it
/// goes after five seconds, a thin bar along its foot draining over them, held while a finger or
/// VoiceOver is on it, as Home's Undo pill (DESIGN.md: a pill that leaves on its own; under Reduce
/// Motion no bar, only the time). It appears whole.
private struct ReplaceNoticePill: View {
    let notice: ReaderSession.ReplaceNotice
    let session: ReaderSession
    private static let life: TimeInterval = 5
    @State private var left = life
    @State private var since = Date.now
    @State private var held = false
    @State private var detailsShown = false
    @AccessibilityFocusState private var onText: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var timed: Bool { notice.details.isEmpty }
    private var paused: Bool { held || onText || detailsShown }

    var body: some View {
        HStack(spacing: 4) {
            if !timed {
                Image(systemName: "exclamationmark.circle").foregroundStyle(Color(.danger)).padding(.leading, 8).accessibilityHidden(true)
            }
            Text(notice.title)
                .lineLimit(2)
                .padding(.leading, timed ? 12 : 4)
                .accessibilityFocused($onText)
            Spacer(minLength: 4)
            if !timed {
                Button(Strings.showDetails) { detailsShown = true }
                    .fontWeight(.semibold)
                    .buttonStyle(.bordered)
                    .buttonBorderShape(.capsule)
                    .tint(.primary)
                    .accessibilityIdentifier("replace-details")
            }
            // Drawn 36 as the pill's items are, taken 44 (out to the pill's edge) where it's tapped.
            Button { session.replaceNotice = nil } label: {
                Image(systemName: "xmark").frame(width: 36, height: 36).contentShape(Rectangle().inset(by: -4))
            }
            .foregroundStyle(.primary)
            .accessibilityLabel(Strings.close)
            .accessibilityIdentifier("replace-notice-close")
        }
        .font(.subheadline)
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        // The search bar's height: items 36 high, 4 in.
        .frame(minHeight: 36)
        .padding(4)
        .overlay(alignment: .bottom) {
            if timed, !reduceMotion {
                Drain(life: Self.life, paused: paused) { paused ? left : max(left - Date.now.timeIntervalSince(since), 0) }
            }
        }
        .contentShape(.capsule)
        .surface(in: .capsule)
        .padding(.horizontal, 16)
        .simultaneousGesture(DragGesture(minimumDistance: 0).onChanged { _ in held = true }.onEnded { _ in held = false })
        .accessibilityIdentifier("replace-notice")
        .sheet(isPresented: $detailsShown) { details }
        .onChange(of: paused) { _, now in
            if now { left = max(left - Date.now.timeIntervalSince(since), 0) } else { since = .now }
        }
        .task(id: paused) {
            guard timed, !paused else { return }
            try? await Task.sleep(for: .seconds(left))
            if !Task.isCancelled, session.replaceNotice?.id == notice.id { session.replaceNotice = nil }
        }
    }

    /// Why matches weren't replaced, a line a reason.
    private var details: some View {
        NavigationStack {
            List(notice.details, id: \.self) { Text($0) }
                .navigationTitle(notice.title)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button(Strings.done) { detailsShown = false } } }
        }
        .presentationDetents([.medium])
    }
}

/// A chevron with a whole 44-point square to tap, not just its glyph.
private struct StepButton: View {
    let label: String
    let symbol: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .frame(width: 44, height: 44)
                .contentShape(.rect)
        }
        // The count's colour, which the glass keeps legible over the page in both appearances (the
        // accent is near-white in dark, faint on a light pill over white paper).
        .foregroundStyle(.primary)
        .accessibilityLabel(label)
    }
}

/// A damaged file, repaired for viewing (the desktop's notice): Save a copy… keeps the repaired one;
/// Close puts the notice away for this time.
private struct RepairedBanner: View {
    let session: ReaderSession

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(Strings.repairedNotice(About.name))
                .font(.subheadline)
                .fixedSize(horizontal: false, vertical: true)
            // Side by side, or one above the other where they don't fit (a large text size).
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    Spacer()
                    repairedButtons(stacked: false)
                }
                VStack(spacing: 8) { repairedButtons(stacked: true) }
            }
        }
        .padding(16)
        .frame(maxWidth: 520)
        .surface(in: .rect(cornerRadius: 24))
        .accessibilityElement(children: .contain)
        .onAppear { UIAccessibility.post(notification: .announcement, argument: Strings.repairedNotice(About.name)) }
    }

    /// Side by side each on one line; stacked, each the card's width, its words wrapping.
    @ViewBuilder private func repairedButtons(stacked: Bool) -> some View {
        Button { session.repaired = false } label: {
            Text(Strings.close).lineLimit(stacked ? nil : 1).fixedSize(horizontal: false, vertical: stacked).frame(maxWidth: stacked ? .infinity : nil)
        }
        .buttonStyle(.glass)
        if session.isEditable {
            Button { session.repaired = false; session.saveCopy() } label: {
                Text(Strings.saveCopy).lineLimit(stacked ? nil : 1).fixedSize(horizontal: false, vertical: stacked).frame(maxWidth: stacked ? .infinity : nil).onPrimaryInk()
            }
            .buttonStyle(.glassProminent)
            .primaryTint()
        }
    }
}

/// A read-only non-PDF: said under the top bar, with Convert to PDF… when the format can be
/// converted; Close puts the notice away for this document.
private struct ReadOnlyBanner: View {
    let session: ReaderSession
    let dismiss: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(Strings.formatReadOnlyNotice(session.formatName))
                .font(.subheadline)
                .fixedSize(horizontal: false, vertical: true)
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    Spacer()
                    buttons(stacked: false)
                }
                VStack(spacing: 8) { buttons(stacked: true) }
            }
        }
        .padding(16)
        .frame(maxWidth: 520)
        .surface(in: .rect(cornerRadius: 24))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("read-only-notice")
        .onAppear { UIAccessibility.post(notification: .announcement, argument: Strings.formatReadOnlyNotice(session.formatName)) }
    }

    @ViewBuilder private func buttons(stacked: Bool) -> some View {
        Button(action: dismiss) {
            Text(Strings.close).lineLimit(stacked ? nil : 1).fixedSize(horizontal: false, vertical: stacked).frame(maxWidth: stacked ? .infinity : nil)
        }
        .buttonStyle(.glass)
        if session.canConvertToPdf {
            Button { session.convertToPdf() } label: {
                Text(Strings.convertToPdf).lineLimit(stacked ? nil : 1).fixedSize(horizontal: false, vertical: stacked).frame(maxWidth: stacked ? .infinity : nil).onPrimaryInk()
            }
            .buttonStyle(.glassProminent)
            .primaryTint()
            .accessibilityIdentifier("read-only-convert")
        }
    }
}

/// Over the reader after scanned pages went in: how many, and the way back (Undo takes them all out).
private struct AddedPill: View {
    let count: Int
    let undo: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            Text(Strings.pagesAdded(count)).monospacedDigit()
            Text("·").foregroundStyle(.secondary).accessibilityHidden(true)
            Button(Strings.undo, action: undo).fontWeight(.semibold).frame(minHeight: 44)
        }
        .font(.subheadline)
        .padding(.horizontal, 18)
        .frame(minHeight: 44)
        .surface(in: .capsule, interactive: true)
        .onAppear { UIAccessibility.post(notification: .announcement, argument: Strings.pagesAdded(count)) }
    }
}