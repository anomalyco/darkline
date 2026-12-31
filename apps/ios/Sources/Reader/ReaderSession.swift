import ReaderFFI
import SwiftUI
import UIKit

/// One open document on screen: where the reader is, the bars, the outline and the search. The
/// page surface (`ReaderController`) reads and drives it; SwiftUI draws the chrome from it.
@MainActor
@Observable
final class ReaderSession: Hashable, Identifiable {
    nonisolated static func == (a: ReaderSession, b: ReaderSession) -> Bool { a === b }
    nonisolated func hash(into h: inout Hasher) { h.combine(ObjectIdentifier(self)) }

    /// The document: as opened, then as edited once pages move (its text, links and pages).
    private(set) var document: PdfDocument
    /// The reader menu overrides Settings for this open document only.
    var pageThemeOverride: PagePreset?
    /// The document the pages render from: the one opened, then as edited.
    @ObservationIgnored private(set) var pagesDocument: PdfDocument
    /// Each page's revision: an edit that redraws a page moves it on (its old images go as the new
    /// ones arrive).
    @ObservationIgnored private var revisions: [Int: Int] = [:]
    /// Each page's `annotationsRevision(of:)`.
    @ObservationIgnored private var annotationRevisions: [Int: Int] = [:]
    /// Its editing session (none for a document that isn't the core's).
    @ObservationIgnored let editing: Editing?
    private(set) var editState = DocumentEdit.State() {
        didSet { if editState.unsaved != oldValue.unsaved { onEdited?(editState.unsaved) } }
    }
    /// The iPad's tab hears whether its edits are saved (its dot), where its pages settle (its
    /// place, saved with the tabs), and ⌃Tab from the pages (the next tab, or by -1 the previous).
    @ObservationIgnored var onEdited: ((Bool) -> Void)?
    @ObservationIgnored var onSettled: (() -> Void)?
    @ObservationIgnored var onStepTab: ((Int) -> Void)?
    /// ⌘+ and ⌘− while reading: the text a step larger or smaller (Aa's size), for the screen to apply.
    struct SizeNudge: Equatable { var id = 0; var by = 0 }
    var readingSizeNudge = SizeNudge()
    func nudgeReadingSize(_ by: Int) { readingSizeNudge = SizeNudge(id: readingSizeNudge.id + 1, by: by) }

    /// The file was damaged and repaired for viewing (the file on disk unchanged): the notice shows.
    var repaired = false
    /// The read-only notice was put away for this document (kept as long as its tab).
    var readOnlyDismissed = false
    /// The colour each tool's new marks take, its own (the last picked stays): to begin with,
    /// legible on white paper: red ink and shapes, yellow notes, black text boxes; and text marks
    /// (from the selection's menu) yellow.
    var colours: [MarkupTool: Palette.Markup] = [.ink: .red, .rectangle: .red, .arrow: .red, .note: .yellow, .textBox: .black]
    var marksColour = Palette.Markup.yellow

    /// The colour of the tool in hand (Draw's while reading: the Pencil draws with it).
    var toolColour: Palette.Markup {
        get { colours[tool ?? drawTool] ?? .red }
        set { colours[tool ?? drawTool] = newValue }
    }
    /// What a drag or a tap on the pages makes: Draw's tool while drawing (the pill shows, the only
    /// mode), or Add's note or text box until the next tap places it; none while reading.
    var tool: MarkupTool? {
        didSet { if tool != oldValue { surface?.markupChanged() } }
    }
    /// Draw's tool, the one last picked in the pill (the Pencil draws with it while reading).
    var drawTool = MarkupTool.ink
    /// Drawing: the pill shows in the bar's place.
    var drawing: Bool { tool?.isDrawing ?? false }
    /// Highlight is on: a drag across text highlights it (two fingers scroll).
    var highlighting = false {
        didSet { if highlighting != oldValue { surface?.markupChanged() } }
    }
    /// The help shown for a moment over the pages as a tool comes on.
    private(set) var hint: String?
    /// The hint's time, drained along its foot.
    private(set) var hintTime: Countdown?
    @ObservationIgnored private var hintShown = 0

    /// Draw on (the pill), or off.
    func draw(_ on: Bool) {
        if on { setReadingText(false) }
        highlighting = false
        tool = on ? drawTool : nil
    }

    /// Draw's tool picked in the pill.
    func drawWith(_ t: MarkupTool) {
        drawTool = t
        tool = t
    }

    /// Highlight on or off; with text selected, it's highlighted instead.
    func toggleHighlight() {
        setReadingText(false)
        if surface?.markSelection(.highlight) == true { return }
        tool = nil
        highlighting.toggle()
        if highlighting { show(hint: Strings.highlightHint) }
    }

    /// Add's note or text box: the next tap places it.
    func place(_ t: MarkupTool) {
        setReadingText(false)
        highlighting = false
        tool = t
        show(hint: t == .note ? Strings.noteHint : Strings.textBoxHint)
    }

    /// Shows `hint` at once, for a couple of seconds (longer while a finger or VoiceOver is on it),
    /// its time draining along its foot. Hints and confirmations only: an error is `fail`'s.
    func show(hint h: String) {
        hint = h
        hintShown += 1
        hintTime = Countdown(2.4)
        expireHint(hintShown, after: 2.4)
    }

    /// A finger or VoiceOver on the hint (`on`) or off it: its time held till then.
    func holdHint(_ on: Bool) {
        hintTime?.hold(on)
    }

