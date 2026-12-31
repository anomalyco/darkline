import SwiftUI

@main
struct ReaderApp: App {
    @State private var library = Library()
    @State private var pdfs = PdfIndex()

    init() {
        Perf.appInit()
        Core.configure()
        // Before any document opens: the format switches saved in Settings.
        Core.applySavedFormats()
        ThemeColor.watch()
        // Media files an earlier run wrote out, gone (off the main thread).
        MediaCache.sweep()
    }

    @State private var pruned = false

    var body: some Scene {
        // One document a window: the scene keeps which, so a window the system brings back (or
        // a new one opened for a recent document) shows it again.
        WindowGroup(for: DocumentRef.self) { $ref in
            WindowRoot(library: library, pdfs: pdfs, ref: $ref)
                .onAppear {
                    guard !pruned else { return }
                    pruned = true
                    library.pruneJournals()
                }
        }
        .commands { ReaderCommands() }
    }
}

/// Settings' Appearance on the window itself (System, Light, Dark), so its sheets and covers follow
/// and the first frame already has it.
struct Appearance: UIViewRepresentable {
    static let key = "appearance"
    let choice: Int

    func makeUIView(context: Context) -> Hook { Hook() }
    func updateUIView(_ v: Hook, context: Context) { v.style = [.unspecified, .light, .dark][min(max(choice, 0), 2)] }

    final class Hook: UIView {
        var style = UIUserInterfaceStyle.unspecified {
            didSet { window?.overrideUserInterfaceStyle = style }
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            window?.overrideUserInterfaceStyle = style
        }
    }
}

/// The reader over Home: the phone's one document, or the iPad's tabs.
private struct Reader: ViewModifier {
    @Bindable var window: WindowModel

    func body(content: Content) -> some View {
        if let tabs = window.tabs {
            content.navigationDestination(isPresented: Binding(get: { tabs.shown }, set: { tabs.shown = $0 })) { TabbedReader(tabs: tabs, window: window) }
        } else {
            // One screen a session: a document opened in its place (a document link's file, a copy
            // reopened) gets its own pages, and the one it replaces closes.
            content.navigationDestination(item: $window.session) { ReaderScreen(session: $0).id($0) }
        }
    }
}

/// The window's scene, once the window has one.
private struct SceneHook: UIViewRepresentable {
    let found: (UIWindowScene) -> Void

    func makeUIView(context: Context) -> Hook { Hook(found: found) }
    func updateUIView(_ v: Hook, context: Context) {}

    final class Hook: UIView {
        let found: (UIWindowScene) -> Void

        init(found: @escaping (UIWindowScene) -> Void) {
            self.found = found
            super.init(frame: .zero)
        }

        required init?(coder: NSCoder) { fatalError() }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if let s = window?.windowScene { found(s) }
        }
    }
}

/// What a window has open: a recent document's entry.
struct DocumentRef: Codable, Hashable {
    var entry: UUID
}

/// One window: the documents list, and the document open in it.
struct WindowRoot: View {
    let library: Library
    let pdfs: PdfIndex
    @Binding var ref: DocumentRef?
    @State private var window: WindowModel
    @State private var started = false
    @Environment(\.displayScale) private var displayScale
    @Environment(\.horizontalSizeClass) private var sizeClass
    @SceneStorage("sidebar") private var sidebarShown = true
    @SceneStorage(DocumentSidebar.widthKey) private var sidebarAsked = Double(DocumentSidebar.width)
    /// The iPad's tabs, as the core's model saves them.
    @SceneStorage("tabs") private var savedTabs: Data?
    @AppStorage(Appearance.key) private var appearance = 0
    @AppStorage(ThemeColor.key) private var themeColor: String?
    @Environment(\.scenePhase) private var phase

    init(library: Library, pdfs: PdfIndex, ref: Binding<DocumentRef?>) {
        self.library = library
        self.pdfs = pdfs
        _ref = ref
        _window = State(initialValue: WindowModel(library: library))
    }

    /// What the iPad's sidebar (and its line) takes from a document's pages, a window `screen` wide.
    private func sidebarRoom(screen: CGFloat) -> CGFloat {
        sizeClass == .regular && sidebarShown ? DocumentSidebar.width(sidebarAsked, screen: screen) + 1 : 0
    }

    var body: some View {
        NavigationStack {
            HomeView(library: library, pdfs: pdfs, window: window)
                .modifier(Reader(window: window))
                // A document that can't be opened: in its place, as one that opens would be.
                .navigationDestination(item: $window.failure) { f in CantOpenView(failure: f) { window.open(url: $0) } }
        }
        .background(Appearance(choice: appearance))
        .background { if let tabs = window.tabs { SceneHook { tabs.scene = $0 } } }
        .sheet(item: $window.prompt) { PasswordSheet(prompt: $0, window: window) }
        .fullScreenCover(item: $window.scan) { ScanScreen(model: $0) }
        .alert(Strings.scanWriteFailed, isPresented: $window.scanFailed) { Button(Strings.ok) {} }
        // Files, the share sheet's "Open in", and other apps hand documents over here.
        .onOpenURL { window.openExternal(url: $0) }
        // The pages fill the window, under its bars too.
        .onGeometryChange(for: CGSize.self) { g in
            CGSize(width: g.size.width + g.safeAreaInsets.leading + g.safeAreaInsets.trailing, height: g.size.height + g.safeAreaInsets.top + g.safeAreaInsets.bottom)
        } action: { size in
            window.viewSize = size
            window.displayScale = displayScale
            window.sidebarWidth = sidebarRoom(screen: size.width)
        }
        .onChange(of: sidebarAsked) { window.sidebarWidth = sidebarRoom(screen: window.viewSize.width) }
        .onAppear {
            guard !started else { return }
            started = true
            let launch = library.takeLaunchDocuments()
            if let tabs = window.tabs {
                tabs.persist = { savedTabs = $0 }
                // Documents asked for at launch (measuring, the smoke tests) open in tabs of their own.
                if launch.isEmpty { tabs.restore(savedTabs) }
            }
            // A document asked for at launch (or handed over before this) wins over the one the window had.
            if !launch.isEmpty {
                window.open(urls: launch)
            } else if !window.openedExternal, let ref {
                // The iPad's tabs come back as they were (at Home, kept, when the window was left there).
                if let tabs = window.tabs, !tabs.isEmpty { tabs.start() } else { window.open(entry: ref.entry, animated: false) }
            }
            #if DEBUG
            // The device checks (no UI test runner there): the scanner, as Scan a document opens it, once
            // Home's first look at the drafts is done (it lets go of drafts with no page, a new scan's too).
            if ProcessInfo.processInfo.arguments.contains("-ScanOnLaunch") {
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { window.scan(ScanTarget()) }
            }
            #endif
        }
        .onChange(of: window.session?.entry) { _, entry in ref = entry.map { DocumentRef(entry: $0) } }
        // The iPad's window remembers whether its reader showed (its tabs are saved on their own).
        .onChange(of: window.tabs?.shown) { _, shown in ref = shown == true ? window.tabs?.activeEntry.map { DocumentRef(entry: $0) } : nil }
        .onChange(of: phase) { _, p in
            guard p == .background else { return }
            window.tabs?.backgrounded()
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { Perf.memory("window-background") }
        }
        // Outermost, so its sheets and covers have it too.
        .environment(\.themeColor, ThemeColor.from(themeColor))
    }
}