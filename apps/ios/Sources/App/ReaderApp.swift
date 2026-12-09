import SwiftUI

@main
struct ReaderApp: App {
    @State private var library = Library()
    @State private var pdfs = PdfIndex()

    init() {
        Perf.appInit()
        Core.configure()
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
    @AppStorage(Appearance.key) private var appearance = 0
    @AppStorage(ThemeColor.key) private var themeColor: String?
    @Environment(\.scenePhase) private var phase

    init(library: Library, pdfs: PdfIndex, ref: Binding<DocumentRef?>) {
        self.library = library
        self.pdfs = pdfs
        _ref = ref
        _window = State(initialValue: WindowModel(library: library))
    }

    var body: some View {
        NavigationStack {
            HomeView(library: library, pdfs: pdfs, window: window)
                // One screen a session: a document opened in its place (a document link's file, a
                // copy reopened) gets its own pages, and the one it replaces closes.
                .navigationDestination(item: $window.session) { ReaderScreen(session: $0).id($0) }
                // A document that can't be opened: in its place, as one that opens would be.
                .navigationDestination(item: $window.failure) { f in CantOpenView(failure: f) { window.open(url: $0) } }
        }
        .background(Appearance(choice: appearance))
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
            window.sidebarWidth = sizeClass == .regular && sidebarShown ? DocumentSidebar.width + 1 : 0
        }
        .onAppear {
            guard !started else { return }
            started = true
            // A document asked for at launch (or handed over before this) wins over the one the window had.
            if let url = library.takeLaunchDocument() {
                window.open(url: url, page: 0, animated: false)
            } else if !window.openedExternal, let ref {
                window.open(entry: ref.entry, animated: false)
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
        .onChange(of: phase) { _, p in
            if p == .background { DispatchQueue.main.asyncAfter(deadline: .now() + 1) { Perf.memory("window-background") } }
        }
        // Outermost, so its sheets and covers have it too.
        .environment(\.themeColor, ThemeColor.from(themeColor))
    }
}