    private func expireHint(_ shown: Int, after delay: TimeInterval) {
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self, self.hintShown == shown, let t = self.hintTime else { return }
            let left = t.remaining()
            if left > 0 { return self.expireHint(shown, after: t.held ? 0.25 : left) }
            self.hintTime = nil
            withAnimation(.easeOut(duration: 0.2)) { self.hint = nil }
        }
    }

    /// The signatures, for the page in view.
    func sign() {
        setReadingText(false)
        endTools()
        signing = SignTarget(page: currentPage, rect: nil)
    }

    // MARK: Reading mode

    /// Reading mode: the text flowed (FlowController) over the pages. Remembered per document (it
    /// reopens in the mode it was left in), by its recent-documents entry.
    private(set) var readingText = false
    /// Whether this is a reflowable document (a book): its text options (Aa) replace reading mode.
    var isReflowable: Bool { (document as? FfiDocument)?.isReflowable ?? false }
    /// The book's text options (Aa), kept between launches under `book.*` and applied to every
    /// reflowable document.
    var bookStyle = BookTextStyle.saved
    /// The flow on screen, while reading mode is.
    @ObservationIgnored weak var flow: FlowController?
    /// Where the flow begins: the page and point (page points) the pages showed.
    @ObservationIgnored var flowStart: (page: Int, y: CGFloat)?
    /// The flow marks its place as it shows (switched to from the pages, not reopened).
    @ObservationIgnored var markFlowPlace = false
    @ObservationIgnored private var switchedAt: CFTimeInterval = 0
    /// The headings found for Contents (a document without an outline), kept for the session.
    @ObservationIgnored private(set) lazy var headings = FlowHeadings()
    private static let readingKey = "reading-text-documents"

    private func remembersText() -> Bool {
        (UserDefaults.standard.stringArray(forKey: Self.readingKey) ?? []).contains(entry.uuidString)
    }

    /// `entry` opens in its pages next time, not in reading mode.
    static func forgetReading(_ entry: UUID) {
        let all = UserDefaults.standard.stringArray(forKey: readingKey) ?? []
        if all.contains(entry.uuidString) { UserDefaults.standard.set(all.filter { $0 != entry.uuidString }, forKey: readingKey) }
    }

    /// Page ⇄ text: into reading mode at the paragraph the pages show; back to the pages at the
    /// one the flow shows.
    func setReadingText(_ on: Bool) {
        guard !isReflowable, on != readingText else { return }
        if on {
            endTools()
            endTyping()
            flowStart = surface?.readingPosition.map { p in
                // The view's top at a page's foot or in the gap below it (a page shown from its top
                // leaves the page above's last point there) is the next page's top.
                sizes.indices.contains(p.page + 1) && CGFloat(p.offset) > sizes[p.page].height - 4 ? (p.page + 1, 0) : (p.page, CGFloat(p.offset))
            }
            switchedAt = CACurrentMediaTime()
            markFlowPlace = true
        } else if let p = flow?.pagePlace() {
            surface?.show(page: p.page, point: p.point)
            if let m = flow?.pageMark() { surface?.markPlace(page: m.page, rect: m.rect) }
        }
        var t = Transaction()
        t.disablesAnimations = true
        withTransaction(t) { readingText = on }
        var all = Set(UserDefaults.standard.stringArray(forKey: Self.readingKey) ?? [])
        if on { all.insert(entry.uuidString) } else { all.remove(entry.uuidString) }
        UserDefaults.standard.set(Array(all), forKey: Self.readingKey)
    }

    /// Back to the pages at page `page`, `point` at the top (a figure or table opened there).
    func showPage(_ page: Int, point: CGPoint) {
        guard readingText else { return }
        var t = Transaction()
        t.disablesAnimations = true
        withTransaction(t) { readingText = false }
        surface?.show(page: page, point: point)
        var all = Set(UserDefaults.standard.stringArray(forKey: Self.readingKey) ?? [])
        all.remove(entry.uuidString)
        UserDefaults.standard.set(Array(all), forKey: Self.readingKey)
    }

    /// The flow's first window is on screen, at page `page`.
    func flowShown(_ page: Int) {
        currentPage = page
        if switchedAt > 0 {
            Perf.report("reading switch-ms=\(String(format: "%.1f", (CACurrentMediaTime() - switchedAt) * 1000))")
            switchedAt = 0
        }
    }

    /// Asks which page to go to.
    var goToShown = false
    /// Add ▸ Image: Photos' picker shows.
    var imagePicking = false

    /// A picture put on the page in view, in its middle, at most half the page's size, then picked
    /// to move. Drawn again upright first, off the main thread: the core takes PNG and JPEG, and a
    /// photo may be HEIC or turned by its metadata (PNG when it has transparency, else JPEG), its
    /// longer side at most 2048 pixels.
    func addImage(_ data: Data) {
        let page = currentPage
        guard sizes.indices.contains(page) else { return }
        let pageSize = sizes[page]
        DispatchQueue.global(qos: .userInitiated).async {
            guard let image = UIImage(data: data), image.size.width > 0, image.size.height > 0 else { return }
            let scale = min(1, 2048 / max(image.size.width, image.size.height))
            let px = CGSize(width: (image.size.width * scale).rounded(), height: (image.size.height * scale).rounded())
            let format = UIGraphicsImageRendererFormat()
            format.scale = 1
            let alpha = image.cgImage.map { ![.none, .noneSkipFirst, .noneSkipLast].contains($0.alphaInfo) } ?? false
            format.opaque = !alpha
            let upright = UIGraphicsImageRenderer(size: px, format: format).image { _ in image.draw(in: CGRect(origin: .zero, size: px)) }
            guard let bytes = alpha ? upright.pngData() : upright.jpegData(compressionQuality: 0.9) else { return }
            let fit = min(pageSize.width * 0.5 / px.width, pageSize.height * 0.5 / px.height)
            let w = px.width * fit, h = px.height * fit
            let rect = CGRect(x: (pageSize.width - w) / 2, y: (pageSize.height - h) / 2, width: w, height: h)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self.edit({ try $0.addImage(page: page, in: rect, data: bytes) }) { r in
                        if case .success = r { self.surface?.pickNewestImage(page: page) }
                    }
                }
            }
        }
    }

    /// Back to reading: Draw, a placing and Highlight off.
    func endTools() {
        tool = nil
        highlighting = false
        hint = nil
    }
    /// A note's or text box's text being typed (a new one, or one being changed).
    var textEntry: TextEntry?
    /// The text box typed in place (TextBoxEditor's), for its bar; and a new box's size, the last picked.
    var textBox: TextBoxState?
    var textBoxSize: CGFloat = 12
    /// A line of the page's text being changed in place (Edit text), its bar under the pages.
    var textEdit: TextEditEntry?
    /// What the paragraph just changed offers: how far up closing the space it left would bring
    /// the text below (page points; nil: nothing). Any other edit ends it.
    var closeUp: CGFloat?
    /// A save just appended to a signed file whose text was changed: the old text stays in it, said.
    var keptText = false

    /// Close up the space the paragraph just changed left, as it offered.
    func closeUpNow() {
        guard closeUp != nil else { return }
        edit({ try $0.closeUp() })
    }

    // Forms: each page's fields as filled now, read off the main thread as pages show (once the
    // first page is in), again after a change redraws the page.
    @ObservationIgnored private var fieldsByPage: [Int: [DocumentEdit.Field]] = [:]
    @ObservationIgnored private var fieldsLoading: Set<Int> = []
    /// The document's certification level (0: none), read as last time's edits come back.
    private(set) var certification = 0
    /// A field was touched in a certified document: the pill says what filling does to it.
    private(set) var certifiedNotice = false
    /// Fields read so far (the bar's previous and next follow as more are).
    private(set) var fieldsRead = 0
    /// The text field being typed in, and the choice field whose options show.
    var typing: FieldEntry?
    var choosing: FieldEntry?
    /// Where a signature goes next: a signature field's rectangle, or the middle of a page.
    var signing: SignTarget?
    /// A save that didn't go through: the file can't be changed where it is, or writing it failed.
    var saveFailure: SaveFailure?
    /// The file changed since the unsaved edits were made: what's done with them, asked; or it's
    /// gone, and saving goes to a new file (`FileFit.swift`). A copy of them made for the person to
    /// put somewhere.
    var fileAsk: FileAsk?
    var fileGone = false
    var fitCopy: URL?
    /// An action that failed, in the error pill above the dock till it's closed or its fix works.
    var actionError: ActionError?

    /// Says that an action failed, in the error pill (it stays; ErrorPill): `title` "Couldn't
    /// <verb> <noun>", what to do, and its fix (`retry`, as Try again; without one, `error`'s
    /// words from the core, or `detail`, behind Show details).
    func fail(_ title: String, about: String? = Strings.asItWas, error: Error? = nil, detail: String? = nil, retry: (@MainActor () -> Void)? = nil) {
        let detail = detail ?? (error as? DocumentEdit.Failure)?.detail ?? error.map { ($0 as NSError).localizedDescription }
        var e = ActionError(title: title, about: about, detail: detail)
        if let retry {
            let id = e.id
            e.fix = ActionError.Fix(title: Strings.tryAgain) { [weak self] in
                // The pill goes as its fix starts; it comes back if the fix fails too.
                if self?.actionError?.id == id { self?.actionError = nil }
                retry()
            }
        }
        actionError = e
        Feedback.notify(.warning)
    }

    /// The pages changed by `change` (a page command), one step to undo; a failure said in the
    /// error pill, the document as it was. `then` hears of a success.
    private func editPages(_ change: @escaping @Sendable (DocumentEdit) throws -> DocumentEdit.Change, then: (@MainActor () -> Void)? = nil) {
        edit(change) { [weak self] r in
            switch r {
            case .success: then?()
            case .failure(is RestoredFirst): break
            case let .failure(e): self?.fail(Strings.couldntChangePages, error: e)
            }
        }
    }
    /// A copy written with the edits, for the reader to put somewhere.
    var copyToPlace: URL?
    /// The temporary folder `copyToPlace` is written in.
    @ObservationIgnored private var copyStaging: URL?
    /// Where the copy was put: opened there, the window replaces this document by it, discarding
    /// this one's edits (they're in the copy) only then.
    @ObservationIgnored private(set) var placedCopy: URL?
    /// Reduce file size's sheet, while it's open.
    var reducing: ReduceModel?
    /// Opens another file in this window (a copy just placed).
    @ObservationIgnored var onReopen: ((URL) -> Void)?
    /// Opens the camera scanner for pages after the one in view.
    /// Scanned pages just put in: how many (the pill, with Undo), till it goes.
    var added: Int?
    /// What waits for the document's next successful save (a scan's draft let go of).
    @ObservationIgnored private var afterSave: [@MainActor () -> Void] = []

    func whenSaved(_ f: @escaping @MainActor () -> Void) { afterSave.append(f) }

    private func saved() {
        let fs = afterSave
        afterSave = []
        fs.forEach { $0() }
    }
    @ObservationIgnored var onScan: (() -> Void)?
    /// Renamed (Rename…): where the file is now, and its name, for its recent entry.
    @ObservationIgnored var onRenamed: ((URL, String) -> Void)?

    /// The sessions open in the app's windows, by entry: Rename… on a recent that's open goes through
    /// its session.
    private static let live = NSMapTable<NSUUID, ReaderSession>.strongToWeakObjects()
    static func open(_ entry: UUID) -> ReaderSession? { live.object(forKey: entry as NSUUID) }

    struct SaveFailure: Identifiable {
        let id = UUID()
        let readOnly: Bool
    }

    /// Each page's size: the document's first answer, then every page read exactly.
    private(set) var sizes: [CGSize]
    /// The pages' renders and kept images; it lives as long as the session (`close` ends it).
    let store: TileStore
    /// Its recent-documents entry, which the window keeps to reopen it.
    let entry: UUID
    /// Where its file is, and its name (Rename… changes both).
    private(set) var url: URL
    private(set) var name: String
    let opened: ContinuousClock.Instant
    var currentPage: Int {
        didSet { if currentPage != oldValue { scripts.pageChanged(currentPage) } }
    }
    /// The document's scripts (its PDF JavaScript): nothing made or run for a document without them.
    @ObservationIgnored private(set) lazy var scripts = DocumentScripts(session: self)
    var chromeHidden = false
    var outline: [OutlineItem] = []
    /// The document declares layers: the Layers tab shows.
    let hasLayers: Bool
    /// Whether the open document contains any playable audio or video (computed once at open).
    private(set) var hasMedia: Bool
    /// The Layers tab's rows and state, read again on every change (nil: no layers).
    private(set) var layerSnapshot: LayerSnapshot?
    /// Moves on with every change to the layers: the panel's, a link's, a bookmark's, a script's.
    private(set) var layerGeneration: UInt64 = 0

    /// The search field shows (the toolbar's search, ⌘F).
    var searchShown = false {
        didSet { if !searchShown, oldValue { clearSearch() } }
    }
    var query = "" {
        didSet { if query != oldValue { replaceNotice = nil } }
    }
    /// The replace row shows over the search bar (its chevron, ⌘⌥F), for the session.
    var replaceShown = false
    /// The text matches become.
    var replacement = ""
    /// A replace running: of every match (true) or the current one (false).
    private(set) var replacing: Bool?
    /// What the last replace did, over the bars until it goes (`ReplaceNotice`).
    var replaceNotice: ReplaceNotice?
    private(set) var results: [SearchPage] = []
    /// Where each page with hits is in `results`, and how many hits there are in all.
    @ObservationIgnored private var resultIndex: [Int: Int] = [:]
    private(set) var hitCount = 0
    private(set) var searching = false
    /// A search has run for the query shown (so "No matches" means something).
    private(set) var searched = false
    /// The current hit: its page's place in `results` and the hit's on that page.
    private(set) var current: (result: Int, hit: Int)?

    @ObservationIgnored weak var surface: ReaderController?
    /// The pages' video and sound playing (nothing made until a clip's Play).
    let media: MediaPlayback
    @ObservationIgnored private var searchCancel: Cancel?
    /// Where the reader opened it: the page point under the top bar on the first page shown, and the
    /// zoom (1: fit; the iPad's tabs keep it).
    @ObservationIgnored private(set) var startOffset: Double?
    @ObservationIgnored private(set) var startZoom: Double?
    @ObservationIgnored private let onPosition: (Int, Double?, Int) -> Void
    @ObservationIgnored private let onClose: () -> Void

    /// `editor`: its editing session, begun from its journal (its file gone: `DocumentEdit(journal:)`).
    init(document: PdfDocument, password: [UInt8]? = nil, editor: DocumentEdit? = nil, store: TileStore, entry: UUID, url: URL, name: String, page: Int, offset: Double? = nil, zoom: Double? = nil, opened: ContinuousClock.Instant, onPosition: @escaping (Int, Double?, Int) -> Void, onClose: @escaping () -> Void) {
        self.document = document
        pagesDocument = document
        hasLayers = document.hasLayers
        hasMedia = document.hasMedia
        if hasLayers {
            layerSnapshot = document.layers()
            layerGeneration = document.layerGeneration
        }
        // A read-only format has no edits and needs no journal: never begin an editing session for it.
        if document.isEditable, let ffi = document as? FfiDocument {
            editing = Editing(document: ffi, url: url, key: entry.uuidString, password: password, begun: editor)
        } else {
            editing = nil
        }
        self.store = store
        sizes = document.pageSizes
        self.entry = entry
        self.url = url
        self.name = name
        self.opened = opened
        currentPage = min(max(page, 0), document.pageCount - 1)
        self.onPosition = onPosition
        startOffset = offset
        startZoom = zoom
        self.onClose = onClose
        media = MediaPlayback(entry: entry)
        // A reflowable book lays out with its text options (Aa), never PDF reading mode.
        readingText = remembersText() && (document as? FfiDocument)?.isReflowable != true
        if readingText { flowStart = (currentPage, CGFloat(offset ?? 0)) }
        Self.live.setObject(self, forKey: entry as NSUUID)
        media.document = { [weak self] in self?.pagesDocument }
        // In case the first page has nothing sharp to wait for.
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in self?.firstPageShown() }
    }

    @ObservationIgnored private var restStarted = false
    /// The first page is in: what isn't for it can be made now (the More menu's contents).
    private(set) var firstPageIn = false

    /// The first page is sharp: the work that would have competed with it starts (the outline,
    /// and a long document's exact page sizes, which re-lay the pages out if any differ).
    func firstPageShown() {
        guard !restStarted else { return }
        restStarted = true
        firstPageIn = true
        findFolderName()
        restoreEdits()
        repaired = ((document as? FfiDocument)?.repairs ?? 0) > 0
        presentOffered = document.isFullScreen
        scripts.firstPageIn(document)
        if isReflowable { startBookLayout() }
        let doc = document
        DispatchQueue.global(qos: .utility).async {
            let o = doc.outline()
            // Read from the document as it opened: an edit that moved pages meanwhile made another
            // the one shown (its own outline and sizes come with it), so these are dropped.
            DispatchQueue.main.async { MainActor.assumeIsolated { if self.document === doc { self.outline = o } } }
            if let exact = doc.exactPageSizes() {
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        guard self.document === doc, exact != self.sizes, exact.count == self.sizes.count else { return }
                        self.sizes = exact
                        self.surface?.sizesChanged()
                    }
                }
            }
        }
    }

    var title: String { document.title ?? name }
    /// Whether this document can be edited, annotated or signed.
    var isEditable: Bool { document.isEditable && editing != nil }
    /// Whether a read-only document can be converted to an editable PDF copy.
    var canConvertToPdf: Bool { document.canConvertToPdf }
    /// Whether this is a PDF (printing it as it is needs no conversion).
    var isPdf: Bool { document.isPdf }
    /// Its format as its reader names it.
    var formatName: String { document.formatName }

    /// The folder the document is in, by the name Files gives it (the app's own folder by the app's):
    /// asking the file system for it waits for the first page.
    private(set) var folderName: String?

    private func findFolderName() {
        let url = self.url
        DispatchQueue.global(qos: .utility).async {
            let parent = url.deletingLastPathComponent()
            let name = parent.standardizedFileURL == URL.documentsDirectory.standardizedFileURL
                ? Bundle.main.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String ?? parent.lastPathComponent
                : (try? parent.resourceValues(forKeys: [.localizedNameKey]))?.localizedName ?? parent.lastPathComponent
            DispatchQueue.main.async { MainActor.assumeIsolated { self.folderName = name } }
        }
    }

    /// Files can show where it is: not a copy another app handed over (in this app's inbox or
    /// temporary folder, which Files doesn't list).
    var revealable: Bool {
        let p = url.standardizedFileURL.path
        return !p.hasPrefix(URL.temporaryDirectory.standardizedFileURL.path) && !p.contains("/Inbox/")
    }

    /// Copies the text of the page in view as it is now (edited text included), read off the main thread.
    func copyPageText() {
        let doc = pagesDocument, page = currentPage
        DispatchQueue.global(qos: .userInitiated).async {
            let text = doc.text(page: page).all
            guard !text.isEmpty else { return }
            DispatchQueue.main.async { UIPasteboard.general.string = text }
        }
    }

    /// The system's print panel for the document's own file (its bytes as they are: nothing
    /// redrawn or re-encoded). A non-PDF is converted to a PDF copy first: the print panel only
    /// takes PDFs.
    func print() {
        guard document.isPdf else { return printConverted() }
        // A scripted document: what's typed goes in, its Will Print scripts run, and the job is
        // its print copy (form values drawn, no form or scripts left), then Did Print.
        guard scripts.runs, let editing else { return present(print: url) }
        endTyping()
        scripts.willPrint { [weak self] in
            guard let self else { return }
            let spool = URL.temporaryDirectory.appending(path: "print-\(UUID().uuidString)").appending(path: "\(self.name).pdf")
            editing.run({ e in
                try FileManager.default.createDirectory(at: spool.deletingLastPathComponent(), withIntermediateDirectories: true)
                try e.printCopy(to: spool)
            }) { [weak self] r in
                guard let self else { return }
                if case let .failure(e) = r { DebugLog.write("print copy failed, printing the file: \(e)") }
                let ok = (try? r.get()) != nil
                self.present(print: ok ? spool : self.url) { [weak self] in
                    if ok { try? FileManager.default.removeItem(at: spool.deletingLastPathComponent()) }
                    self?.scripts.didPrint()
                }
            }
        }
    }

    /// Prints a non-PDF by converting it to a temporary PDF copy, then removing the copy once
    /// the print panel closes.
    private func printConverted() {
        guard document.canConvertToPdf, let ffi = document as? FfiDocument else { return }
        let name = self.name
        let spool = URL.temporaryDirectory.appending(path: "print-\(UUID().uuidString)").appending(path: "\(name).pdf")
        let cancel = Cancel()
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            try? FileManager.default.createDirectory(at: spool.deletingLastPathComponent(), withIntermediateDirectories: true)
            let (status, _, _) = ffi.export(format: UInt32(READER_EXPORT_PDF), to: spool, cancel: cancel)
            DispatchQueue.main.async { [weak self] in
                MainActor.assumeIsolated {
                    guard let self else {
                        try? FileManager.default.removeItem(at: spool.deletingLastPathComponent())
                        return
                    }
                    guard status == READER_STATUS_OK else {
                        try? FileManager.default.removeItem(at: spool.deletingLastPathComponent())
                        self.fail(Strings.convertToPdfFailed, about: nil) { [weak self] in self?.print() }
                        return
                    }
                    self.present(print: spool) {
                        try? FileManager.default.removeItem(at: spool.deletingLastPathComponent())
                    }
                }
            }
        }
    }

    private func present(print file: URL, closed: (@MainActor () -> Void)? = nil) {
        let info = UIPrintInfo(dictionary: nil)
        info.jobName = name
        info.outputType = .general
        let p = UIPrintInteractionController.shared
        p.printInfo = info
        p.printingItem = file
        p.present(animated: true) { _, _, _ in MainActor.assumeIsolated { closed?() } }
    }

    /// Opens Files at the document's folder (the file's own path would open the file in Files).
    func revealInFiles() { Self.reveal(url) }

    /// Opens Files at `url`'s folder.
    static func reveal(_ url: URL) {
        guard let path = url.deletingLastPathComponent().standardizedFileURL.path.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed),
              let files = URL(string: "shareddocuments://" + path) else { return }
        UIApplication.shared.open(files)
    }

    /// The file renamed `newName` where it is (Rename…), the document staying open as it is: its
    /// saves go by the new name (the core told), its recent entry follows. `done`: whether it was
    /// (not where the file can't be changed, or its provider refuses).
    func rename(to newName: String, done: @escaping @MainActor (Bool) -> Void) {
        let target = FileName.target(url, newName)
        guard target != url else { return done(true) }
        // A read-only document has no editing session to move its file: move it directly.
        guard let editing else {
            do {
                try FileName.move(url, to: target)
                url = target
                name = newName
                onRenamed?(target, newName)
                done(true)
            } catch {
                DebugLog.write("rename failed: \(error)")
                done(false)
            }
            return
        }
        guard !editing.readOnly else { return done(false) }
        editing.rename(to: target) { [weak self] error in
            if let error { DebugLog.write("rename failed: \(error)") }
            guard error == nil, let self else { return done(false) }
            self.url = target
            self.name = newName
            self.onRenamed?(target, newName)
            done(true)
        }
    }

    /// Don't Save: closing drops the unsaved edits, the file as it was.
    @ObservationIgnored var discarding = false

    func close() {
        // Its presentation goes with it, not left over the document that replaces it.
        surface?.dismissPresentation()
        if Self.open(entry) === self { Self.live.removeObject(forKey: entry as NSUUID) }
        // What plays stops, its player, stream and files gone, before the document's access ends.
        media.teardown()
        // What's typed goes in as an edit (journaled with the rest).
        endTyping()
        scripts.closing()
        searchCancel?.cancel()
        bookToken += 1
        bookCancel?.cancel()
        bookCancel = nil
        store.shutdown()
        settle()
        // Leaving never writes the file (only Save does): its unsaved edits stay in its journal, back
        // as they were the next time it opens, unless Don't Save drops them. Then the file's access ends.
        if let editing {
            afterSave = []
            editing.end(discarding: discarding) { [onClose] in onClose() }
        } else {
            onClose()
        }
        // What closing gave back, once the document's views and workers have gone.
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { Perf.memory("closed") }
    }

    // MARK: Editing

    func revision(of page: Int) -> Int { revisions[page] ?? 0 }

    /// The revision of what's read from page `page`'s annotations (its notes, media and 3D models):
    /// `revision(of:)`'s, held over a change that only appended markup (`Change.appendedMarkup`),
    /// so an ink stroke doesn't read every annotation of its page again: that grew with each stroke.
    func annotationsRevision(of page: Int) -> Int { annotationRevisions[page] ?? 0 }

    /// Makes an edit on the edits' queue, then shows it: the pages it redrew are drawn again, what
    /// they showed staying until the new tiles are in.
    ///
    /// Made before last time's unsaved edits are back (`restoreEdits`, as the first page is in), an
    /// edit brings them back instead and isn't made: made first, it would be journaled over them, and
    /// made after them, its page numbers could name other pages by now. It says so until dismissed,
    /// and `then` gets `RestoredFirst`.
    func edit(_ change: @escaping @Sendable (DocumentEdit) throws -> DocumentEdit.Change, then: (@MainActor (Result<Void, Error>) -> Void)? = nil) {
        guard let editing else { return }
        closeUp = nil
        editing.run({ e -> (DocumentEdit.Change, Bool) in
            if e.recoverable > 0 { return (try e.recover(), true) }
            return (try change(e), false)
        }) { [weak self] r in
            guard let self else { return }
            switch r {
            case let .success((c, restored)):
                self.show(c)
                guard restored else { return then?(.success(())) ?? () }
                self.surface?.sayRestoredFirst()
                then?(.failure(RestoredFirst()))
            case let .failure(e):
                then?(.failure(e))
            }
        }
    }

    /// An edit brought last time's unsaved edits back instead of being made (`edit`).
    struct RestoredFirst: Error {}

    private func show(_ c: DocumentEdit.Change) {
        if let map = c.pageMap { return pagesMoved(c, map) }
        let pages = Set(c.dirty.map(\.page))
        if !c.appendedMarkup {
            for p in pages where fieldsByPage[p] != nil { reloadFields(p) }
        }
        for p in pages {
            revisions[p, default: 0] += 1
            if !c.appendedMarkup { annotationRevisions[p] = revisions[p] }
        }
        carryLayers(to: c.document)
        pagesDocument = c.document
        hasMedia = c.document.hasMedia
        if !c.appendedMarkup { media.documentUpdated(dirtyPages: pages) }
        editState = c.state
        surface?.redraw(c.dirty)
        NotificationCenter.default.post(name: .pagesRedrawn, object: self, userInfo: ["pages": pages])
    }

    /// What a document's scripts changed (one step to undo, already made): shown as an edit is.
    func showScripted(_ c: DocumentEdit.Change) {
        closeUp = nil
        show(c)
    }

    /// Pages were added, removed or moved: the edited document is the one read and drawn from now;
    /// every page drawn again (new revisions), the reader laid out again at the page it was on.
    private func pagesMoved(_ c: DocumentEdit.Change, _ map: [Int?]) {
        endTyping()
        let base = (revisions.values.max() ?? 0) + 1
        revisions = Dictionary(uniqueKeysWithValues: map.indices.map { ($0, base) })
        annotationRevisions = revisions
        let was = currentPage
        carryLayers(to: c.document)
        document = c.document
        pagesDocument = c.document
        hasMedia = c.document.hasMedia
        sizes = c.document.pageSizes
        editState = c.state
        fieldsByPage = [:]
        fieldsLoading = []
        clearSearch()
        currentPage = map.firstIndex { $0 == was } ?? min(was, max(map.count - 1, 0))
        surface?.pagesMoved(map)
        flow?.pagesMoved()
        NotificationCenter.default.post(name: .pagesRedrawn, object: self, userInfo: ["pages": Set(map.indices), "moved": true])
        let doc = document
        DispatchQueue.global(qos: .utility).async {
            let o = doc.outline()
            DispatchQueue.main.async { MainActor.assumeIsolated { if self.document === doc { self.outline = o } } }
        }
    }

    // MARK: Book text options

    /// The book's text options changed in Aa: saved, then laid out again off the main thread at the
    /// same place (the old page's anchor located in the new layout), settling provisional pagination
    /// in the background after it.
    func setBookStyle(_ style: BookTextStyle) {
        guard style != bookStyle else { return }
        bookStyle = style
        style.save()
        guard isReflowable else { return }
        scheduleBookWork(settle: true)
    }

    /// A reflowable document opened: lays it out with the saved text options (when they differ from
    /// the core's first layout) and settles its provisional pagination in the background.
    private func startBookLayout() {
        bookStyle = BookTextStyle.saved
        scheduleBookWork(settle: true)
    }

    @ObservationIgnored private var bookCancel: Cancel?
    @ObservationIgnored private var bookToken = 0

    private func scheduleBookWork(settle: Bool) {
        guard let current = pagesDocument as? FfiDocument, current.isReflowable else { return }
        bookCancel?.cancel()
        bookToken += 1
        let token = bookToken
        let cancel = Cancel()
        bookCancel = cancel
        let style = bookStyle
        let base = current.reflowOptions()
        let position = surface?.readingPosition
        let page = position?.page ?? min(max(currentPage, 0), max(current.pageCount - 1, 0))
        let offset = position?.offset ?? startOffset ?? 0
        let anchor = current.anchorAt(page: page, top: Float(offset))
        DispatchQueue.global(qos: .userInitiated).async {
            var doc = current
            var atPage = page
            var atTop: Float? = Float(offset)
            var loc = anchor
            if let base {
                let options = style.options(from: base)
                if options != base {
                    do {
                        let next = try current.reflow(options, cancel: cancel)
                        if cancel.isCancelled { return }
                        doc = next
                        if let currentLoc = loc, let found = next.locate(currentLoc) {
                            atPage = found.page
                            atTop = found.top
                            loc = next.anchorAt(page: found.page, top: found.top)
                        } else {
                            atPage = min(page, max(next.pageCount - 1, 0))
                            atTop = nil
                            loc = next.anchorAt(page: atPage, top: nil)
                        }
                    } catch {
                        DebugLog.write("reflow failed: \(error)")
                    }
                }
            }
            if settle, doc.isPaginationProvisional {
                do {
                    if let exact = try doc.settlePagination(cancel: cancel) {
                        if cancel.isCancelled { return }
                        let before = loc ?? doc.anchorAt(page: atPage, top: atTop)
                        doc = exact
                        if let before, let found = exact.locate(before) {
                            atPage = found.page
                            atTop = found.top
                        } else {
                            atPage = min(atPage, max(exact.pageCount - 1, 0))
                            atTop = nil
                        }
                    }
                } catch {
                    DebugLog.write("settle pagination failed: \(error)")
                }
            }
            guard !cancel.isCancelled, doc !== current else { return }
            let next = doc
            let final = (page: atPage, top: atTop)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard self.bookToken == token, self.pagesDocument === current, self.isReflowable else { return }
                    self.adoptReflowed(next, page: final.page, top: final.top)
                }
            }
        }
    }

    /// A reflowed (or settled) copy of a book is the document now: every page drawn again, the
    /// reader at the place the old page's anchor found in it.
    private func adoptReflowed(_ next: FfiDocument, page: Int, top: Float?) {
        endTyping()
        endTools()
        document = next
        pagesDocument = next
        hasMedia = next.hasMedia
        sizes = next.pageSizes
        let base = (revisions.values.max() ?? 0) + 1
        revisions = Dictionary(uniqueKeysWithValues: (0..<next.pageCount).map { ($0, base) })
        annotationRevisions = revisions
        fieldsByPage = [:]
        fieldsLoading = []
        clearSearch()
        currentPage = min(max(page, 0), max(next.pageCount - 1, 0))
        startOffset = top.map(Double.init)
        surface?.documentReflowed(page: currentPage, top: top)
        flow?.pagesMoved()
        NotificationCenter.default.post(name: .pagesRedrawn, object: self, userInfo: ["pages": Set(0..<next.pageCount), "moved": true])
        let doc = next
        DispatchQueue.global(qos: .utility).async {
            let o = doc.outline()
            DispatchQueue.main.async { MainActor.assumeIsolated { if self.document === doc { self.outline = o } } }
        }
    }

    // MARK: Pages

    /// Pages ▸ Select: the thumbnails pick pages for Rotate, Extract and Delete, and drag to reorder.
    var selectingPages = false {
        didSet { if !selectingPages { selectedPages = [] } }
    }
    var selectedPages: Set<Int> = []
    /// The Insert menu is open: the gap its pages go into (after this page), drawn in the thumbnails.
    var insertLine: Int?
    /// Insert ▸ Scan pages…: the page the scanned pages go after (else the page in view).
    @ObservationIgnored var scanAfter: Int?
    /// Insert ▸ From file…: the picker shows; its PDF's pages go after page `fileAfter`.
    var choosingFile = false
    @ObservationIgnored var fileAfter = 0
    /// An encrypted PDF to insert: its password asked.
    var insertLocked: LockedInsert?

    struct LockedInsert: Identifiable {
        let id = UUID()
        let url: URL
        let after: Int
        let wrong: Bool
    }
    /// Pages extracted to a new file, for the reader to put somewhere.
    var extracted: URL?
    /// Export: the one under way; Share's file (for the share sheet) or, Excel with no tables, the
    /// offer of Word instead (a failure is the error pill's); the Export sheet's file (to save where
    /// the reader picks) or why it made none (said in the sheet).
    var exportShown = false
    var exportFormat: ExportFormat = .word
    var exporting: ExportJob?
    var exported: ExportedFile?
    var exportProblem: ExportProblem?
    var exportToSave: ExportedFile?
    var exportNote: ExportProblem?
    /// Change page colours…: the reader's Settings sheet, with the custom colour editor open.
    var settingsShown = false
    /// Share: the system sheet shows; what one of the app's own actions in it does once it's gone.
    var shareShown = false
    @ObservationIgnored var afterShare: (() -> Void)?
    /// Share pages…: the pages picked to share, and the file made of them.
    var sharePagesShown = false
    var sharedPages: ExportedFile?

    /// The pages a page command acts on: those selected, else the page in view.
    var targetPages: [Int] { selectedPages.isEmpty ? [currentPage] : selectedPages.sorted() }

    /// Pages turned a quarter turn (90: clockwise), one step to undo; they stay selected.
    func rotatePages(_ pages: [Int], by degrees: Int) {
        editPages { try $0.rotate(pages: pages, by: degrees) }
    }

    /// Pages removed, one step to undo; not all of them: a document keeps a page (it says so).
    func deletePages(_ pages: [Int]) {
        let gone = Set(pages)
        let order = (0..<document.pageCount).filter { !gone.contains($0) }
        guard !order.isEmpty else { return fail(Strings.couldntDeletePages, about: Strings.keepOnePage) }
        selectedPages = []
        editPages { try $0.setPages(order) }
    }

    /// Each page a copy right after it, one step to undo (the pages listed twice in the new order).
    func duplicatePages(_ pages: [Int]) {
        let twice = Set(pages)
        let order = (0..<document.pageCount).flatMap { twice.contains($0) ? [$0, $0] : [$0] }
        selectedPages = []
        editPages { try $0.setPages(order) }
    }

    /// The PDF at `url`, every page, after page `after`: one step to undo. The reader goes to its
    /// first page; picked pages stay picked. An encrypted one asks for its password.
    func insertFile(_ url: URL, after: Int, password: String? = nil) {
        let scoped = url.startAccessingSecurityScopedResource()
        let before = document.pageCount
        insertLine = after
        edit({ try $0.insertFile(url, password: password, at: after + 1) }) { [weak self] r in
            if scoped { url.stopAccessingSecurityScopedResource() }
            guard let self else { return }
            self.insertLine = nil
            switch r {
            case .success:
                let added = self.document.pageCount - before
                self.selectedPages = Set(self.selectedPages.map { $0 > after ? $0 + added : $0 })
                self.currentPage = after + 1
                self.surface?.show(page: after + 1, point: nil)
            case let .failure(e as DocumentEdit.Failure) where e.status == READER_STATUS_PASSWORD_NEEDED || e.status == READER_STATUS_PASSWORD_WRONG:
                self.insertLine = after
                self.insertLocked = LockedInsert(url: url, after: after, wrong: e.status == READER_STATUS_PASSWORD_WRONG)
            case .failure(is RestoredFirst): break
            case let .failure(e):
                self.fail(Strings.couldntAddFile(url.deletingPathExtension().lastPathComponent), error: e) { [weak self] in
                    self?.insertFile(url, after: after, password: password)
                }
            }
        }
    }

    /// Outline ▸ Select pages 12–18: the section's pages picked, for the bar's commands.
    func pick(section pages: ClosedRange<Int>) {
        selectingPages = true
        selectedPages = Set(pages)
    }

    /// Where an insert goes: after the last page picked, else after the page in view. Inserts never
    /// take the picked pages' place.
    var insertAfter: Int { selectedPages.max() ?? currentPage }

    /// An empty page after `insertAfter`, its size: one step to undo. The picked pages stay picked.
    func insertBlankPage() {
        let after = insertAfter
        editPages({ try $0.insertBlankPage(after: after) }) { [weak self] in
            guard let self else { return }
            self.selectedPages = Set(self.selectedPages.map { $0 > after ? $0 + 1 : $0 })
        }
    }

    /// Add ▸ Watermark: its sheet shows.
    var stamping: StampEntry?
    /// Add ▸ Stamp: the stamps sheet shows (Stamps.swift).
    var stampsOpen = false

    /// The stamp as the sheet has it on its pages (all, or those picked), one step to undo; the
    /// sheet stays, saying why, when it can't be (no text, a character the standard fonts lack).
    func commit(_ s: StampEntry) {
        guard !s.working else { return }
        let text = s.text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { s.problem = Strings.stampTextNeeded; return }
        let pages = s.selectedOnly && !selectedPages.isEmpty ? selectedPages.sorted() : Array(0..<document.pageCount)
        let place = UInt32(s.watermark ? Int(READER_STAMP_WATERMARK) : s.place)
        var style = s.colour.style(.textBox, width: Float(s.size))
        style.opacity = Float(s.opacity)
        s.working = true
        s.problem = nil
        let st = style
        edit({ try $0.addStamp(pages: pages, text: text, place: place, style: st) }) { [weak self] r in
            s.working = false
            switch r {
            case .success: self?.stamping = nil
            case .failure(is RestoredFirst): break
            case let .failure(e as DocumentEdit.Failure) where e.status == READER_STATUS_INVALID_ARGUMENT: s.problem = Strings.stampCantSet
            case let .failure(e): s.problem = Strings.errorOther((e as? DocumentEdit.Failure)?.detail ?? "")
            }
        }
    }

    /// Pages moved together, in their order, to be pages `to` on (thumbnails dragged), one step to
    /// undo; picked pages stay picked where they land.
    func movePages(_ pages: [Int], to: Int) {
        let moving = Set(pages)
        var order = (0..<document.pageCount).filter { !moving.contains($0) }
        let at = min(max(to, 0), order.count)
        order.insert(contentsOf: pages.sorted(), at: at)
        guard order != Array(0..<document.pageCount) else { return }
        let picked = selectingPages ? Set(at..<at + pages.count) : []
        selectedPages = []
        let o = order
        editPages({ try $0.setPages(o) }) { [weak self] in self?.selectedPages = picked }
    }

    /// Pages saved as a new PDF (named for the document and the pages, "report, pages 2–3, 5",
    /// as Android names it), offered to put where the reader picks; the document doesn't change.
    func extractPages(_ pages: [Int]) {
        guard let editing else { return }
        let base = (name as NSString).pathExtension.lowercased() == "pdf" ? (name as NSString).deletingPathExtension : name
        let url = URL.temporaryDirectory.appending(path: Strings.extractedName(pages.count, base, Self.pageRuns(pages)) + ".pdf")
        try? FileManager.default.removeItem(at: url)
        editing.run({ try $0.extract(pages: pages, to: url) }) { [weak self] r in
            switch r {
            case .success: self?.extracted = url
            case let .failure(e): self?.fail(Strings.couldntSavePages, error: e) { [weak self] in self?.extractPages(pages) }
            }
        }
    }

    /// Pages as people count them, in runs: "2–3, 5".
    static func pageRuns(_ pages: [Int]) -> String {
        let s = pages.sorted().map { $0 + 1 }
        var runs: [String] = [], i = 0
        while i < s.count {
            var j = i
            while j + 1 < s.count, s[j + 1] == s[j] + 1 { j += 1 }
            runs.append(j > i ? "\(s[i])–\(s[j])" : "\(s[i])")
            i = j + 1
        }
        return runs.joined(separator: ", ")
    }

    // MARK: Forms

    /// Page `page`'s fields, if they've been read.
    func fields(on page: Int) -> [DocumentEdit.Field]? { fieldsByPage[page] }

    /// Reads page `page`'s fields (once the first page is in), for the surface to show and take taps on.
    func loadFields(_ page: Int) {
        guard firstPageIn, fieldsByPage[page] == nil, !fieldsLoading.contains(page) else { return }
        reloadFields(page)
    }

    private func reloadFields(_ page: Int) {
        guard let editing else { return }
        fieldsLoading.insert(page)
        editing.run({ $0.fields(page: page) }) { [weak self] r in
            guard let self else { return }
            self.fieldsLoading.remove(page)
            if case let .success(f) = r {
                self.fieldsByPage[page] = f
                self.fieldsRead += 1
                self.scripts.read(f)
                if let t = self.typing, t.page == page, let n = f.first(where: { $0.widget == t.field.widget }) { t.field = n }
                self.surface?.fieldsChanged(page)
            }
        }
    }

    /// The field a tap at `p` (page points) of `page` lands on: the widget containing it, else the
    /// one nearest it (by its middle) of the small ones grown to `reach` page points (44 on screen:
    /// a check box or a radio button), so two side by side each take their own taps. Hidden and
    /// not-shown widgets take none; a push button takes one while the document's scripts run.
    func field(at p: CGPoint, page: Int, reach: CGFloat = 24) -> DocumentEdit.Field? {
        let fields = (fieldsByPage[page] ?? []).filter { $0.shown && ($0.kind != .other || $0.pushButton) }
        if let f = fields.last(where: { $0.rect.contains(p) }) { return f }
        let near = fields.filter { f in f.rect.insetBy(dx: min(0, f.rect.width - reach) / 2, dy: min(0, f.rect.height - reach) / 2).contains(p) }
        return near.min { hypot($0.rect.midX - p.x, $0.rect.midY - p.y) < hypot($1.rect.midX - p.x, $1.rect.midY - p.y) }
    }

    /// Whether a tap on `f` does something: a fillable field, or a push button (its scripts while
    /// they run, else its non-script action: a layer switch, a submit, a launch).
    func takesTap(_ f: DocumentEdit.Field) -> Bool {
        f.fillable || f.pushButton && !f.readOnly && f.shown
    }

    /// A field tapped: a check box toggles, a radio button turns on, a text field opens the input
    /// bar, a choice its options, a signature field the signatures, a push button runs its action
    /// (through the document's scripts, which take the check boxes and choices too while they run).
    /// Read-only fields ignore taps.
    func activate(_ f: DocumentEdit.Field, page: Int) {
        guard takesTap(f) else { return }
        if certification > 0, f.kind != .signature, f.kind != .other { certifiedNotice = true }
        switch f.kind {
        case .checkbox:
            let w = f.widget, on = !f.checked
            if !scripts.toggle(f) { edit { try $0.setBool(widget: w, on) } }
        case .radio:
            guard !f.checked else { return }
            let w = f.widget
            // The widget's own on-state, then the calculations that read the group.
            edit({ try $0.setBool(widget: w, true) }) { [weak self] r in
                if case .success = r { self?.scripts.calculate() }
            }
        case .text:
            focus(f, page: page)
        case .choice:
            endTyping()
            choosing = FieldEntry(page: page, field: f)
        case .signature:
            endTyping()
            signing = SignTarget(page: page, rect: f.rect)
        case .other:
            commitTyping(key: 1) { [weak self] in
                self?.endTyping()
                guard let self else { return }
                if self.scripts.runs { self.scripts.click(f) }
                // The widget's non-script actions (a layer switch, a submit, a launch) always act;
                // its scripts are not among them, so nothing runs twice.
                self.followWidgetActions(f, page: page)
            }
        }
    }

    /// Types in text field `f` where it is on the page (its text view over it, kept in view); the
    /// field typed in before is sent (through its scripts first, `key` 1 a tap away or 3 the next
    /// field: refused, it stays). The fields of the pages around are read, for previous and next.
    func focus(_ f: DocumentEdit.Field, page: Int, key: Int = 1) {
        if let t = typing, t.page == page, t.field.widget == f.widget { return }
        if let old = typing, scripts.runs, old.text != old.field.value {
            return commitTyping(key: key) { [weak self] in self?.focus(f, page: page, key: key) }
        }
        let old = typing, entry = FieldEntry(page: page, field: f)
        typing = entry
        surface?.beginTyping(entry)
        if let old {
            send(old)
            scripts.blurred(old.field)
            if old.page != page { surface?.fieldsChanged(old.page) }
        }
        scripts.clearError()
        scripts.focused(f)
        surface?.fieldsChanged(page)
        let n = document.pageCount
        for p in n <= 64 ? 0..<n : max(page - 2, 0)..<min(page + 3, n) { loadFields(p) }
    }

    /// Typing ends: the field's text is sent, the keyboard goes.
    func endTyping() {
        guard let t = typing else { return }
        typing = nil
        surface?.endTyping()
        send(t)
        scripts.blurred(t.field)
        scripts.clearError()
        surface?.fieldsChanged(t.page)
    }

    /// Done, Return, the next field or a push button: what's typed goes through the document's
    /// scripts first while they run (`key` 0 none, 1 a tap away, 2 Return, 3 the next field).
    /// Refused, the editor stays with what was typed and the reason under the field; `then` goes on
    /// once it's taken (at once without scripts, or with nothing changed).
    func commitTyping(key: Int, then: @escaping @MainActor () -> Void) {
        guard let t = typing, scripts.runs, t.text != t.field.value else { return then() }
        let text = t.text
        scripts.commit(t.field, text: text, key: key) { [weak self] taken in
            guard let self, self.typing === t else { return }
            switch taken {
            case false?:
                break
            case true?:
                // In the document already: what's sent on leaving is nothing new.
                if t.text == text {
                    t.field.value = text
                    t.sent = self.revision(of: t.page)
                }
                then()
            case nil:
                then()
            }
        }
    }

    /// The field's error's Cancel: its text put back as it was, the editor closed.
    func cancelTyping() {
        guard let t = typing else { return }
        surface?.revertTyping()
        t.text = t.field.value
        endTyping()
    }

    /// A script's SetFocus: types in the text field of that name, among the pages read.
    func focus(named name: String) {
        for p in fieldsByPage.keys.sorted() {
            if let f = fieldsByPage[p]?.first(where: { $0.name == name && $0.kind == .text && $0.fillable }) { return focus(f, page: p) }
        }
    }

    /// The text typed into `entry`'s field goes in, if it changed (a step to undo; through the
    /// document's scripts while they run, which may refuse it: the field keeps what it had); its text
    /// view stays until the page shows it.
    private func send(_ entry: FieldEntry) {
        guard entry.text != entry.field.value else { return surface?.fieldSent(entry, revision: entry.sent) ?? () }
        let field = entry.field.field, text = entry.text, page = entry.page
        entry.field.value = text
        if scripts.runs {
            return scripts.commit(entry.field, text: text, key: 1) { [weak self] taken in
                guard let self else { return }
                if let taken { return self.surface?.fieldSent(entry, revision: taken ? self.revision(of: page) : nil) ?? () }
                self.write(entry, field: field, text: text, page: page)
            }
        }
        write(entry, field: field, text: text, page: page)
    }

    private func write(_ entry: FieldEntry, field: UInt64, text: String, page: Int) {
        edit({ try $0.setText(field: field, text) }) { [weak self] r in
            guard let self else { return }
            if case .success = r { self.surface?.fieldSent(entry, revision: self.revision(of: page)) } else { self.surface?.fieldSent(entry, revision: nil) }
        }
    }

    /// The text field before or after the one typed in, in reading order (page, then rows top to
    /// bottom, each left to right), among the pages read.
    func neighbour(_ by: Int) -> (page: Int, field: DocumentEdit.Field)? {
        guard let t = typing else { return nil }
        let all = fieldsByPage.keys.sorted().flatMap { p in
            Self.readingOrder((fieldsByPage[p] ?? []).filter { $0.kind == .text && $0.fillable }).map { (p, $0) }
        }
        guard let i = all.firstIndex(where: { $0.0 == t.page && $0.1.widget == t.field.widget }), all.indices.contains(i + by) else { return nil }
        return (all[i + by].0, all[i + by].1)
    }

    /// Fields in reading order: rows top to bottom (tops within 4 points are a row), each left to right.
    private static func readingOrder(_ fields: [DocumentEdit.Field]) -> [DocumentEdit.Field] {
        var rows: [[DocumentEdit.Field]] = []
        for f in fields.sorted(by: { $0.rect.minY < $1.rect.minY }) {
            if let top = rows.last?.first?.rect.minY, f.rect.minY - top <= 4 { rows[rows.count - 1].append(f) } else { rows.append([f]) }
        }
        return rows.flatMap { $0.sorted { $0.rect.minX < $1.rect.minX } }
    }

    /// Options `indices` of the choice field shown, or (an editable combo box) text of its own.
    func choose(_ indices: [Int]) {
        guard let c = choosing else { return }
        let field = c.field.field
        if !scripts.choose(c.field, indices) { edit { try $0.setChoice(field: field, indices) } }
    }

    func chooseText(_ text: String) {
        guard let c = choosing else { return }
        let field = c.field.field
        scripts.commit(c.field, text: text, key: 0) { [weak self] taken in
            if taken == nil { self?.edit { try $0.setText(field: field, text) } }
        }
    }

    /// A scan's pages into the document at `at`, one step to undo; the reader then at the first, the
    /// pill saying how many went in.
    func insertScan(_ draft: ScanDraft, at: Int, done: @escaping @MainActor (Bool) -> Void) {
        let count = draft.pages.count
        draft.withScan { scan in
            let s = Unsendable(scan)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self.edit({ try $0.insertScan(s.value, at: at) }) { r in
                        guard case .success = r else { return done(false) }
                        self.currentPage = at
                        self.surface?.show(page: at, point: nil)
                        self.added = count
                        let shown = self.editState.revision
                        DispatchQueue.main.asyncAfter(deadline: .now() + 8) { if self.editState.revision == shown { self.added = nil } }
                        done(true)
                    }
                }
            }
        }
    }

    func undo() {
        added = nil
        scripts.clearError()
        edit { try $0.undo() }
    }
    func redo() {
        scripts.clearError()
        edit { try $0.redo() }
    }

    /// The bar's Undo: undoes, or says there's nothing to undo.
    func undoOrSay() {
        if editState.canUndo { undo() } else { show(hint: Strings.nothingToUndo) }
    }

    @ObservationIgnored private var restoreStarted = false
    @ObservationIgnored private var restoreDone = false
    /// What waits for last time's edits to be back (a save asked for before).
    @ObservationIgnored private var afterRestore: [@MainActor () -> Void] = []

    private func restored() {
        restoreDone = true
        let waiting = afterRestore
        afterRestore = []
        for f in waiting { f() }
    }

    /// Last time's unsaved edits (left in the journal by leaving, a kill or a crash) back as the
    /// document opens, unsaved and each a step to undo, ahead of its open scripts (queued after this).
    /// Once, as the first page is in, or sooner for a save (`saveNow`).
    private func restoreEdits() {
        guard !restoreStarted else { return }
        restoreStarted = true
        guard let editing else { return restored() }
        editing.run({ e -> (DocumentEdit.Change?, Bool, Int, DocumentEdit.Fit) in
            let journaled = e.recoverable > 0
            let fit = journaled ? e.fit : .same
            return (journaled ? try? e.recover() : nil, journaled, e.certification, fit)
        }) { [weak self] r in
            guard let self else { return }
            defer { self.restored() }
            guard case let .success((c, journaled, certification, fit)) = r else { return }
            if let c { self.show(c) } else if journaled { DebugLog.write("unsaved edits not restored") }
            self.certification = certification
            self.surface?.loadVisibleFields()
            // Back on bytes the file no longer holds (another app changed it, or it's gone): asked.
            if c != nil { self.fitFound(fit) }
        }
    }

    /// Saves the edits into the file where it is: the person's Save (⋯, ⌘S, the question on
    /// leaving), given the time the system allows it if the app goes to the background meanwhile.
    /// `over`: Replace, over a file that changed since the edits were made. `done`: whether it was
    /// saved (a failure's alert shows; a file changed or gone asks, `fitFound`).
    func saveNow(over: Bool = false, done: (@MainActor (Bool) -> Void)? = nil) {
        // Not before last time's edits are back (an iPad tab closed before it was shown: its
        // journaled edits not restored yet would read as nothing to save, and Save said done).
        guard restoreDone else {
            afterRestore.append { [weak self] in self?.saveNow(over: over, done: done) }
            return restoreEdits()
        }
        // A field being typed in is sent first (its edit queued before the save).
        let typed = typing.map { $0.text != $0.field.value } ?? false
        endTyping()
        guard let editing, editState.unsaved || typed else { done?(true); return }
        let task = BackgroundTask()
        scripts.willSave()
        editing.run({ try editing.save($0, over: over) }) { [weak self] r in
            switch r {
            case let .success(s):
                self?.editState = s
                if s.keptText { self?.keptText = true }
                self?.saved()
                self?.scripts.didSave()
                done?(true)
            case let .failure(e):
                // The file changed or went since the edits were made: what's done with them is asked.
                if let fit = DocumentEdit.Fit(refused: e) {
                    self?.fitFound(fit, saving: done)
                } else {
                    self?.saveFailure = SaveFailure(readOnly: editing.readOnly)
                    done?(false)
                }
            }
            task.end()
        }
    }

    /// The app went to the background: a field being typed in goes in as an edit (journaled, so a
    /// kill there keeps it). The file isn't written.
    func backgrounded() { endTyping() }

    /// Writes a copy with the edits, for the reader to put somewhere (the file's own place can't
    /// take them); the window then opens it there. `done`: whether it was written. `kept`: written
    /// to that file instead, one that stays (the edits' only copy once it's written), for `fitCopy`.
    func saveCopy(as copyName: String? = nil, kept: URL? = nil, done: (@MainActor (Bool) -> Void)? = nil) {
        guard let editing else { return }
        guard let kept else {
            // Written without the session going on from it: a temporary copy the person doesn't
            // put anywhere (Cancel in the picker) would otherwise have taken the edits' undo steps
            // and journal with it. They go once it's placed and open (`copyPlaced`).
            let dir = URL.temporaryDirectory.appending(path: "Copy", directoryHint: .isDirectory).appending(path: UUID().uuidString, directoryHint: .isDirectory)
            let copy = dir.appending(path: "\(copyName ?? name).pdf")
            copyStaging = dir
            editing.run({ e in
                try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
                try e.writeCopy(to: copy)
            }) { [weak self] r in
                switch r {
                case .success:
                    self?.copyToPlace = copy
                    done?(true)
                case .failure:
                    self?.copyEnded()
                    if let done { done(false) } else { self?.saveFailure = SaveFailure(readOnly: false) }
                }
            }
            return
        }
        let copy = kept
        editing.run({ try $0.save(as: copy) }) { [weak self] r in
            switch r {
            case let .success(s):
                self?.editState = s
                self?.fitCopy = copy
                done?(true)
            case .failure:
                if let done { done(false) } else { self?.saveFailure = SaveFailure(readOnly: false) }
            }
        }
    }

    /// Save a Copy's copy put where the person chose: the window opens it in this document's
    /// place, and this document's edits (in the copy now) go as it's replaced (`placedCopy`).
    func copyPlaced(_ placed: URL) {
        copyEnded()
        placedCopy = placed
        onReopen?(placed)
    }

    /// The copy was put somewhere or not: its temporary folder goes (a placed copy was moved out).
    func copyEnded() {
        if let dir = copyStaging { try? FileManager.default.removeItem(at: dir) }
        copyStaging = nil
    }

    /// The pages stopped moving: where the reader is, remembered for the next opening.
    func pageSettled() { settle() }

    /// Pages made again for this session (Move to New Window) open at `c`, where its old ones were.
    func resume(at c: Tabs.Camera) {
        currentPage = min(Int(c.page), document.pageCount - 1)
        startOffset = Double(c.offset) * Double(sizes[currentPage].height)
        startZoom = Double(c.zoom)
    }

    private func settle() {
        defer { onSettled?() }
        // Where it opens again (the line under the top bar), and the page the reader names: at a
        // page's edge the first is still the page before, and Home says the second.
        if readingText, let p = flow?.pagePlace() { return onPosition(p.page, Double(p.point.y), currentPage) }
        if let p = surface?.readingPosition { onPosition(p.page, p.offset, currentPage) } else { onPosition(currentPage, nil, currentPage) }
    }

    func go(to d: Destination) {
        switch d {
        // A jump: Back (a link's, a page command's) returns from it.
        case let .page(p, point):
            if p != currentPage { history.push(currentPage) }
            if readingText, let flow { flow.show(page: p, point: point) } else { surface?.show(page: p, point: point) }
        // Checked again as it's opened (links are checked as they're read).
        case let .url(u):
            if LinkPolicy.allowed(u.absoluteString) { UIApplication.shared.open(u) } else { scripts.said = .link }
        // A link the app doesn't open, a submit or a launch: the same pill, never silence.
        case .disallowedUri:
            scripts.said = .link
        case .launch:
            scripts.said = .launch
        case let .submit(action):
            scripts.requestSubmit(action, userInitiated: true)
        // A model link turns to the page showing its model, and opens the model at the link's view.
        case let .model(p, annot, view):
            if readingText, let flow { flow.show(page: p, point: nil) } else { surface?.show(page: p, point: nil) }
            surface?.openModel(page: p, annot: annot, view: view)
        // A viewer command: the page after, before, first or last (none past the ends, nothing
        // wraps; a jump Back returns from), Back and Forward through the jumps, Print through the
        // system's panel; a name this build doesn't do leaves the reader where it is.
        case let .named(action):
            if let page = action.targetPage(current: currentPage, count: document.pageCount) {
                go(to: .page(page, nil))
            } else {
                switch action.code {
                case UInt32(READER_NAMED_GO_BACK): goBack()
                case UInt32(READER_NAMED_GO_FORWARD): goForward()
                case UInt32(READER_NAMED_PRINT): self.print()
                default: break
                }
            }
        // Another file: nothing opens on the tap itself. A name refused on sight says so in the
        // error pill (never offered to open); any other is found by the person, in the picker,
        // after a question naming it (the app can't reach beside the document on its own).
        case let .remote(target):
            if target.blocked {
                fail(Strings.gotorBlocked(target.fileName), about: nil)
            } else {
                surface?.askRemote(target)
            }
        }
    }

    // MARK: History and presentation

    /// The pages jumped from (links, page commands, Go to page), for Back and Forward.
    @ObservationIgnored var history = PageHistory()
    /// The file a document link names, chosen in the picker: opened in the window at its destination.
    @ObservationIgnored var onOpenRemote: ((URL, RemoteDestination) -> Void)?
    /// The document asks to open as a presentation: the notice offering Present shows (Close puts it
    /// away for this time).
    var presentOffered = false
    /// A presentation has been shown for this document (its notice is for the first).
    @ObservationIgnored var presentedBefore = false

    func goBack() {
        if let p = history.back(from: currentPage) { land(on: p) }
    }

    func goForward() {
        if let p = history.forward(from: currentPage) { land(on: p) }
    }

    /// The reader at page `page`'s top, not a jump (Back, Forward, the page a presentation reached).
    func land(on page: Int) {
        guard page >= 0, page < document.pageCount else { return }
        if readingText, let flow { flow.show(page: page, point: nil) } else { surface?.show(page: page, point: nil) }
    }

    /// Presentation, from the page in view.
    func present() {
        presentOffered = false
        endTyping()
        endTools()
        surface?.startPresentation()
    }

    /// A link tapped: a layers link switches its layers, and goes to its page only when it chains
    /// one (else the reader stays exactly where it is); any other goes to its destination.
    func follow(_ link: PageLink) {
        guard let json = link.ocgAction else { return go(to: link.destination) }
        applySetOcgState(json: json)
        if link.ocgNavigates { go(to: link.destination) }
    }

    /// A push button's non-script actions while its document's scripts don't run: a layer switch,
    /// a page, a URI, a submit or a launch, each followed as a link's is (a submit or launch ends
    /// in the same refused pill).
    private func followWidgetActions(_ f: DocumentEdit.Field, page: Int) {
        guard let doc = pagesDocument as? FfiDocument else { return }
        for link in doc.widgetActions(page: page, widget: f.widget) { follow(link) }
    }

    // MARK: Layers

    /// The Layers tab's eye: a `/Locked` group doesn't move.
    func setLayerVisible(id: UInt64, visible: Bool) {
        guard case .changed = pagesDocument.setLayerVisible(id: id, visible: visible) else { return }
        layersDidChange()
    }

    /// Reset layers: every group as the document has it.
    func resetLayers() {
        if pagesDocument.resetLayers() { layersDidChange() }
    }

    /// Runs a `SetOCGState` action as JSON (a link's, a bookmark's, a script's): whether any
    /// layer's visibility changed.
    @discardableResult
    func applySetOcgState(json: String) -> Bool {
        guard pagesDocument.applySetOcgState(json: json) else { return false }
        layersDidChange()
        return true
    }

    /// The layers changed: the tab reads them again, the text and links follow (the document
    /// opened, which they're read from, is switched to match), and every page is drawn again under
    /// a new revision, what it shows staying until the new tiles and thumbnails cover it; a search
    /// runs again where it was, the reader not moved.
    func layersDidChange() {
        let snapshot = pagesDocument.layers()
        if let snapshot, (document as AnyObject) !== (pagesDocument as AnyObject) { Self.apply(snapshot, to: document) }
        layerSnapshot = snapshot
        layerGeneration = pagesDocument.layerGeneration
        let pages = Set(0..<pagesDocument.pageCount)
        for p in pages {
            revisions[p, default: 0] += 1
            annotationRevisions[p] = revisions[p]
        }
        surface?.layersChanged()
        if searched, !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { runSearch(reveal: false) }
        NotificationCenter.default.post(name: .pagesRedrawn, object: self, userInfo: ["pages": pages])
    }

    /// An edit's document starts from the file's layers: the ones switched here are switched there
    /// too before it draws a page.
    private func carryLayers(to doc: PdfDocument) {
        guard hasLayers, let snapshot = layerSnapshot, !snapshot.isDefault else { return }
        Self.apply(snapshot, to: doc)
        layerSnapshot = doc.layers()
        layerGeneration = doc.layerGeneration
    }

    /// Every group in `doc` as `snapshot` has it, `/Locked` and radio-button groups included.
    private static func apply(_ snapshot: LayerSnapshot, to doc: PdfDocument) {
        let groups = snapshot.rows.filter { !$0.isLabel }
        let ids = { (rows: [LayerRow]) in "[" + rows.map { String($0.id) }.joined(separator: ",") + "]" }
        let off = ids(groups.filter { !$0.isVisible }), on = ids(groups.filter(\.isVisible))
        _ = doc.applySetOcgState(json: #"{"ops":[{"op":"off","ids":\#(off)},{"op":"on","ids":\#(on)}],"preserve_rb":false}"#)
    }

    // MARK: Search

    /// The current hit's number among all, from 1.
    var currentNumber: Int? {
        guard let c = current else { return nil }
        return results[..<c.result].reduce(0) { $0 + $1.hits.count } + c.hit + 1
    }

    var currentHitRects: (Int, [CGRect])? {
        guard let c = current else { return nil }
        return (results[c.result].page, results[c.result].hits[c.hit])
    }

    func hits(on page: Int) -> (hits: [[CGRect]], current: Int?) {
        guard let i = resultIndex[page] else { return ([], nil) }
        return (results[i].hits, current?.result == i ? current?.hit : nil)
    }

    /// Looks for the query; `reveal` false keeps the reader where it is (the layers changed under it).
    func runSearch(reveal: Bool = true) {
        searchCancel?.cancel()
        results = []
        resultIndex = [:]
        hitCount = 0
        current = nil
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else {
            surface?.updateHighlights()
            return
        }
        searching = true
        searched = true
        let cancel = Cancel()
        searchCancel = cancel
        // The document as edited (a replace's own changes found as they are now).
        let doc = pagesDocument
        let from = currentPage
        DispatchQueue.global(qos: .userInitiated).async {
            doc.search(q, cancel: cancel) { batch in
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        guard !cancel.isCancelled else { return }
                        self.add(batch, from: from, reveal: reveal)
                    }
                }
            }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard !cancel.isCancelled else { return }
                    self.searching = false
                    self.announce(self.hitCount > 0 ? Strings.matchTotal(self.hitCount) : Strings.noMatches)
                    if self.current == nil, !self.results.isEmpty {
                        self.current = (0, 0)
                        if reveal { self.surface?.revealCurrentHit() } else { self.surface?.updateHighlights() }
                    }
                }
            }
        }
    }

    /// A batch of pages with hits: kept, and shown if any is in view.
    private func add(_ batch: [SearchPage], from: Int, reveal: Bool) {
        for p in batch {
            resultIndex[p.page] = results.count
            results.append(p)
        }
        hitCount += batch.reduce(0) { $0 + $1.hits.count }
        // The first hit at or after the page the reader is on.
        if current == nil, let i = batch.firstIndex(where: { $0.page >= from }) {
            current = (results.count - batch.count + i, 0)
            if reveal { surface?.revealCurrentHit() } else { surface?.updateHighlights() }
        } else if let surface, batch.contains(where: { surface.showing($0.page) }) {
            surface.updateHighlights()
        }
    }

    func clearSearch() {
        searchCancel?.cancel()
        replaceNotice = nil
        query = ""
        resultIndex = [:]
        hitCount = 0
        results = []
        current = nil
        searching = false
        searched = false
        surface?.updateHighlights()
        surface?.focus()
    }

    /// The search results' list shows.
    var resultsShown = false

    /// A match picked from the results' list.
    func select(result: Int, hit: Int) {
        guard results.indices.contains(result), results[result].hits.indices.contains(hit) else { return }
        current = (result, hit)
        surface?.revealCurrentHit()
    }

    /// Where the current match is in the results' list.
    var currentID: String? { current.map { "\($0.result)-\($0.hit)" } }

    func step(_ by: Int) {
        guard let c = current, hitCount > 0 else { return }
        var r = c.result, h = c.hit + by
        while h < 0 || h >= results[r].hits.count {
            if h < 0 {
                r = (r - 1 + results.count) % results.count
                h = results[r].hits.count + h
            } else {
                h -= results[r].hits.count
                r = (r + 1) % results.count
            }
        }
        current = (r, h)
        surface?.revealCurrentHit()
        if let n = currentNumber { announce(Strings.matchCount(n, hitCount)) }
    }

    // MARK: Replace

    /// What a replace did, over the bars: how many were replaced and how many weren't, and why, a
    /// line a reason with its count and pages (none: everything was, and it goes by itself).
    struct ReplaceNotice: Identifiable, Equatable {
        let id = UUID()
        let title: String
        let details: [String]
    }

    /// The current match (`all`: every match) replaced with `replacement`, as the desktop's find bar
    /// does, one step to undo; then the search again, and what it did said.
    func replace(all: Bool) {
        guard replacing == nil, isEditable else { return }
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return }
        let hit: (page: Int, span: Range<Int>)?
        if all {
            hit = nil
        } else {
            guard let c = current, results[c.result].spans.indices.contains(c.hit) else { return }
            hit = (results[c.result].page, results[c.result].spans[c.hit])
        }
        let with = replacement
        let box = ReplacedBox()
        replacing = all
        edit({ e in
            let (c, r) = try e.replace(q, hit: hit, with: with)
            box.value = r
            return c
        }) { [weak self] result in
            guard let self else { return }
            self.replacing = nil
            guard case .success = result, let r = box.value else { return }
            self.replaceNotice = Self.notice(r)
            self.announce(self.replaceNotice?.title ?? "")
            self.runSearch()
        }
    }

    private static func notice(_ r: DocumentEdit.Replaced) -> ReplaceNotice {
        var title = Strings.replaced(r.replaced)
        if !r.refused.isEmpty { title += " · " + Strings.notReplaced(r.refused.count) }
        // By kind, in the order they first came, each with its pages.
        var kinds: [(kind: UInt32, n: Int, pages: [Int])] = []
        for x in r.refused {
            if let i = kinds.firstIndex(where: { $0.kind == x.kind }) {
                kinds[i].n += 1
                if !kinds[i].pages.contains(x.page) { kinds[i].pages.append(x.page) }
            } else {
                kinds.append((x.kind, 1, [x.page]))
            }
        }
        let details = kinds.map { k in
            let why = switch Int32(k.kind) {
            case READER_REFUSED_LAYOUT: Strings.replaceSkippedLayout(k.n)
            case READER_REFUSED_LINES: Strings.replaceSkippedLines(k.n)
            case READER_REFUSED_STYLES: Strings.replaceSkippedStyles(k.n)
            case READER_REFUSED_TEXT: Strings.replaceSkippedText(k.n)
            default: Strings.replaceSkippedOther(k.n)
            }
            return why + " · " + Strings.replacePages(k.pages.count, k.pages.sorted().map { String($0 + 1) }.joined(separator: ", "))
        }
        return ReplaceNotice(title: title, details: details)
    }

    /// Said to VoiceOver (only when it's on).
    private func announce(_ s: String) {
        if UIAccessibility.isVoiceOverRunning { UIAccessibility.post(notification: .announcement, argument: s) }
    }
}

/// A replace's answer, carried out of the editing session's queue.
private final class ReplacedBox: @unchecked Sendable {
    var value: DocumentEdit.Replaced?
}

/// The page surface in SwiftUI.
struct PageSurface: UIViewControllerRepresentable {
    let session: ReaderSession
    @Environment(\.pageTheme) private var pageTheme
    let dimmed: Bool
    let fitPage: Bool
    var showNotes = true
    /// The file notices' room under the top bar (`FileNotices`).
    var top: CGFloat = 0
    func makeUIViewController(context: Context) -> ReaderController { ReaderController(session: session) }
    func updateUIViewController(_ controller: ReaderController, context: Context) {
        controller.setStrip(top)
        controller.setPageColours(theme: pageTheme, dimmed: dimmed)
        controller.setFitPage(fitPage)
        controller.notes.setShown(showNotes)
    }
}

/// The iPad's pages: the active tab's, kept (their place, zoom and images) while the tab is
/// loaded, put back in as it's shown again; the strip's height over them (0: none).
struct TabSurface: UIViewControllerRepresentable {
    let session: ReaderSession
    let tabs: WindowTabs
    @Environment(\.pageTheme) private var pageTheme
    let dimmed: Bool
    let fitPage: Bool
    var showNotes = true
    let strip: CGFloat

    func makeUIViewController(context: Context) -> Host { Host() }
    func updateUIViewController(_ host: Host, context: Context) {
        let c = tabs.surface(for: session)
        host.show(c)
        c.setStrip(strip)
        c.setPageColours(theme: pageTheme, dimmed: dimmed)
        c.setFitPage(fitPage)
        c.notes.setShown(showNotes)
    }

    /// Holds the shown tab's pages.
    final class Host: UIViewController {
        private weak var shown: ReaderController?

        func show(_ c: ReaderController) {
            guard c !== shown else { return }
            if let old = shown {
                old.willMove(toParent: nil)
                old.view.removeFromSuperview()
                old.removeFromParent()
            }
            addChild(c)
            c.view.frame = view.bounds
            c.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
            view.addSubview(c.view)
            c.didMove(toParent: self)
            shown = c
        }
    }
}

/// What a drag or a tap on the pages makes: Draw's pen, rectangle and arrow, and Add's note and
/// text box.
enum MarkupTool: CaseIterable, Sendable {
    case ink, note, rectangle, arrow, textBox

    /// A drag draws (one finger or the Pencil; two fingers scroll): a text box's drag sizes it.
    var draws: Bool { self != .note }
    /// One of Draw's tools (the pill's).
    var isDrawing: Bool { self == .ink || self == .rectangle || self == .arrow }

    var name: String {
        switch self {
        case .ink: Strings.pen
        case .note: Strings.note
        case .rectangle: Strings.rectangle
        case .arrow: Strings.arrow
        case .textBox: Strings.textBox
        }
    }

    var symbol: String {
        switch self {
        case .ink: "pencil.tip"
        case .note: "note.text"
        case .rectangle: "rectangle"
        case .arrow: "arrow.up.right"
        case .textBox: "character.textbox"
        }
    }
}

/// A form field being filled: its page, the field as it was read, and (a text field) the text typed.
@MainActor
@Observable
final class FieldEntry: Identifiable {
    let page: Int
    var field: DocumentEdit.Field
    var text: String
    /// Its text went in through the document's scripts already, shown from this page revision.
    var sent: Int?

    init(page: Int, field: DocumentEdit.Field) {
        self.page = page
        self.field = field
        text = field.value
    }
}

/// Where a signature goes: a signature field's rectangle, or (none) the middle of a page.
struct SignTarget: Identifiable {
    let id = UUID()
    let page: Int
    let rect: CGRect?
}

/// A note's text being typed: for one about to be placed, or one being changed (a text box is typed
/// in where it sits: TextBoxEditor).
@MainActor
@Observable
final class TextEntry: Identifiable {
    enum Target {
        case note(page: Int, at: CGPoint)
        case change(page: Int, annotation: DocumentEdit.Annotation)
    }

    let target: Target
    var text: String
    /// What's wrong, under the field (a text box's letters it can't take yet).
    var problem: String?
    var working = false

    init(_ target: Target, text: String = "") {
        self.target = target
        self.text = text
    }

    var isTextBox: Bool {
        switch target {
        case let .change(_, a): a.kind == .textBox
        case .note: false
        }
    }
}

extension ReaderSession {
    /// Puts the typed note or text box on the page (or changes its text); the sheet stays, saying
    /// why, when the core can't set it (a text box's non-Latin letters).
    func commit(_ entry: TextEntry) {
        guard !entry.working else { return }
        entry.working = true
        let text = entry.text, note = colours[.note] ?? .yellow
        let change: @Sendable (DocumentEdit) throws -> DocumentEdit.Change
        switch entry.target {
        case let .note(page, at): change = { try $0.addNote(page: page, at: at, text: text, style: note.style(.note)) }
        case let .change(page, a): change = { try $0.restyle(page: page, id: a.id, style: a.style, text: text) }
        }
        edit(change) { [weak self] r in
            entry.working = false
            switch r {
            case .success:
                self?.textEntry = nil
                self?.surface?.annotationChanged()
            case .failure(is RestoredFirst):
                break
            case let .failure(e as DocumentEdit.Failure) where e.status == READER_STATUS_UNSUPPORTED:
                entry.problem = Strings.textUnsupported
            case .failure:
                entry.problem = Strings.errorOther("")
            }
        }
    }
}

extension Notification.Name {
    /// An edit redrew pages of a session (`object`): userInfo "pages", a Set<Int>; "moved" when
    /// pages were added, removed, turned or reordered (every thumbnail made again).
    static let pagesRedrawn = Notification.Name("pagesRedrawn")
}

/// Time the system gives the app in the background to finish a save.
@MainActor
final class BackgroundTask {
    private var id = UIBackgroundTaskIdentifier.invalid

    init() {
        id = UIApplication.shared.beginBackgroundTask(withName: "save") { [weak self] in self?.end() }
    }

    func end() {
        guard id != .invalid else { return }
        UIApplication.shared.endBackgroundTask(id)
        id = .invalid
    }
}
/// The pages jumped from and back from, for Back and Forward (the newest last), as many as are kept.
struct PageHistory {
    private var behind: [Int] = []
    private var ahead: [Int] = []
    private static let kept = 64

    /// A jump from page `from`: Forward's pages go.
    mutating func push(_ from: Int) {
        if behind.last != from { behind.append(from) }
        if behind.count > Self.kept { behind.removeFirst() }
        ahead.removeAll()
    }

    /// The page Back goes to from `current` (which Forward then returns to), or nil at the start.
    mutating func back(from current: Int) -> Int? {
        guard let p = behind.popLast() else { return nil }
        ahead.append(current)
        return p
    }

    /// The page Forward goes to from `current`, or nil when nothing was gone back from.
    mutating func forward(from current: Int) -> Int? {
        guard let p = ahead.popLast() else { return nil }
        behind.append(current)
        return p
    }
}

extension RemoteDestination {
    /// The file's name as the link writes it, without its folders.
    var fileName: String {
        let name = file.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? ""
        return name.isEmpty ? (hint.split(separator: "/").last.map(String.init) ?? file) : name
    }
}
